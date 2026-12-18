use std::collections::BTreeMap;

use super::{
    ClientIdentity,
    agent::Policy,
    companion::CompanionSession,
    container,
    environment::session_folder,
    logs,
    project::{InvalidConfiguration, load_session_project},
    resolve_configured_target, resolved_remote_environment,
    user_env::{self, ProbeSetting, ProbeTarget, UserEnvCache},
};
use crate::{
    config::{CompanionConfig, Store},
    devcontainer::{ContainerSource, LifecycleCommand},
    identity::Mapping,
    podman::{self, ShellMode},
    progress,
    provider::{
        BoundEnvironment, Executor, Provider,
        agent::{Generation, Lease},
        validate_name,
    },
};
use anyhow::{Context, Result, ensure};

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
    /// Reuse the project that selected the recipient for mapped files.
    project: Option<Box<super::Project>>,
}

impl ReadyContainer {
    pub(super) fn new(
        workspace: &str,
        executor: &Executor,
        name: String,
        container: podman::ManagedContainer,
        project: Option<Box<super::Project>>,
    ) -> Self {
        Self {
            workspace: workspace.to_owned(),
            provider_name: executor.provider_name().to_owned(),
            provider: executor.provider().clone(),
            name,
            container,
            project,
        }
    }

    fn for_target(self, workspace: &str, target: &super::ResolvedTarget) -> Option<Self> {
        (self.workspace == workspace
            && self.provider_name == target.provider_name
            && self.provider == target.provider
            && target.container_name.as_deref() == Some(&self.name))
        .then_some(self)
    }
}

#[derive(Clone, Copy)]
enum SessionMode<'a> {
    Ordinary(Option<&'a ClientIdentity>),
    /// Ordinary, except that a configuration that was read but is not a
    /// valid document opens a recovery session instead of failing.
    Recoverable(Option<&'a ClientIdentity>),
    OpenSsh {
        transport: OpenSshTransport,
        probe: bool,
    },
    OpenSshSetup(OpenSshSetup<'a>),
    Monitor(&'a crate::companion::telemetry::monitor::Options),
}

#[derive(Clone, Copy)]
pub(crate) struct OpenSshSetup<'a> {
    pub(crate) check: bool,
    pub(crate) detect_user: bool,
    pub(crate) verify_keys: bool,
    pub(crate) expected_user: Option<&'a str>,
    pub(crate) authorization: Option<(&'a str, &'a [u8])>,
}

#[derive(Clone, Copy)]
pub(crate) enum OpenSshTransport {
    Loopback,
    VerifyLoopback,
    Stdio { managed_config: bool },
    VerifyStdio,
    Agent,
}

impl<'a> SessionMode<'a> {
    const fn git_identity(self) -> Option<&'a ClientIdentity> {
        match self {
            Self::Ordinary(identity) | Self::Recoverable(identity) => identity,
            Self::OpenSsh { .. } | Self::OpenSshSetup(_) | Self::Monitor(_) => None,
        }
    }

    const fn io(self) -> podman::SessionIo {
        if self.is_binary() {
            podman::SessionIo::Binary
        } else {
            podman::SessionIo::Terminal
        }
    }

    const fn noninteractive(self) -> bool {
        matches!(
            self,
            Self::OpenSsh { probe: true, .. }
                | Self::OpenSshSetup(OpenSshSetup { check: true, .. })
        )
    }

    const fn is_binary(self) -> bool {
        matches!(
            self,
            Self::OpenSsh { .. } | Self::OpenSshSetup(_) | Self::Monitor(_)
        )
    }

    const fn monitor_options(self) -> Option<&'a crate::companion::telemetry::monitor::Options> {
        match self {
            Self::Monitor(options) => Some(options),
            _ => None,
        }
    }

    const fn uses_companion(self) -> bool {
        matches!(
            self,
            Self::Monitor(_)
                | Self::OpenSsh {
                    transport: OpenSshTransport::Agent,
                    ..
                }
        )
    }

    const fn verifies_openssh(self) -> bool {
        matches!(
            self.openssh_environment(),
            Some(super::ssh_environment::Launch::Verify)
        )
    }

    const fn openssh_environment(self) -> Option<super::ssh_environment::Launch> {
        use super::ssh_environment::Launch;
        match self {
            Self::OpenSsh {
                transport:
                    OpenSshTransport::Stdio {
                        managed_config: true,
                    },
                ..
            } => Some(Launch::Session),
            Self::OpenSsh {
                transport: OpenSshTransport::VerifyStdio | OpenSshTransport::VerifyLoopback,
                ..
            } => Some(Launch::Verify),
            _ => None,
        }
    }
}

pub(crate) fn enter(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
) -> Result<()> {
    enter_with_environment(
        store,
        workspace,
        provider,
        command,
        SessionOptions::default(),
        None,
    )
}

#[derive(Default)]
pub(crate) struct SessionOptions<'a> {
    pub(crate) overrides: BTreeMap<String, Option<String>>,
    pub(crate) forward_agent: Option<bool>,
    pub(crate) git_identity: Option<&'a ClientIdentity>,
}

/// `started` carries what a preceding `ssh --start` read, so the session's
/// project reload sees the same values.
pub(crate) fn enter_with_environment(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    options: SessionOptions<'_>,
    started: Option<Started>,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionInput {
            command,
            overrides: options.overrides,
            mode: SessionMode::Ordinary(options.git_identity),
        },
        options.forward_agent,
        started,
    )
    .map(|_| ())
}

/// Enter like [`enter_with_environment`], but open a recovery session when the
/// configuration is invalid. Only the configuration load is recoverable: a
/// later failure is reported as in an ordinary session.
pub(crate) fn enter_recoverable(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    options: SessionOptions<'_>,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionInput {
            command,
            overrides: options.overrides,
            mode: SessionMode::Recoverable(options.git_identity),
        },
        options.forward_agent,
        None,
    )
    .map(|_| ())
}

pub(crate) fn enter_openssh(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    transport: OpenSshTransport,
    probe: bool,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionInput {
            command,
            overrides: BTreeMap::new(),
            mode: SessionMode::OpenSsh { transport, probe },
        },
        None,
        None,
    )
    .map(|_| ())
}

pub(crate) fn setup_openssh(
    store: &Store,
    workspace: &str,
    provider: &str,
    setup: OpenSshSetup<'_>,
) -> Result<Option<String>> {
    open_session(
        store,
        workspace,
        Some(provider),
        SessionInput {
            command: None,
            overrides: BTreeMap::new(),
            mode: SessionMode::OpenSshSetup(setup),
        },
        None,
        None,
    )
}

pub(crate) fn enter_monitor(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    options: &crate::companion::telemetry::monitor::Options,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionInput {
            command: None,
            overrides: BTreeMap::new(),
            mode: SessionMode::Monitor(options),
        },
        None,
        None,
    )
    .map(|_| ())
}

fn open_session(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    input: SessionInput<'_>,
    forward_agent: Option<bool>,
    started: Option<Started>,
) -> Result<Option<String>> {
    validate_name(workspace, "workspace")?;
    let mode = input.mode;
    let settings = store.load()?;
    let mut target = resolve_configured_target(&settings, workspace, provider)?;
    if !mode.is_binary() {
        target.agent = Policy::resolve(&settings, &target.provider_name, forward_agent);
    }
    super::removal::require_idle(&settings, workspace, &target.provider_name)?;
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
    let executor = if mode.noninteractive() {
        executor.noninteractive()
    } else {
        executor
    };
    let (container, project) = match ready {
        Some(ready) => (ready.container, ready.project),
        None => (running_container(&executor, workspace, &target)?, None),
    };
    let compose_state = super::compose_state(&settings, workspace, &target.provider_name);
    if let Some(state) = compose_state {
        super::compose::verify_project(Some(&container), state)?;
        if let Some(expected) = state.feature_image.as_deref() {
            super::compose::verify_image(&executor, &container, expected)?;
        }
    }
    if matches!(
        mode,
        SessionMode::OpenSsh {
            transport: OpenSshTransport::Loopback | OpenSshTransport::VerifyLoopback,
            ..
        }
    ) {
        podman::require_relay_network(&executor, &container)?;
    }
    let loaded = match project {
        Some(project) => Loaded::Valid(project),
        None => load(store, &executor, &target, workspace, mode)?,
    };
    let compose = target.is_compose
        || container.compose_project.is_some()
        || matches!(&loaded, Loaded::Valid(project)
            if matches!(project.config().source, ContainerSource::Compose(_)));
    if compose {
        target.agent =
            super::compose::agent_policy(&executor, target.agent, compose_state, &container)?;
    }
    target
        .agent
        .check_env(input.overrides.contains_key("SSH_AUTH_SOCK"))?;
    let project = match loaded {
        Loaded::Valid(project) => *project,
        Loaded::Invalid(invalid, timeline) => {
            return recover(
                &executor,
                &container,
                &target,
                &invalid,
                input,
                RecoveryLog {
                    store,
                    workspace,
                    provider: &target.provider_name,
                    timeline,
                },
            )
            .map(|()| None);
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
    verify_feature_plan(&executor, compose_state, &target, workspace, &project)?;
    run_session(
        &executor,
        SessionTarget {
            workspace,
            target: &target,
            companion_config: settings.sshpod_agent.as_ref(),
        },
        &container,
        &project,
        input,
        &mut user_environment,
    )
}

#[derive(Clone, Copy)]
struct SessionTarget<'a> {
    workspace: &'a str,
    target: &'a super::ResolvedTarget,
    companion_config: Option<&'a CompanionConfig>,
}

struct SessionInput<'a> {
    command: Option<&'a [String]>,
    overrides: BTreeMap<String, Option<String>>,
    mode: SessionMode<'a>,
}

fn run_session(
    executor: &Executor,
    target: SessionTarget<'_>,
    container: &podman::ManagedContainer,
    project: &super::Project,
    input: SessionInput<'_>,
    user_environment: &mut UserEnvCache,
) -> Result<Option<String>> {
    let SessionTarget {
        workspace,
        target,
        companion_config,
    } = target;
    let SessionInput {
        command,
        overrides,
        mode,
    } = input;
    let source = project.root()?;
    let config = project.config();
    let user = super::mapping::session_user(
        project,
        container,
        target.is_compose,
        workspace,
        executor.provider_name(),
    )?;
    if let SessionMode::OpenSshSetup(setup) = mode {
        return setup_openssh_session(executor, &container.id, user.as_deref(), setup);
    }
    let folder = &*session_folder(executor, container, config, source, workspace)?;
    if mode.verifies_openssh() {
        return verify_openssh(executor, &container.id, folder, user.as_deref(), command);
    }
    let defaults = podman::container_image_defaults(executor, container)?;
    let mut session = resolved_remote_environment(
        executor,
        &container.id,
        &config.environment.remote,
        &defaults.remote,
        source,
        folder,
        workspace,
    )?;
    if !mode.is_binary() {
        session.insert("SSH_AUTH_SOCK".into(), None);
    }
    session.extend(overrides);
    let mut session = user_env::without_markers(session);
    let probe = ProbeTarget {
        executor,
        container: &container.id,
        user: user.as_deref(),
        workspace,
        setting: ProbeSetting::with_image(config, defaults.probe),
    };
    if mode.openssh_environment().is_some() {
        let command = command.context("missing OpenSSH stdio command")?;
        return super::ssh_environment::run(&probe, folder, &session, command).map(|()| None);
    }
    let generation = target.agent.generation(executor, container)?;
    let mut env = session_environment(&probe, user_environment, &session, mode, command.is_some())?;
    if mode.uses_companion() {
        let session = CompanionSession {
            executor,
            container,
            user: user.as_deref(),
            folder,
            release: companion_config,
        };
        return companion(&session, mode.monitor_options(), command, env);
    }
    podman::warn_exposed(podman::assigned_environment(&env));
    let shell: Vec<String>;
    let (command, lease) = if let Some(argv) = command {
        (argv, None)
    } else {
        let hook = config.lifecycle.post_attach.as_ref();
        let (selected, lease) = attach_with_lease(
            &probe,
            user_environment,
            folder,
            &mut session,
            hook,
            (target.agent, generation.as_ref()),
        )?;
        shell = selected;
        (shell.as_slice(), lease)
    };
    let _lease = prepare_session_identity(
        &probe,
        folder,
        mode.git_identity(),
        target.agent,
        generation.as_ref(),
        lease,
        &mut env,
    )?;
    podman::session(
        executor,
        &container.id,
        folder,
        user.as_deref(),
        &env,
        command,
        mode.io(),
    )
    .map(|()| None)
}

fn companion(
    session: &CompanionSession<'_>,
    monitor: Option<&crate::companion::telemetry::monitor::Options>,
    command: Option<&[String]>,
    env: BTreeMap<String, Option<String>>,
) -> Result<Option<String>> {
    match monitor {
        Some(options) => session.monitor(options, env),
        None => session.run(command.context("missing sshpod-agent command")?, env),
    }
    .map(|()| None)
}

/// The verification launch passes no environment, so the image defaults and
/// remoteEnv are not looked up for it.
fn verify_openssh(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    command: Option<&[String]>,
) -> Result<Option<String>> {
    let command = command.context("missing OpenSSH stdio command")?;
    podman::session(
        executor,
        container,
        folder,
        user,
        &BTreeMap::new(),
        command,
        podman::SessionIo::Binary,
    )
    .map(|()| None)
}

fn attach_with_lease(
    probe: &ProbeTarget<'_>,
    cache: &mut UserEnvCache,
    folder: &str,
    session: &mut BTreeMap<String, Option<String>>,
    hook: Option<&LifecycleCommand>,
    agent: (Policy, Option<&Generation>),
) -> Result<(Vec<String>, Option<Lease>)> {
    let (policy, generation) = agent;
    let mut lease = None;
    if policy == Policy::Explicit && hook.is_some_and(super::lifecycle::launches_command) {
        lease = start_lease(probe.executor, generation)?;
        if let Some(lease) = &lease {
            session.insert("SSH_AUTH_SOCK".into(), Some(lease.socket.clone()));
        }
    }
    Ok((attach(probe, cache, folder, session, hook)?, lease))
}

fn prepare_session_identity(
    probe: &ProbeTarget<'_>,
    folder: &str,
    identity: Option<&ClientIdentity>,
    policy: Policy,
    generation: Option<&Generation>,
    mut lease: Option<Lease>,
    env: &mut BTreeMap<String, Option<String>>,
) -> Result<Option<Lease>> {
    if let Some(identity) = identity {
        // An explicitly authorized attach hook may have needed its own socket.
        // Close that lease before the probe can inspect the mounted directory.
        drop(lease.take());
        identity.apply(
            probe.executor,
            probe.workspace,
            probe.container,
            folder,
            probe.user,
            env,
        )?;
    }
    // Unsetting SSH_AUTH_SOCK alone cannot hide a live socket in the mount.
    if policy != Policy::Off && lease.is_none() {
        lease = start_lease(probe.executor, generation)?;
    }
    if let Some(lease) = &mut lease {
        env.insert("SSH_AUTH_SOCK".into(), Some(lease.socket.clone()));
        lease.inherit()?;
    }
    Ok(lease)
}

fn setup_openssh_session(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
    setup: OpenSshSetup<'_>,
) -> Result<Option<String>> {
    if let Some((script, keys)) = setup.authorization {
        podman::install_ssh_keys(executor, container, user, script, keys)?;
    }
    // Resolve the login from the same exec identity as the installer. The
    // selector may be numeric, include a group, or defer to the image user.
    let login = (setup.detect_user || setup.verify_keys && setup.expected_user.is_some())
        .then(|| podman::ssh_login_user(executor, container, user))
        .flatten();
    if setup.verify_keys
        && setup
            .expected_user
            .is_none_or(|expected| login.as_deref() == Some(expected))
    {
        podman::verify_ssh_keys(executor, container, user)?;
    }
    Ok(login.filter(|_| setup.detect_user))
}

fn start_lease(executor: &Executor, generation: Option<&Generation>) -> Result<Option<Lease>> {
    generation
        .map(|generation| Lease::start(executor, generation))
        .transpose()
}

fn session_environment(
    probe: &ProbeTarget<'_>,
    cache: &mut UserEnvCache,
    session: &BTreeMap<String, Option<String>>,
    mode: SessionMode<'_>,
    executing: bool,
) -> Result<BTreeMap<String, Option<String>>> {
    let private = podman::session_uses_private_file(probe.executor);
    if !mode.is_binary() && !private && executing {
        user_env::skip_for_ssh_exec(probe.setting, probe.executor.provider_name());
    }
    // Only ordinary local sessions deliver captured shell values privately.
    let snapshot = if !mode.is_binary() && private {
        cache.snapshot(probe)?
    } else {
        None
    };
    Ok(user_env::effective_environment(snapshot, session))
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
    mode: SessionMode<'_>,
) -> Result<Loaded> {
    if !matches!(mode, SessionMode::Recoverable(_)) {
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
    target: &super::ResolvedTarget,
    invalid: &InvalidConfiguration,
    input: SessionInput<'_>,
    mut log: RecoveryLog<'_>,
) -> Result<()> {
    let summary = invalid.summary();
    let compose = target.is_compose;
    // The container's default user may be root and image metadata alone may
    // be stale, so neither stands in for the recorded session identity.
    let (user, folder) = if compose {
        let settings = log.store.load()?;
        let state = super::compose_state(&settings, log.workspace, log.provider)
            .context("missing recorded Compose project")?;
        super::compose::verify_project(Some(container), state)?;
        let record = state.recovery.as_ref().filter(|record| record.container == container.id)
            .with_context(|| format!("{summary}; cannot recover: the session user of this Compose container is unknown; repair the configuration from the provider"))?;
        (record.user.clone(), record.folder.clone())
    } else {
        let labels_owned = podman::recovery_labels_are_owned(executor, container)?;
        let user = container
            .mapping
            .as_ref()
            .and_then(Mapping::automatic)
            .filter(|_| labels_owned)
            .map(|auto| auto.session.to_string())
            .with_context(|| format!("{summary}; cannot recover: the session user of this container is unknown; repair the configuration from the provider or rebuild"))?;
        let folder = container.folder.clone().with_context(|| format!(
            "{summary}; cannot recover: the workspace folder of this container is unknown; repair the configuration from the provider or rebuild"
        ))?;
        (user, folder)
    };
    let generation = target.agent.generation(executor, container)?;
    let mut session = BTreeMap::from([("SSH_AUTH_SOCK".to_owned(), None)]);
    session.extend(input.overrides);
    let notice = format!(
        "Recovery session: {summary}; running as {user} in the recorded workspace folder without remoteUser, remoteEnv, userEnvProbe, or postAttachCommand"
    );
    log.timeline.notice(&notice);
    logs::save_or_warn(log.store, log.workspace, log.provider, &log.timeline);
    progress::announce(format_args!("{notice}"));
    let mut env = user_env::effective_environment(None, &user_env::without_markers(session));
    if let Some(identity) = input.mode.git_identity() {
        identity.apply(
            executor,
            log.workspace,
            &container.id,
            &folder,
            Some(&user),
            &mut env,
        )?;
    }
    let mut lease = start_lease(executor, generation.as_ref())?;
    if let Some(lease) = &lease {
        env.insert("SSH_AUTH_SOCK".into(), Some(lease.socket.clone()));
    }
    podman::warn_exposed(podman::assigned_environment(&env));
    let shell = interactive_shell(None);
    if let Some(lease) = &mut lease {
        lease.inherit()?;
    }
    podman::session(
        executor,
        &container.id,
        &folder,
        Some(&user),
        &env,
        input.command.unwrap_or(&shell),
        podman::SessionIo::Terminal,
    )
}

pub(super) fn verify_feature_plan(
    executor: &Executor,
    state: Option<&crate::config::ComposeState>,
    target: &super::ResolvedTarget,
    workspace: &str,
    project: &super::Project,
) -> Result<()> {
    if let Some(state) = state.filter(|state| state.feature_image.is_some()) {
        let name = target.container_name.clone().unwrap_or_else(|| {
            crate::naming::legacy_container_name(workspace, &target.provider_name)
        });
        super::compose::verify_session_plan(executor, project, workspace, &name, state)?;
    }
    Ok(())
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

pub(super) fn running_container(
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
