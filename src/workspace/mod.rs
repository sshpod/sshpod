//! Coordinate workspace operations across source, project, and runtime phases.

mod account_mounts;
mod agent;
mod capacity;
mod client_files;
mod companion;
mod compatibility;
mod compose;
mod container;
mod default_mount;
mod dotfiles;
mod environment;
mod features;
mod forward;
mod git_identity;
mod git_status;
pub(crate) use git_identity::{ClientConfigPaths, ClientIdentity};
mod lifecycle;
mod logs;
mod mapping;
mod plan;
mod project;
mod publish;
mod pull;
mod purge;
mod rebuild;
mod removal;
mod root;
mod runtime;
mod runtime_policy;
pub(crate) mod secrets;
mod selection;
mod session;
mod source;
mod ssh_environment;
mod startup;
mod status;
mod substitution;
mod target;
mod user_env;
mod worktrees;
use target::{SourceRequest, resolve_up_target};

pub(crate) use capacity::{gpu_warning, shortfalls};
pub(crate) use compatibility::{Compatibility, FeatureReport, check_compatibility};
use environment::{
    resolved_container_environment, resolved_mounts, resolved_remote_environment,
    substituted_workspace_folder,
};
pub(crate) use forward::forward;
pub(crate) use logs::read_latest_log;
use project::{Project, load_project};
pub(crate) use pull::pull;
pub(crate) use rebuild::rebuild;
pub(crate) use removal::{delete, delete_with_purge};
use root::{CheckoutRoot, WorkspaceRoot};
use runtime::ensure_runtime_supported;
use runtime_policy::{ApprovalCommand, RuntimeApproval};
pub(crate) use session::{
    OpenSshSetup, OpenSshTransport, SessionOptions, Started, enter, enter_monitor, enter_openssh,
    enter_recoverable, enter_with_environment, setup_openssh,
};
pub(crate) use source::{CHECKOUT_PARENT, source_input};
use source::{CheckoutRival, checkout_path, prepare_source};
pub(crate) use status::{
    ObservedState, SetupState, Status, TargetStatus, WorkspaceStatus, list, list_configured,
    status, status_with_health,
};
pub(crate) use substitution::customizations;
pub(crate) use user_env::ProbeSetting;
#[cfg(test)]
pub(crate) use user_env::ProbeSource;

use std::{
    fmt::Write,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::{
    config::{AllowList, Config, LockGuard, Store, TargetWrite, WorkspaceSubdir, WorkspaceTarget},
    devcontainer::{ContainerSource, Diagnostic},
    podman,
    provider::{Executor, Provider, facts::StorageTarget, validate_name},
};

/// The operation `up` reports for a container it created.
pub(crate) const CREATED: &str = "created and started";

#[derive(Debug)]
pub(crate) struct UpResult {
    pub(crate) workspace: String,
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) operation: &'static str,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) legacy: bool,
}

impl UpResult {
    /// Whether this `up` created the container, as opposed to resuming it.
    pub(crate) fn created(&self) -> bool {
        self.operation == CREATED
    }
}

#[derive(Debug)]
pub(crate) struct DownResult {
    pub(crate) workspace: String,
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) already_stopped: bool,
}

#[derive(Clone, Debug)]
struct ResolvedTarget {
    is_compose: bool,
    agent: agent::Policy,
    provider_name: String,
    provider: Provider,
    source: String,
    git_ref: Option<String>,
    devcontainer: Option<String>,
    container_name: Option<String>,
    checkout: Option<String>,
    checkout_token: Option<crate::config::CheckoutToken>,
    checkout_rivals: Vec<CheckoutRival>,
    subdir: Option<WorkspaceSubdir>,
    physical_subdir: Option<WorkspaceSubdir>,
}

impl ResolvedTarget {
    fn new(
        config: &Config,
        workspace: &str,
        provider_name: String,
        provider: Provider,
        binding: &WorkspaceTarget,
    ) -> Self {
        Self {
            is_compose: binding.compose.is_some(),
            agent: agent::Policy::Off,
            checkout_rivals: source::checkout_rivals(
                config,
                workspace,
                &provider_name,
                &provider,
                binding,
            ),
            provider_name,
            provider,
            source: binding.source.clone(),
            git_ref: binding.git_ref.clone(),
            devcontainer: binding.devcontainer.clone(),
            container_name: binding.container_name.clone(),
            checkout: binding.checkout.clone(),
            checkout_token: binding.checkout_token.clone(),
            subdir: binding.subdir.clone(),
            physical_subdir: binding.physical_subdir.clone(),
        }
    }

    fn name_record(&self) -> container::NameRecord<'_> {
        container::NameRecord {
            recorded: self.container_name.as_deref(),
            compose: self.is_compose,
        }
    }

    fn workspace_root(&self, executor: &Executor, checkout: CheckoutRoot) -> Result<WorkspaceRoot> {
        WorkspaceRoot::resolve(
            executor,
            checkout,
            self.subdir.as_ref(),
            self.physical_subdir.as_ref(),
        )
        .inspect_err(|_| logs::record_failure("Could not resolve the workspace subdirectory"))
    }
}

/// Read a configured target's project from its workspace root, as every
/// command after `up` does.
fn load_target_project(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<Project> {
    let checkout = checkout_path(executor, workspace, target)?;
    let root = target.workspace_root(executor, checkout)?;
    load_project(
        executor,
        root,
        None,
        target.devcontainer.as_deref(),
        workspace,
        selection::Prompt::Terminal,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct UpRequest<'a> {
    pub(crate) forward_agent: Option<bool>,
    pub(crate) workspace: &'a str,
    pub(crate) provider: Option<&'a str>,
    pub(crate) devcontainer: Option<&'a str>,
    pub(crate) repo: Option<&'a str>,
    pub(crate) git_ref: Option<&'a str>,
    pub(crate) subdir: Option<&'a WorkspaceSubdir>,
    pub(crate) current_directory: &'a Path,
    pub(crate) allow: &'a AllowList,
}

pub(crate) fn up(store: &Store, request: UpRequest<'_>) -> Result<UpResult> {
    let UpRequest {
        forward_agent,
        workspace: workspace_name,
        provider: requested_provider,
        devcontainer: requested_devcontainer,
        repo: requested_repo,
        git_ref,
        subdir,
        current_directory,
        allow,
    } = request;
    ensure!(
        allow.is_empty() || requested_provider.is_some(),
        "--allow requires --provider"
    );
    validate_name(workspace_name, "workspace")?;
    let snapshot = store.load()?;
    let provider_name = select_up_provider(&snapshot, workspace_name, requested_provider)?;
    let _guards = TargetGuards::acquire(store, workspace_name, &provider_name)?;
    let mut config = store.load_locked()?;
    removal::require_idle(&config, workspace_name, &provider_name)?;
    config.ensure_unique_recorded_names(workspace_name, &provider_name)?;
    if requested_provider.is_none() {
        revalidate_up_provider(&snapshot, &config, workspace_name, &provider_name)?;
    }
    let (mut target, write) = resolve_up_target(
        &mut config,
        workspace_name,
        &provider_name,
        SourceRequest {
            repo: requested_repo,
            git_ref,
            subdir,
        },
        current_directory,
    )?;

    let matching_ref = git_ref.filter(|reference| target.git_ref.as_deref() != Some(*reference));
    if let Some(reference) = matching_ref {
        target.git_ref = Some(reference.to_owned());
    }
    target.agent = agent::Policy::resolve(&config, &target.provider_name, forward_agent);
    let approval = RuntimeApproval::for_provider(
        &config,
        store,
        &target.provider_name,
        allow,
        ApprovalCommand::Create,
    )?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    start_target(
        store,
        &mut config,
        workspace_name,
        &target.provider_name,
        write,
        |checkpoint| {
            start_project(
                checkpoint,
                &executor,
                &target,
                StartRequest::Up {
                    devcontainer: requested_devcontainer,
                    matching_ref,
                },
                &approval,
                &mut user_env::UserEnvCache::default(),
            )
        },
    )
}

/// Held for a whole lifecycle operation on one target: the target lock
/// excludes every other operation on it, and the shared provider lock keeps
/// the provider from being deleted underneath it.
struct TargetGuards {
    _target: LockGuard,
    _provider: LockGuard,
}

impl TargetGuards {
    fn acquire(store: &Store, workspace: &str, provider: &str) -> Result<Self> {
        let target = store.lock_target(workspace, provider)?;
        Ok(Self {
            _target: target,
            _provider: store.lock_provider_shared(provider)?,
        })
    }
}

/// Guard a configured target for lifecycle work, refusing it before any
/// runtime or Git call while another target records the same names.
fn guard_configured_target(
    store: &Store,
    workspace: &str,
    requested_provider: Option<&str>,
) -> Result<(TargetGuards, Config, ResolvedTarget)> {
    let (guards, config, target) = guard_target(store, workspace, requested_provider)?;
    removal::require_idle(&config, workspace, &target.provider_name)?;
    config.ensure_unique_recorded_names(workspace, &target.provider_name)?;
    Ok((guards, config, target))
}

/// Choose a configured target from an unlocked snapshot, so a provider prompt
/// never runs under a lock. Then take its guards and revalidate the choice
/// against the configuration as it is once no other commit is in flight.
/// Deletion uses this directly because it is the remedy for colliding names.
fn guard_target(
    store: &Store,
    workspace: &str,
    requested_provider: Option<&str>,
) -> Result<(TargetGuards, Config, ResolvedTarget)> {
    let provider =
        resolve_configured_target(&store.load()?, workspace, requested_provider)?.provider_name;
    let guards = TargetGuards::acquire(store, workspace, &provider)?;
    let config = store.load_locked()?;
    let target = resolve_configured_target(&config, workspace, Some(&provider))?;
    Ok((guards, config, target))
}

/// Start a configured target for `ssh --start`. The returned [`Started`]
/// lets the session that follows reuse what startup read.
pub(crate) fn resume_for_attach(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    forward_agent: Option<bool>,
    explicit_env: bool,
) -> Result<(String, Option<UpResult>, Started)> {
    validate_name(workspace, "workspace")?;
    // The guards drop on return, before the interactive session starts.
    let (_guards, mut config, mut target) = guard_configured_target(store, workspace, provider)?;
    target.agent = agent::Policy::resolve(&config, &target.provider_name, forward_agent);
    let approval = RuntimeApproval::for_provider(
        &config,
        store,
        &target.provider_name,
        &AllowList::new(),
        ApprovalCommand::Attach,
    )?;
    let binding = binding_mut(&mut config, workspace, &target.provider_name)?;
    binding.require_completed_legacy_sync(workspace, &target.provider_name)?;
    let pending_hook = binding.pending_hook.is_some();
    rebuild::require_idle(&config, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let resolved = container::resolve(&executor, workspace, target.name_record())?;
    let recorded = resolved.record(binding_mut(&mut config, workspace, &target.provider_name)?);
    let request = StartRequest::Attach {
        explicit_env,
        existing: resolved.current.is_some(),
        compose: target.is_compose
            || resolved
                .current
                .as_ref()
                .is_some_and(|container| container.compose_project.is_some()),
    };
    let running = resolved
        .current
        .as_ref()
        .is_some_and(|container| container.status == "running");
    // Startup persists the name at its first checkpoint, after approval.
    let ready_to_attach = running && !pending_hook;
    if recorded && ready_to_attach {
        store.commit_target(
            &config,
            workspace,
            &target.provider_name,
            TargetWrite::Update,
        )?;
    }
    let ready = if let Some(container) = resolved.current.filter(|_| ready_to_attach) {
        let binding = binding_mut(&mut config, workspace, &target.provider_name)?;
        let project = secrets::provision_for_attach(
            store, &executor, workspace, &target, binding, &container,
        )?;
        Some(session::ReadyContainer::new(
            workspace,
            &executor,
            resolved.name,
            container,
            project,
        ))
    } else {
        None
    };
    let mut user_environment = user_env::UserEnvCache::default();
    let startup = (!ready_to_attach)
        .then(|| {
            crate::progress::timed("Starting", workspace, || {
                start_target(
                    store,
                    &mut config,
                    workspace,
                    &target.provider_name,
                    TargetWrite::Update,
                    |checkpoint| {
                        start_project(
                            checkpoint,
                            &executor,
                            &target,
                            request,
                            &approval,
                            &mut user_environment,
                        )
                    },
                )
            })
        })
        .transpose()?;
    Ok((
        target.provider_name,
        startup,
        Started {
            ready,
            environment: executor.bound_environment(),
            user_environment,
        },
    ))
}

#[derive(Clone, Copy)]
enum StartRequest<'a> {
    Up {
        devcontainer: Option<&'a str>,
        matching_ref: Option<&'a str>,
    },
    Attach {
        explicit_env: bool,
        existing: bool,
        compose: bool,
    },
}

fn start_target(
    store: &Store,
    config: &mut Config,
    workspace_name: &str,
    provider_name: &str,
    write: TargetWrite,
    start: impl FnOnce(&mut startup::Checkpoint<'_>) -> Result<UpResult>,
) -> Result<UpResult> {
    logs::record_attempt(store, workspace_name, provider_name, "Startup", || {
        let mut checkpoint =
            startup::Checkpoint::new(store, config, workspace_name, provider_name, write);
        start(&mut checkpoint)
    })
}

fn warn_multiline_remote_environment(
    executor: &Executor,
    project: &Project,
    workspace: &str,
) -> Result<()> {
    let source = project.root()?;
    let variables = crate::devcontainer::Variables {
        source,
        folder: project
            .config()
            .workspace
            .folder
            .as_deref()
            .unwrap_or("/workspace"),
        workspace,
        provider: executor.provider_name(),
    };
    for diagnostic in ssh_environment::multiline_diagnostics(
        &project.config().environment.remote,
        &variables,
        |key| executor.environment(key),
    ) {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "[{}] {}: {}",
                diagnostic.code, diagnostic.path, diagnostic.message
            ),
        );
    }
    Ok(())
}

fn start_project(
    checkpoint: &mut startup::Checkpoint<'_>,
    executor: &Executor,
    target: &ResolvedTarget,
    request: StartRequest<'_>,
    approval: &RuntimeApproval,
    user_environment: &mut user_env::UserEnvCache,
) -> Result<UpResult> {
    let workspace_name = checkpoint.workspace;
    rebuild::require_idle(checkpoint.config, workspace_name, &target.provider_name)?;
    executor.progress(format_args!("Preparing the workspace source"));
    let matching_ref = match request {
        StartRequest::Up { matching_ref, .. } => matching_ref,
        StartRequest::Attach { .. } => None,
    };
    let checkout = prepare_source(executor, workspace_name, target, matching_ref.is_some())
        .inspect_err(|_| {
            logs::record_failure("Could not prepare the workspace checkout");
        })?;
    checkpoint.record_checkout(&checkout, matching_ref)?;
    let root = target.workspace_root(executor, checkout.root)?;
    executor.progress(format_args!("Loading the Dev Container configuration"));
    let project = load_project(
        executor,
        root,
        match request {
            StartRequest::Up { devcontainer, .. } => devcontainer,
            StartRequest::Attach { .. } => None,
        },
        target.devcontainer.as_deref(),
        workspace_name,
        selection::Prompt::Terminal,
    )?;
    if matches!(request, StartRequest::Up { .. }) {
        warn_multiline_remote_environment(executor, &project, workspace_name)?;
    }
    // A new binding learns where its subdirectory leads here; later reads
    // must find the same directory.
    if let Some(physical) = project.physical_subdir() {
        checkpoint
            .target()?
            .physical_subdir
            .get_or_insert_with(|| physical.clone());
    }
    ensure_runtime_supported(&project).inspect_err(|_| {
        logs::record_failure("The Dev Container configuration uses unsupported runtime settings");
    })?;
    executor.progress(format_args!("Checking Podman availability"));
    check_podman_and_capacity(executor, &project, project.root()?)?;
    let mut policy = target.agent;
    if let StartRequest::Attach {
        explicit_env,
        existing,
        compose,
    } = request
    {
        if policy == agent::Policy::Provider
            && (compose || matches!(project.config().source, ContainerSource::Compose(_)))
        {
            // A provider default cannot add a Compose mount during attach.
            policy = agent::Policy::Off;
        }
        policy.check_env(explicit_env)?;
        if existing && policy == agent::Policy::Provider {
            policy = agent::Policy::Off;
        }
    }
    if let ContainerSource::Compose(compose) = &project.config().source {
        secrets::check_compose(checkpoint.target()?)?;
        return compose::start(
            checkpoint,
            executor,
            &project,
            compose,
            user_environment,
            policy,
        );
    }
    ensure!(
        compose_state(checkpoint.config, workspace_name, &target.provider_name).is_none(),
        "workspace is bound to a Compose project; restore its Compose configuration or delete the workspace before changing source type"
    );
    startup::start_project(
        checkpoint,
        executor,
        &project,
        approval,
        user_environment,
        policy,
    )
}

/// Facts ride on the Podman version check, so `up` adds no round trip. They
/// describe the checkout after source preparation, so a first clone is measured
/// after it was written.
fn check_podman_and_capacity(executor: &Executor, project: &Project, checkout: &str) -> Result<()> {
    let Some(requirements) = project.config().host_requirements else {
        podman::check_available(executor)?;
        return Ok(());
    };
    let mut warnings = Vec::new();
    if requirements.needs_facts() {
        let storage = if requirements.storage.is_some() {
            StorageTarget::path(checkout)
        } else {
            StorageTarget::Unmeasured
        };
        let facts = podman::check_available_with_facts(executor, &storage)?;
        warnings = shortfalls(&requirements, &facts, &storage);
    } else {
        podman::check_available(executor)?;
    }
    warnings.extend(gpu_warning(&requirements).map(str::to_owned));
    for warning in warnings {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!("[{}] {warning}", executor.provider_name()),
        );
    }
    Ok(())
}

pub(crate) fn down(
    store: &Store,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<DownResult> {
    validate_name(workspace_name, "workspace")?;
    let (_guards, mut config, target) =
        guard_configured_target(store, workspace_name, requested_provider)?;
    rebuild::require_idle(&config, workspace_name, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    executor.progress(format_args!("Checking the workspace container"));
    podman::check_available(&executor)?;
    let resolved = container::resolve(&executor, workspace_name, target.name_record())?;
    if resolved.record(binding_mut(
        &mut config,
        workspace_name,
        &target.provider_name,
    )?) {
        store.commit_target(
            &config,
            workspace_name,
            &target.provider_name,
            TargetWrite::Update,
        )?;
    }
    let already_stopped =
        if let Some(state) = compose_state(&config, workspace_name, &target.provider_name) {
            compose::stop(&executor, resolved.current.as_ref(), state)?;
            // Companion services may have been running while the primary was stopped.
            false
        } else {
            stop_container(&executor, workspace_name, &resolved)?
        };
    Ok(DownResult {
        workspace: workspace_name.to_owned(),
        provider: target.provider_name,
        container: resolved.name,
        already_stopped,
    })
}

fn stop_container(
    executor: &Executor,
    workspace_name: &str,
    container: &container::TargetContainer,
) -> Result<bool> {
    let current = container.current.as_ref().with_context(|| {
        format!(
            "workspace {workspace_name:?} has no container on provider {:?}",
            executor.provider_name()
        )
    })?;
    let already_stopped = current.is_stopped();
    if !already_stopped {
        ensure!(
            current.status == "running",
            "container {} is {}; cannot stop it",
            container.name,
            current.status
        );
        executor.progress(format_args!("Stopping the container"));
        podman::stop(executor, &current.id)?;
    }
    Ok(already_stopped)
}

fn binding_mut<'a>(
    config: &'a mut Config,
    workspace: &str,
    provider: &str,
) -> Result<&'a mut WorkspaceTarget> {
    config
        .workspaces
        .get_mut(workspace)
        .and_then(|w| w.targets.get_mut(provider))
        .context("workspace target disappeared")
}

fn compose_state<'a>(
    config: &'a Config,
    workspace: &str,
    provider: &str,
) -> Option<&'a crate::config::ComposeState> {
    config
        .workspaces
        .get(workspace)?
        .targets
        .get(provider)?
        .compose
        .as_ref()
}

fn select_up_provider(
    config: &Config,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<String> {
    let provider_name = if let Some(name) = requested_provider {
        name.to_owned()
    } else {
        let candidates = up_candidates(config, workspace_name);
        ensure!(
            !candidates.is_empty(),
            "no providers configured; run `sshpod provider add local --type local`"
        );
        selection::choose_provider(workspace_name, &candidates, preferred(config, &candidates))?
    };
    ensure!(
        config.providers.contains_key(&provider_name),
        "provider {provider_name:?} does not exist"
    );
    Ok(provider_name)
}

/// A configured workspace chooses among its own targets; a new workspace
/// chooses among every provider.
fn up_candidates(config: &Config, workspace_name: &str) -> Vec<String> {
    config.workspaces.get(workspace_name).map_or_else(
        || config.providers.keys().cloned().collect(),
        |workspace| workspace.targets.keys().cloned().collect(),
    )
}

/// `up` without `--provider` chooses from an unlocked snapshot so a prompt
/// never runs under a lock. Refuse before any runtime work if the
/// configuration loaded under the lock no longer leads to that choice, rather
/// than bind the workspace to a provider the operator did not pick. An
/// interactive pick stays valid while the fresh candidates still include it
/// and nothing now forces a different provider.
fn revalidate_up_provider(
    snapshot: &Config,
    fresh: &Config,
    workspace_name: &str,
    chosen: &str,
) -> Result<()> {
    let candidates = up_candidates(fresh, workspace_name);
    let forced = match candidates.as_slice() {
        [only] => Some(only.as_str()),
        _ => preferred(fresh, &candidates),
    };
    let unchanged = snapshot.workspaces.contains_key(workspace_name)
        == fresh.workspaces.contains_key(workspace_name)
        && candidates.iter().any(|candidate| candidate == chosen)
        && forced.is_none_or(|provider| provider == chosen);
    ensure!(
        unchanged,
        "the configuration of workspace {workspace_name:?} changed while sshpod was starting; run the command again"
    );
    Ok(())
}

fn preferred<'a>(config: &'a Config, candidates: &[String]) -> Option<&'a str> {
    config
        .default_provider
        .as_deref()
        .filter(|name| candidates.iter().any(|candidate| candidate == name))
}

pub(crate) fn connection_provider(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
) -> Result<String> {
    configured_connection_provider(&store.load()?, workspace, provider)
}

pub(crate) fn configured_connection_provider(
    config: &Config,
    workspace: &str,
    provider: Option<&str>,
) -> Result<String> {
    validate_name(workspace, "workspace")?;
    Ok(resolve_configured_target(config, workspace, provider)?.provider_name)
}

fn resolve_configured_target(
    config: &Config,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<ResolvedTarget> {
    let workspace = config
        .workspaces
        .get(workspace_name)
        .with_context(|| format!("workspace {workspace_name:?} is not configured; use sshpod up {workspace_name} from its checkout"))?;
    let candidates = workspace.targets.keys().cloned().collect::<Vec<_>>();
    let provider_name = selection::choose_provider(
        workspace_name,
        &candidates,
        requested_provider.or_else(|| preferred(config, &candidates)),
    )?;
    let provider = config
        .provider(&provider_name)
        .context("workspace target references a missing provider")?
        .clone();
    let target = workspace
        .targets
        .get(&provider_name)
        .context("selected workspace target disappeared")?;
    Ok(ResolvedTarget::new(
        config,
        workspace_name,
        provider_name,
        provider,
        target,
    ))
}

fn new_token() -> Result<String> {
    let mut bytes = Vec::with_capacity(16);
    File::open("/dev/urandom")?
        .take(16)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() == 16, "short read from /dev/urandom");
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(token, "{byte:02x}")?;
    }
    Ok(token)
}

fn join_path(base: &str, relative: &str) -> String {
    let relative = Path::new(relative);
    if relative.is_absolute() {
        relative.display().to_string()
    } else {
        PathBuf::from(base).join(relative).display().to_string()
    }
}

#[cfg(test)]
mod tests;
