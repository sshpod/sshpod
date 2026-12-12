use std::collections::BTreeMap;

use super::{
    container, logs,
    project::{InvalidConfiguration, load_session_project},
    resolve_configured_target, resolved_remote_environment, substituted_workspace_folder,
    user_env::{self, ProbeSetting, ProbeTarget, UserEnvCache},
};
use crate::{
    config::Store,
    devcontainer::LifecycleCommand,
    identity::Mapping,
    podman::{self, ShellMode},
    progress,
    provider::{BoundEnvironment, Executor, Provider, validate_name},
};
use anyhow::{Context, Result, bail, ensure};

// This fixed script runs inside the container. User argv is never part of it;
// its positional parameters are only fixed shell startup flags.
const PREFERRED_SHELL: &str = r#"
if [ -n "${SHELL:-}" ] && [ -x "$SHELL" ]; then exec "$SHELL" "$@"; fi
if command -v bash >/dev/null 2>&1; then exec bash "$@"; fi
exec /bin/sh "$@"
"#;

/// What `ssh --start` hands to the session that follows. Both snapshots are
/// bound to the provider name and record they were read from and are dropped
/// on a mismatch; the user environment also needs the same container, user,
/// and mode.
pub(crate) struct Started {
    pub(super) environment: BoundEnvironment,
    pub(super) user_environment: UserEnvCache,
    pub(super) ready: Option<ReadyContainer>,
}

/// A warm attach reuses its ownership inspection only for the same recorded
/// target and provider. A startup that ran hooks must inspect again afterwards.
pub(super) struct ReadyContainer {
    workspace: String,
    provider_name: String,
    provider: Provider,
    name: String,
    container: podman::ManagedContainer,
}

impl ReadyContainer {
    pub(super) fn new(
        workspace: &str,
        executor: &Executor,
        name: String,
        container: podman::ManagedContainer,
    ) -> Self {
        Self {
            workspace: workspace.to_owned(),
            provider_name: executor.provider_name().to_owned(),
            provider: executor.provider().clone(),
            name,
            container,
        }
    }

    fn for_target(
        self,
        workspace: &str,
        target: &super::ResolvedTarget,
    ) -> Option<podman::ManagedContainer> {
        (self.workspace == workspace
            && self.provider_name == target.provider_name
            && self.provider == target.provider
            && target.container_name.as_deref() == Some(&self.name))
        .then_some(self.container)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SessionMode {
    Ordinary,
    /// Ordinary, except that a configuration that was read but is not a
    /// valid document opens a recovery session instead of failing.
    Recoverable,
    SshRelay,
    SshRelayProbe,
}

impl SessionMode {
    const fn relays(self) -> bool {
        matches!(self, Self::SshRelay | Self::SshRelayProbe)
    }
}

pub(crate) fn enter(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
) -> Result<()> {
    enter_with_environment(store, workspace, provider, command, BTreeMap::new(), None)
}

/// `started` carries what a preceding `ssh --start` read, so the session's
/// project reload sees the same values.
pub(crate) fn enter_with_environment(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
    started: Option<Started>,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        command,
        overrides,
        SessionMode::Ordinary,
        started,
    )
}

/// Enter like [`enter_with_environment`], but open a recovery session when the
/// configuration is invalid. Only the configuration load is recoverable: a
/// later failure is reported as in an ordinary session.
pub(crate) fn enter_recoverable(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        command,
        overrides,
        SessionMode::Recoverable,
        None,
    )
}

pub(crate) fn enter_ssh_relay(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: &[String],
    probe: bool,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        Some(command),
        BTreeMap::new(),
        if probe {
            SessionMode::SshRelayProbe
        } else {
            SessionMode::SshRelay
        },
        None,
    )
}

fn open_session(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
    mode: SessionMode,
    started: Option<Started>,
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let settings = store.load()?;
    let target = resolve_configured_target(&settings, workspace, provider)?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let mut executor = Executor::new(&target.provider_name, &target.provider);
    let mut user_environment = UserEnvCache::default();
    let resumed = started.is_some();
    let mut ready = None;
    if let Some(started) = started {
        ready = started
            .ready
            .and_then(|ready| ready.for_target(workspace, &target));
        executor = executor.with_environment(started.environment);
        user_environment = started.user_environment;
    }
    let executor = if mode == SessionMode::SshRelayProbe {
        executor.noninteractive()
    } else {
        executor
    };
    let container = match ready {
        Some(container) => container,
        None => running_container(&executor, workspace, &target)?,
    };
    if mode.relays() {
        podman::require_relay_network(&executor, &container)?;
    }
    let project = match load(store, &executor, &target, workspace, mode)? {
        Loaded::Valid(project) => *project,
        Loaded::Invalid(invalid, timeline) => {
            return recover(
                &executor,
                &container,
                target.is_compose,
                &invalid,
                command,
                overrides,
                RecoveryLog {
                    store,
                    workspace,
                    provider: &target.provider_name,
                    timeline,
                },
            );
        }
    };
    if resumed && !project.config().ports.app.as_slice().is_empty() {
        super::publish::check_running(
            &executor,
            &project.runtime_options()?,
            &container.id,
            workspace,
        )?;
    }
    run_session(
        &executor,
        workspace,
        target.is_compose,
        container,
        &project,
        SessionInput {
            command,
            overrides,
            mode,
        },
        &mut user_environment,
    )
}

struct SessionInput<'a> {
    command: Option<&'a [String]>,
    overrides: BTreeMap<String, Option<String>>,
    mode: SessionMode,
}

fn run_session(
    executor: &Executor,
    workspace: &str,
    compose: bool,
    container: podman::ManagedContainer,
    project: &super::Project,
    input: SessionInput<'_>,
    user_environment: &mut UserEnvCache,
) -> Result<()> {
    let SessionInput {
        command,
        overrides,
        mode,
    } = input;
    let source = project.root()?;
    let config = project.config();
    let user = super::mapping::session_user(
        project,
        &container,
        compose,
        workspace,
        executor.provider_name(),
    )?;
    let folder = match container.folder {
        Some(folder) => folder,
        None => substituted_workspace_folder(executor, config, source, workspace)?,
    };
    let mut session = resolved_remote_environment(
        executor,
        &container.id,
        &config.environment.remote,
        source,
        &folder,
        workspace,
    )?;
    session.extend(overrides);
    let session = user_env::without_markers(session);
    let probe = ProbeTarget {
        executor,
        container: &container.id,
        user: user.as_deref(),
        workspace,
        setting: ProbeSetting::of(config),
    };
    // Probe values reach a process only through a private file: never as
    // arguments, which an SSH session uses for its values.
    let private = podman::session_uses_private_file(executor);
    // Relays carry the SSH protocol to the container, not a user's command.
    let ordinary = !mode.relays();
    if ordinary && !private && command.is_some() {
        user_env::skip_for_ssh_exec(probe.setting, executor.provider_name());
    }
    let env = if ordinary && private {
        user_env::effective_environment(user_environment.snapshot(&probe)?, &session)
    } else {
        user_env::effective_environment(None, &session)
    };
    podman::warn_exposed(podman::assigned_environment(&env));
    let shell: Vec<String>;
    let command = if let Some(argv) = command {
        argv
    } else {
        shell = attach(
            &probe,
            user_environment,
            &folder,
            &session,
            config.lifecycle.post_attach.as_ref(),
        )?;
        &shell
    };
    podman::session(
        executor,
        &container.id,
        &folder,
        user.as_deref(),
        &env,
        command,
        if mode.relays() {
            podman::SessionIo::Binary
        } else {
            podman::SessionIo::Terminal
        },
    )
}

enum Loaded {
    Valid(Box<super::Project>),
    /// Only a recoverable session reports an invalid document as such.
    Invalid(InvalidConfiguration, progress::Timeline),
}

fn load(
    store: &Store,
    executor: &Executor,
    target: &super::ResolvedTarget,
    workspace: &str,
    mode: SessionMode,
) -> Result<Loaded> {
    if mode != SessionMode::Recoverable {
        return load_session_project(executor, target, workspace)
            .map_err(InvalidConfiguration::into_ordinary)
            .map(|project| Loaded::Valid(Box::new(project)));
    }
    // A failed load is saved now: recovery replaces this process, and a
    // refusal must leave the reason for `sshpod logs` too.
    let (loaded, timeline) = progress::capture_attempt(
        workspace,
        &target.provider_name,
        "Configuration load for --recover",
        || load_session_project(executor, target, workspace),
    );
    if loaded.is_err() {
        logs::save_or_warn(store, workspace, &target.provider_name, &timeline);
    }
    match loaded {
        Ok(project) => Ok(Loaded::Valid(Box::new(project))),
        // Any other load failure propagates unchanged.
        Err(error) => Ok(Loaded::Invalid(
            error.downcast::<InvalidConfiguration>()?,
            timeline,
        )),
    }
}

struct RecoveryLog<'a> {
    store: &'a Store,
    workspace: &'a str,
    provider: &'a str,
    timeline: progress::Timeline,
}

/// Open a session in a container whose configuration is invalid, using only
/// what sshpod recorded on the container when it created it: the session
/// user from the fingerprint-bound automatic mapping and the workspace
/// folder. `remoteUser`, `remoteEnv`, `userEnvProbe`, and `postAttachCommand`
/// are not applied; explicit overrides are. A refusal carries only the safe
/// summary, never the parser's text.
fn recover(
    executor: &Executor,
    container: &podman::ManagedContainer,
    compose: bool,
    invalid: &InvalidConfiguration,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
    mut log: RecoveryLog<'_>,
) -> Result<()> {
    let summary = invalid.summary();
    // The container's default user may be root and image metadata alone may
    // be stale, so neither stands in for the recorded session identity.
    // sshpod never maps a Compose service's user, so a mapping label on its
    // container cannot name the session user, whatever it says.
    let labels_owned = !compose && podman::recovery_labels_are_owned(executor, container)?;
    let recorded = if compose {
        None
    } else {
        container
            .mapping
            .as_ref()
            .and_then(Mapping::automatic)
            .filter(|_| labels_owned)
    };
    let Some(user) = recorded.map(|auto| auto.session.to_string()) else {
        bail!(
            "{summary}; cannot recover: the session user of this container is unknown; repair the configuration from the provider or rebuild"
        );
    };
    let Some(folder) = container.folder.as_deref() else {
        bail!(
            "{summary}; cannot recover: the workspace folder of this container is unknown; repair the configuration from the provider or rebuild"
        );
    };
    let notice = format!(
        "Recovery session: {summary}; running as {user} in the recorded workspace folder without remoteUser, remoteEnv, userEnvProbe, or postAttachCommand"
    );
    log.timeline.notice(&notice);
    logs::save_or_warn(log.store, log.workspace, log.provider, &log.timeline);
    progress::announce(format_args!("{notice}"));
    let env = user_env::effective_environment(None, &user_env::without_markers(overrides));
    podman::warn_exposed(podman::assigned_environment(&env));
    let shell = interactive_shell(None);
    podman::session(
        executor,
        &container.id,
        folder,
        Some(&user),
        &env,
        command.unwrap_or(&shell),
        podman::SessionIo::Terminal,
    )
}

/// Run `postAttachCommand`, then return the interactive shell to start.
/// Without the snapshot, an SSH shell starts in the probe's mode, but as it
/// did before probing when this operation's default-mode probe failed, so a
/// hanging startup file cannot block attaching.
fn attach(
    probe: &ProbeTarget<'_>,
    user_environment: &mut UserEnvCache,
    folder: &str,
    session: &BTreeMap<String, Option<String>>,
    command: Option<&LifecycleCommand>,
) -> Result<Vec<String>> {
    let environment = if command.is_some_and(super::lifecycle::launches_command) {
        user_env::hook_environment(user_environment, probe, session, "postAttachCommand")?
    } else {
        user_env::effective_environment(None, session)
    };
    super::lifecycle::run_container(
        probe.executor,
        probe.container,
        folder,
        probe.user,
        &environment,
        "postAttachCommand",
        command,
    )?;
    let private = podman::session_uses_private_file(probe.executor);
    Ok(interactive_shell(
        probe
            .setting
            .shell()
            .filter(|_| !private && !user_environment.failed(probe)),
    ))
}

fn running_container(
    executor: &Executor,
    workspace: &str,
    target: &super::ResolvedTarget,
) -> Result<podman::ManagedContainer> {
    let container::TargetContainer { name, current, .. } =
        container::resolve(executor, workspace, target.name_record())?;
    let container = current.with_context(|| {
        format!(
            "container {name} is missing; run sshpod up {workspace} --provider {}",
            target.provider_name
        )
    })?;
    ensure!(
        container.status == "running",
        "container {name} is {}; run sshpod up {workspace} --provider {}",
        container.status,
        target.provider_name
    );
    Ok(container)
}

fn interactive_shell(mode: Option<ShellMode>) -> Vec<String> {
    ["/bin/sh", "-c", PREFERRED_SHELL, "sh"]
        .iter()
        .chain(mode.map_or(&[][..], ShellMode::flags))
        .map(|arg| (*arg).to_owned())
        .collect()
}
