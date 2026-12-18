//! Observe provider runtime state and report the next setup operation.

use std::collections::BTreeMap;

use super::{
    companion::CompanionSession,
    container,
    environment::session_folder,
    resolve_configured_target,
    root::{CheckoutRoot, UnverifiedSubdir},
    source::{AmbiguousCheckout, checkout_path},
};
use crate::{
    companion::telemetry::HealthSnapshot,
    config::{Config, Hook, Store, WorkspaceTarget},
    podman,
    provider::{Executor, ProviderUnavailable, validate_name},
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ObservedState {
    Running,
    Stopped,
    Missing,
    Unreachable,
    Error,
}

#[derive(Debug)]
pub(crate) struct TargetStatus {
    pub(crate) provider: String,
    pub(crate) state: ObservedState,
    pub(crate) source: String,
    pub(crate) setup_pending: bool,
}

#[derive(Debug)]
pub(crate) struct WorkspaceStatus {
    pub(crate) workspace: String,
    pub(crate) targets: Vec<TargetStatus>,
}

pub(crate) struct Status {
    pub(crate) secret_mappings: Vec<crate::config::SecretMapping>,
    pub(crate) secrets: Option<podman::secrets::Inventory>,
    pub(crate) identity: SessionIdentity,
    pub(crate) agent_mount: Option<bool>,
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) state: String,
    pub(crate) observed: ObservedState,
    pub(crate) source: String,
    pub(crate) devcontainer: Option<String>,
    pub(crate) setup: SetupState,
    pub(crate) pending_hook: Option<Hook>,
    pub(crate) git_ref: Option<String>,
    pub(crate) git_checkout_ref: Option<String>,
    pub(crate) git_branch: Option<String>,
    pub(crate) git_remote_ref: Option<&'static str>,
    pub(crate) git_warnings: Vec<&'static str>,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) uptime_seconds: Option<i64>,
    pub(crate) health: Option<String>,
    pub(crate) workspace_health: Option<HealthSnapshot>,
    pub(crate) subdir: Option<String>,
    pub(crate) subdir_error: Option<String>,
    pub(crate) security_options: Option<Vec<&'static str>>,
    pub(crate) observed_capability_additions: Option<Vec<&'static str>>,
    pub(crate) network_mode: Option<&'static str>,
    pub(crate) recorded_raw_run_args: Option<Vec<&'static str>>,
    pub(crate) ports: PortStatus,
}

/// Requested mappings come from the loaded configuration; published ones are
/// observed on the running container. Either is `None` when unavailable.
#[derive(Default)]
pub(crate) struct PortStatus {
    pub(crate) requested: Option<Vec<String>>,
    pub(crate) published: Option<Vec<podman::PortBinding>>,
}

#[derive(Default)]
pub(crate) struct SessionIdentity {
    pub(crate) user: Option<String>,
    pub(crate) source: Option<&'static str>,
    pub(crate) metadata: Option<&'static str>,
    pub(crate) mapping: MappingStatus,
}

#[derive(Default, serde::Serialize)]
pub(crate) struct MappingStatus {
    pub(crate) recorded: Option<crate::identity::Mapping>,
    pub(crate) observed: Option<String>,
    pub(crate) mismatch: Option<bool>,
}

/// The next operation needed to finish workspace setup.
#[derive(Clone, Copy)]
pub(crate) enum SetupState {
    Complete,
    PendingHooks,
    InterruptedRebuild,
    PendingPurge,
}

impl SetupState {
    /// A pending purge blocks every other operation on the target, and
    /// rebuild recovery must finish before hooks can resume.
    pub(super) fn from_target(target: &WorkspaceTarget) -> Self {
        if target.purge_pending {
            Self::PendingPurge
        } else if target.rebuild.is_some() {
            Self::InterruptedRebuild
        } else if target.pending_hook.is_some() {
            Self::PendingHooks
        } else {
            Self::Complete
        }
    }

    /// The command that finishes setup or recovery of this target.
    pub(crate) fn recovery(self, workspace: &str, provider: &str) -> Option<String> {
        Some(match self {
            Self::Complete => return None,
            Self::PendingHooks => format!("sshpod up {workspace} --provider {provider}"),
            Self::InterruptedRebuild => format!("sshpod rebuild {workspace} --provider {provider}"),
            Self::PendingPurge => {
                format!("sshpod delete {workspace} --provider {provider} --purge")
            }
        })
    }
}

pub(crate) fn status(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    inspect_secrets: bool,
) -> Result<Status> {
    observe(
        store,
        workspace,
        provider,
        StatusRequest {
            secrets: inspect_secrets,
            health: false,
        },
    )
}

pub(crate) fn status_with_health(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    inspect_secrets: bool,
) -> Result<Status> {
    observe(
        store,
        workspace,
        provider,
        StatusRequest {
            secrets: inspect_secrets,
            health: true,
        },
    )
}

#[derive(Clone, Copy)]
struct StatusRequest {
    secrets: bool,
    health: bool,
}

fn observe(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    request: StatusRequest,
) -> Result<Status> {
    validate_name(workspace, "workspace")?;
    let config = store.load()?;
    let target = resolve_configured_target(&config, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let binding = config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(&target.provider_name))
        .context("workspace target disappeared")?;
    let observation =
        container::resolve(&executor, workspace, target.name_record()).and_then(|resolved| {
            let observed = observed_container(&resolved, binding)?;
            Ok((resolved, observed))
        });
    let live = match observation.and_then(|(resolved, observed)| {
        live_status(
            &executor, workspace, &target, binding, request, resolved, observed,
        )
    }) {
        Ok(status) => status,
        // Without the provider, show the recorded name or the name an
        // earlier release would have used. A pending purge already removed
        // its container, so another occupant of the name is only reported
        // and never hides the command that finishes the purge.
        Err(error) if error.is::<ProviderUnavailable>() || binding.purge_pending => LiveStatus {
            secrets: None,
            container: target.container_name.clone().unwrap_or_else(|| {
                crate::naming::legacy_container_name(workspace, &target.provider_name)
            }),
            state: if error.is::<ProviderUnavailable>() {
                "unreachable".into()
            } else {
                format!("{error:#}")
            },
            observed: if error.is::<ProviderUnavailable>() {
                ObservedState::Unreachable
            } else {
                ObservedState::Error
            },
            source: target.source.clone(),
            runtime: podman::RuntimeObservation::default(),
            identity: SessionIdentity::default(),
            subdir_error: None,
            ports: PortStatus::default(),
            started_at: None,
            health: None,
            current: None,
            project: None,
        },
        Err(error) => return Err(error),
    };
    // Once the container is known to be running, failures of the companion
    // must surface even if the provider disconnects during collection.
    let workspace_health = if request.health && live.observed == ObservedState::Running {
        Some(
            collect_health(&executor, workspace, &target, &config, &live).with_context(|| {
                format!(
                    "collect health for workspace {workspace:?} on provider {:?}",
                    target.provider_name
                )
            })?,
        )
    } else {
        None
    };
    let git = if super::source::uses_checkout(&target.provider, &target.source)
        && live.source.starts_with('/')
    {
        super::git_status::inspect(
            &executor,
            &live.source,
            &target.source,
            target.git_ref.as_deref(),
        )
    } else {
        super::git_status::GitStatus::default()
    };
    Ok(status_from_observation(
        live,
        binding,
        target,
        workspace_health,
        git,
    ))
}

fn collect_health(
    executor: &Executor,
    workspace: &str,
    target: &super::ResolvedTarget,
    config: &Config,
    live: &LiveStatus,
) -> Result<HealthSnapshot> {
    let container = live
        .current
        .as_ref()
        .context("missing the running container for health")?;
    let project = live
        .project
        .as_ref()
        .context("resolve the running workspace's Dev Container configuration for health")?;
    let compose_state = super::compose_state(config, workspace, executor.provider_name());
    if let Some(state) = compose_state {
        super::compose::verify_project(Some(container), state)?;
        if let Some(expected) = state.feature_image.as_deref() {
            super::compose::verify_image(executor, container, expected)?;
        }
    }
    super::session::verify_feature_plan(executor, compose_state, target, workspace, project)?;
    let user = super::mapping::session_user(
        project,
        container,
        target.is_compose,
        workspace,
        executor.provider_name(),
    )?;
    let folder = session_folder(
        executor,
        container,
        project.config(),
        project.root()?,
        workspace,
    )?;
    CompanionSession {
        executor,
        container,
        user: user.as_deref(),
        folder: &folder,
        release: config.sshpod_agent.as_ref(),
    }
    .snapshot()
}

fn status_from_observation(
    live: LiveStatus,
    binding: &WorkspaceTarget,
    target: super::ResolvedTarget,
    workspace_health: Option<HealthSnapshot>,
    git: super::git_status::GitStatus,
) -> Status {
    let LiveStatus {
        secrets,
        container,
        state,
        observed,
        source,
        runtime,
        identity,
        subdir_error,
        ports,
        started_at,
        health,
        ..
    } = live;
    let uptime_seconds = started_at.and_then(|start| {
        let now = Timestamp::now();
        (start <= now).then(|| (now - start).as_secs())
    });
    Status {
        secret_mappings: binding.secret_mappings.clone(),
        secrets,
        started_at,
        uptime_seconds,
        health,
        workspace_health,
        identity,
        subdir_error,
        agent_mount: runtime.agent_mount,
        provider: target.provider_name,
        container,
        state,
        observed,
        source,
        devcontainer: target.devcontainer,
        setup: SetupState::from_target(binding),
        pending_hook: binding.pending_hook,
        git_ref: target.git_ref,
        git_checkout_ref: git.reference,
        git_branch: git.branch,
        git_remote_ref: git.remote,
        git_warnings: git.warnings,
        subdir: target.subdir.map(String::from),
        recorded_raw_run_args: runtime.recorded_raw_run_args,
        ports,
        network_mode: runtime
            .network_mode
            .map(podman::ObservedNetworkMode::as_str),
        security_options: runtime.security_options.map(|options| {
            options
                .iter()
                .map(|option| match option.as_str() {
                    "label=disable" => "label=disable",
                    "no-new-privileges" => "no-new-privileges",
                    "seccomp=unconfined" => "seccomp=unconfined",
                    "apparmor=unconfined" => "apparmor=unconfined",
                    _ => "unexpected security option",
                })
                .collect()
        }),
        observed_capability_additions: runtime.cap_add.map(|capabilities| {
            capabilities
                .iter()
                .map(|name| {
                    crate::devcontainer::capability::Capability::parse(name).map_or(
                        "unexpected capability",
                        crate::devcontainer::capability::Capability::as_str,
                    )
                })
                .collect()
        }),
    }
}

struct LiveStatus {
    secrets: Option<podman::secrets::Inventory>,
    container: String,
    state: String,
    observed: ObservedState,
    source: String,
    runtime: podman::RuntimeObservation,
    identity: SessionIdentity,
    subdir_error: Option<String>,
    ports: PortStatus,
    started_at: Option<Timestamp>,
    health: Option<String>,
    current: Option<podman::ManagedContainer>,
    project: Option<super::Project>,
}

fn live_status(
    executor: &Executor,
    workspace: &str,
    target: &super::ResolvedTarget,
    binding: &WorkspaceTarget,
    request: StatusRequest,
    resolved: container::TargetContainer,
    observed: ObservedState,
) -> Result<LiveStatus> {
    let container::TargetContainer { name, current, .. } = resolved;
    let mut runtime = current
        .as_ref()
        .map(|container| podman::observe_runtime(executor, &container.id, request.secrets))
        .transpose()?
        .unwrap_or_default();
    // A repository can bind its own directory at the agent target.
    if let Some(container) = &current {
        runtime.agent_mount = runtime.agent_mount.map(|_| {
            super::agent::trusted_mount(
                container,
                &binding.agent_generations,
                runtime.agent_source.as_deref(),
            )
        });
    }
    let checkout = match checkout_path(executor, workspace, target) {
        Ok(root) => Some(root),
        // An undecidable shared checkout, including one whose rival provider
        // is unreachable, must not hide or misreport this target's container.
        Err(error) if current.is_some() && error.is::<AmbiguousCheckout>() => None,
        Err(error) => return Err(error),
    };
    let mut subdir_error = None;
    let root = if let Some(checkout) = checkout.clone() {
        match target.workspace_root(executor, checkout) {
            Ok(root) => Some(root),
            Err(error) if error.is::<ProviderUnavailable>() => return Err(error),
            Err(error) => {
                subdir_error = Some(format!("{error:#}"));
                None
            }
        }
    } else {
        None
    };
    let project = match root {
        Some(root) => status_project(
            executor,
            workspace,
            target,
            root,
            &mut subdir_error,
            request.health && observed == ObservedState::Running,
        )?,
        None => None,
    };
    let secrets = if request.secrets {
        super::secrets::observe(
            executor,
            workspace,
            target,
            binding,
            current.as_ref(),
            project.as_ref(),
            runtime.tmpfs.as_deref(),
        )?
    } else {
        None
    };
    let identity = session_identity(
        executor,
        workspace,
        target,
        current.as_ref(),
        project.as_ref(),
        &runtime,
    );
    let ports = observe_ports(executor, target, current.as_ref(), project.as_ref());
    let (started_at, health) = running_observation(current.as_ref());
    let state = current
        .as_ref()
        .map_or_else(|| "missing".to_owned(), |c| c.status.clone());
    let source = checkout.map_or_else(|| target.source.clone(), CheckoutRoot::into_string);
    Ok(LiveStatus {
        secrets,
        started_at,
        health,
        container: name,
        state,
        observed,
        source,
        runtime,
        identity,
        subdir_error,
        ports,
        current,
        project,
    })
}

fn session_identity(
    executor: &Executor,
    workspace: &str,
    target: &super::ResolvedTarget,
    current: Option<&podman::ManagedContainer>,
    project: Option<&super::Project>,
    runtime: &podman::RuntimeObservation,
) -> SessionIdentity {
    let mut identity = SessionIdentity::default();
    if let Some(container) = current {
        if !target.is_compose {
            identity.mapping.recorded.clone_from(&container.mapping);
            identity.mapping.observed.clone_from(&runtime.userns_mode);
            identity.mapping.mismatch = container
                .mapping
                .as_ref()
                .zip(runtime.userns_mode.as_deref())
                .and_then(|(record, mode)| record.mismatch(mode));
        }
        identity.metadata = if target.is_compose {
            None
        } else if container.image_metadata.is_some() {
            Some("recorded")
        } else {
            Some("legacy")
        };
        if let Some(project) = project {
            let (user, origin) = crate::devcontainer::image_metadata::effective_user(
                project.config().environment.remote_user.as_deref(),
                container
                    .image_metadata
                    .as_deref()
                    .filter(|_| !target.is_compose),
            );
            if identity
                .mapping
                .recorded
                .as_ref()
                .is_some_and(|m| m.automatic().is_some())
            {
                if let Ok(user) = super::mapping::session_user(
                    project,
                    container,
                    false,
                    workspace,
                    executor.provider_name(),
                ) {
                    identity.user = user;
                    identity.source = Some("automatic mapping");
                }
            } else {
                identity.user = user.map(str::to_owned);
                identity.source = Some(origin);
            }
        }
    }
    identity
}

fn running_observation(
    current: Option<&podman::ManagedContainer>,
) -> (Option<Timestamp>, Option<String>) {
    let running = current.filter(|container| container.status == "running");
    let started_at = running
        .and_then(|container| container.started_at.as_deref())
        .and_then(|value| value.parse::<Timestamp>().ok())
        .filter(|time| *time > Timestamp::UNIX_EPOCH);
    let health = running.and_then(|container| container.health.clone());
    (started_at, health)
}

/// Read the project for the session identity. Reading verifies the
/// subdirectory again and the configuration it holds; report that failure
/// like the first resolution. Configuration load failures leave the
/// independently observed container state intact.
fn status_project(
    executor: &Executor,
    workspace: &str,
    target: &super::ResolvedTarget,
    root: super::root::WorkspaceRoot,
    subdir_error: &mut Option<String>,
    required: bool,
) -> Result<Option<super::Project>> {
    let devcontainer = target.devcontainer.as_deref();
    match super::load_project(
        executor,
        root,
        None,
        devcontainer,
        workspace,
        super::selection::Prompt::Never,
    ) {
        Ok(project) => Ok(Some(project)),
        Err(error) if required => {
            Err(error).context("load the running workspace configuration for health")
        }
        Err(error) if error.is::<UnverifiedSubdir>() => {
            *subdir_error = Some(format!("{error:#}"));
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}

/// The canonical spellings the configuration requests, also for `check`.
pub(super) fn requested_ports(runtime: &super::project::RuntimeState) -> Option<Vec<String>> {
    let ports = match runtime {
        super::project::RuntimeState::Resolved(options) => options.published_ports(),
        super::project::RuntimeState::Pending(template) => template.published_ports(),
        super::project::RuntimeState::Invalid(_) => return None,
    };
    Some(ports.iter().map(ToString::to_string).collect())
}

pub(crate) fn list(store: &Store) -> Result<Vec<WorkspaceStatus>> {
    let config = store.load()?;
    Ok(list_configured(&config, None))
}

pub(crate) fn list_configured(config: &Config, provider: Option<&str>) -> Vec<WorkspaceStatus> {
    let mut workspaces = Vec::new();
    let mut runtimes = BTreeMap::new();
    for (workspace_name, workspace) in &config.workspaces {
        let mut targets = Vec::new();
        for (provider_name, target) in &workspace.targets {
            if provider.is_some_and(|name| provider_name != name) {
                continue;
            }
            let runtime = runtimes
                .entry(provider_name.as_str())
                .or_insert_with(|| provider_runtime(config, provider_name, provider.is_some()));
            let state = match runtime {
                Ok(executor) => observe_target(executor, workspace_name, target),
                Err(state) => *state,
            };
            targets.push(TargetStatus {
                provider: provider_name.clone(),
                state,
                source: target.source.clone(),
                setup_pending: !matches!(SetupState::from_target(target), SetupState::Complete),
            });
        }
        if provider.is_none() || !targets.is_empty() {
            workspaces.push(WorkspaceStatus {
                workspace: workspace_name.clone(),
                targets,
            });
        }
    }
    workspaces
}

fn provider_runtime(
    config: &Config,
    provider_name: &str,
    noninteractive: bool,
) -> Result<Executor, ObservedState> {
    let Some(provider) = config.provider(provider_name) else {
        return Err(ObservedState::Error);
    };
    let executor = Executor::new(provider_name, provider);
    let executor = if noninteractive {
        executor.noninteractive()
    } else {
        executor
    };
    if let Err(error) = podman::check_available(&executor) {
        return Err(if error.is::<ProviderUnavailable>() {
            ObservedState::Unreachable
        } else {
            ObservedState::Error
        });
    }
    Ok(executor)
}

fn observe_target(
    executor: &Executor,
    workspace: &str,
    binding: &WorkspaceTarget,
) -> ObservedState {
    match container::resolve(executor, workspace, binding.into())
        .and_then(|resolved| observed_container(&resolved, binding))
    {
        Ok(state) => state,
        Err(error) if error.is::<ProviderUnavailable>() => ObservedState::Unreachable,
        Err(_) => ObservedState::Error,
    }
}

fn observed_container(
    resolved: &container::TargetContainer,
    binding: &WorkspaceTarget,
) -> Result<ObservedState> {
    ensure!(
        !binding.purge_pending || resolved.current.is_none(),
        "another container holds the name {:?} during a pending checkout purge",
        resolved.name
    );
    Ok(match resolved.current.as_ref() {
        Some(container) if container.status == "running" => ObservedState::Running,
        Some(container) if container.is_stopped() => ObservedState::Stopped,
        Some(_) => ObservedState::Error,
        None => ObservedState::Missing,
    })
}

fn observe_ports(
    executor: &Executor,
    target: &super::ResolvedTarget,
    current: Option<&podman::ManagedContainer>,
    project: Option<&super::Project>,
) -> PortStatus {
    // Compose rejects appPort, so it requests nothing sshpod publishes.
    let mut ports = PortStatus {
        requested: project
            .filter(|project| {
                !matches!(
                    project.config().source,
                    crate::devcontainer::ContainerSource::Compose(_)
                )
            })
            .and_then(|project| requested_ports(project.runtime())),
        published: None,
    };
    if let Some(container) = current {
        // A separate bounded query: its failure leaves every other field.
        // Compose mappings are not observed: on a Podman machine guest the
        // engine drops their stored loopback address, so the reported
        // scope would be wrong.
        let compose = target.is_compose || container.compose_project.is_some();
        ports.published = (container.status == "running" && !compose)
            .then(|| podman::published_ports(executor, &container.id))
            .flatten();
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::SetupState;

    #[test]
    fn every_setup_state_names_its_recovery_command() {
        let recovery = |state: SetupState| state.recovery("demo", "vm");
        assert_eq!(recovery(SetupState::Complete), None);
        assert_eq!(
            recovery(SetupState::PendingHooks).as_deref(),
            Some("sshpod up demo --provider vm")
        );
        assert_eq!(
            recovery(SetupState::InterruptedRebuild).as_deref(),
            Some("sshpod rebuild demo --provider vm")
        );
        assert_eq!(
            recovery(SetupState::PendingPurge).as_deref(),
            Some("sshpod delete demo --provider vm --purge")
        );
    }
}
