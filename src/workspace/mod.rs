//! Coordinate workspace operations across source, project, and runtime phases.

mod compatibility;
mod compose;
mod dotfiles;
mod environment;
mod features;
mod forward;
mod lifecycle;
mod logs;
mod plan;
mod project;
mod pull;
mod rebuild;
mod removal;
mod runtime;
mod selection;
mod session;
mod source;
mod startup;
mod status;
mod substitution;

pub(crate) use compatibility::{Compatibility, check_compatibility};
use environment::{
    resolved_container_environment, resolved_mounts, resolved_remote_environment,
    substituted_workspace_folder,
};
pub(crate) use forward::forward;
pub(crate) use logs::read_latest_log;
use project::{Project, load_project};
pub(crate) use pull::pull;
pub(crate) use rebuild::rebuild;
pub(crate) use removal::delete;
use runtime::ensure_runtime_supported;
pub(crate) use session::{enter, enter_with_environment, open_relay, open_shell};
pub(crate) use source::source_input;
use source::{checkout_path, infer_source, prepare_source, validate_git_ref};
pub(crate) use status::{
    ObservedState, SetupState, Status, TargetStatus, WorkspaceStatus, list, status,
};
pub(crate) use substitution::customizations;

use std::{
    fmt::Write,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::{
    config::{Config, Store, WorkspaceTarget},
    devcontainer::{ContainerSource, Diagnostic},
    podman,
    provider::{Executor, Provider, validate_name, validate_network_git_source},
};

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
    pub(crate) fn emit_diagnostics(&self) {
        use crate::progress::{self, Level};

        if self.legacy {
            progress::emit(
                Level::Warn,
                format_args!(
                    "Legacy managed container has no creation fingerprint; compatibility could not be verified."
                ),
            );
        }
        for diagnostic in &self.diagnostics {
            progress::emit(
                Level::Warn,
                format_args!(
                    "[{}] {}: {}",
                    diagnostic.code, diagnostic.path, diagnostic.message
                ),
            );
        }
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
    provider_name: String,
    provider: Provider,
    source: String,
    git_ref: Option<String>,
    devcontainer: Option<String>,
}

pub(crate) fn up(
    store: &Store,
    workspace_name: &str,
    requested_provider: Option<&str>,
    requested_devcontainer: Option<&str>,
    requested_repo: Option<&str>,
    git_ref: Option<&str>,
    current_directory: &Path,
) -> Result<UpResult> {
    validate_name(workspace_name, "workspace")?;
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let target = resolve_up_target(
        &mut config,
        workspace_name,
        requested_provider,
        requested_repo,
        git_ref,
        current_directory,
    )?;

    start_target(
        store,
        &mut config,
        workspace_name,
        &target,
        requested_devcontainer,
    )
}

fn resume_for_attach(store: &Store, workspace: &str, provider: &str) -> Result<Option<UpResult>> {
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let target = resolve_configured_target(&config, workspace, Some(provider))?;
    let binding = config
        .workspaces
        .get(workspace)
        .and_then(|entry| entry.targets.get(&target.provider_name))
        .context("workspace target disappeared")?;
    binding.require_completed_legacy_sync(workspace, &target.provider_name)?;
    rebuild::require_idle(&config, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let name = container_name(workspace, &target.provider_name);
    let running = podman::managed_container(&executor, &name, workspace)?
        .is_some_and(|container| container.status == "running");
    (!running || binding.pending_hook.is_some())
        .then(|| {
            crate::progress::timed("Starting", workspace, || {
                start_target(store, &mut config, workspace, &target, None)
            })
        })
        .transpose()
}

fn start_target(
    store: &Store,
    config: &mut Config,
    workspace_name: &str,
    target: &ResolvedTarget,
    requested_devcontainer: Option<&str>,
) -> Result<UpResult> {
    logs::record_attempt(
        store,
        workspace_name,
        &target.provider_name,
        "Startup",
        || {
            start_project(
                store,
                config,
                workspace_name,
                target,
                requested_devcontainer,
            )
        },
    )
}

fn start_project(
    store: &Store,
    config: &mut Config,
    workspace_name: &str,
    target: &ResolvedTarget,
    requested_devcontainer: Option<&str>,
) -> Result<UpResult> {
    let executor = Executor::new(&target.provider_name, &target.provider);
    rebuild::require_idle(config, workspace_name, &target.provider_name)?;
    executor.progress(format_args!("Preparing the workspace source"));
    let source = prepare_source(&executor, workspace_name, target).inspect_err(|_| {
        logs::record_failure("Could not prepare the workspace checkout");
    })?;
    executor.progress(format_args!("Loading the Dev Container configuration"));
    let project = load_project(
        &executor,
        &source,
        requested_devcontainer,
        target.devcontainer.as_deref(),
        workspace_name,
    )?;
    ensure_runtime_supported(project.config()).inspect_err(|_| {
        logs::record_failure("The Dev Container configuration uses unsupported runtime settings");
    })?;
    executor.progress(format_args!("Checking Podman availability"));
    podman::check_available(&executor)?;
    if let ContainerSource::Compose(compose) = &project.config().source {
        return compose::start(store, config, &executor, workspace_name, &project, compose);
    }
    ensure!(
        compose_state(config, workspace_name, &target.provider_name).is_none(),
        "workspace is bound to a Compose project; restore its Compose configuration or delete the workspace before changing source type"
    );
    startup::start_project(store, config, &executor, workspace_name, &project)
}

pub(crate) fn down(
    store: &Store,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<DownResult> {
    validate_name(workspace_name, "workspace")?;
    let _lock = store.lock()?;
    let config = store.load()?;
    let target = resolve_configured_target(&config, workspace_name, requested_provider)?;
    rebuild::require_idle(&config, workspace_name, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    executor.progress(format_args!("Checking the workspace container"));
    podman::check_available(&executor)?;
    let container = container_name(workspace_name, &target.provider_name);
    let already_stopped =
        if let Some(state) = compose_state(&config, workspace_name, &target.provider_name) {
            compose::stop(&executor, workspace_name, state)?;
            // Companion services may have been running while the primary was stopped.
            false
        } else {
            stop_container(&executor, workspace_name, &container)?
        };
    Ok(DownResult {
        workspace: workspace_name.to_owned(),
        provider: target.provider_name,
        container,
        already_stopped,
    })
}

fn stop_container(executor: &Executor, workspace_name: &str, container: &str) -> Result<bool> {
    let current =
        podman::managed_container(executor, container, workspace_name)?.with_context(|| {
            format!(
                "workspace {workspace_name:?} has no container on provider {:?}",
                executor.provider_name()
            )
        })?;
    let already_stopped = current.is_stopped();
    if !already_stopped {
        ensure!(
            current.status == "running",
            "container {container} is {}; cannot stop it",
            current.status
        );
        executor.progress(format_args!("Stopping the container"));
        podman::stop(executor, &current.id)?;
    }
    Ok(already_stopped)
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

fn resolve_up_target(
    config: &mut Config,
    workspace_name: &str,
    requested_provider: Option<&str>,
    requested_repo: Option<&str>,
    git_ref: Option<&str>,
    current_directory: &Path,
) -> Result<ResolvedTarget> {
    let provider_name = if let Some(name) = requested_provider {
        name.to_owned()
    } else {
        let candidates = config.workspaces.get(workspace_name).map_or_else(
            || config.providers.keys().cloned().collect::<Vec<_>>(),
            |workspace| workspace.targets.keys().cloned().collect(),
        );
        ensure!(
            !candidates.is_empty(),
            "no providers configured; run `sshpod provider add local --type local`"
        );
        selection::choose_provider(workspace_name, &candidates, preferred(config, &candidates))?
    };
    let provider = config
        .providers
        .get(&provider_name)
        .with_context(|| format!("provider {provider_name:?} does not exist"))?
        .clone();
    if let Some(reference) = git_ref {
        ensure!(
            matches!(provider, Provider::Ssh { .. }),
            "--ref requires an SSH provider"
        );
        validate_git_ref(reference)?;
    }
    if let Some(repo) = requested_repo {
        ensure!(
            matches!(provider, Provider::Ssh { .. }),
            "--repo requires an SSH provider"
        );
        validate_network_git_source(repo)?;
    }
    if let Some(target) = config
        .workspaces
        .get(workspace_name)
        .and_then(|workspace| workspace.targets.get(&provider_name))
    {
        target.require_completed_legacy_sync(workspace_name, &provider_name)?;
        ensure!(
            requested_repo.is_none_or(|repo| repo == target.source),
            "workspace {workspace_name:?} already has a different source on provider {provider_name:?}; choose a different workspace name"
        );
        ensure!(
            git_ref.is_none_or(|reference| target.git_ref.as_deref() == Some(reference)),
            "workspace {workspace_name:?} already has a different Git ref; choose a new workspace name"
        );
        return Ok(ResolvedTarget {
            provider_name,
            provider,
            source: target.source.clone(),
            git_ref: target.git_ref.clone(),
            devcontainer: target.devcontainer.clone(),
        });
    }
    let source = match requested_repo {
        Some(repo) => repo.to_owned(),
        None => infer_source(&provider, current_directory)?,
    };
    insert_target(config, workspace_name, &provider_name, &source, git_ref);
    Ok(ResolvedTarget {
        provider_name,
        provider,
        source,
        git_ref: git_ref.map(str::to_owned),
        devcontainer: None,
    })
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
    validate_name(workspace, "workspace")?;
    Ok(resolve_configured_target(&store.load()?, workspace, provider)?.provider_name)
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
        .providers
        .get(&provider_name)
        .context("workspace target references a missing provider")?
        .clone();
    let target = workspace
        .targets
        .get(&provider_name)
        .context("selected workspace target disappeared")?;
    Ok(ResolvedTarget {
        provider_name,
        provider,
        source: target.source.clone(),
        git_ref: target.git_ref.clone(),
        devcontainer: target.devcontainer.clone(),
    })
}

fn new_token() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(token, "{byte:02x}")?;
    }
    Ok(token)
}

fn insert_target(
    config: &mut Config,
    workspace: &str,
    provider: &str,
    source: &str,
    git_ref: Option<&str>,
) {
    let inherit_dotfiles = config.dotfiles.is_some();
    config
        .workspaces
        .entry(workspace.to_owned())
        .or_default()
        .targets
        .insert(
            provider.to_owned(),
            WorkspaceTarget {
                source: source.to_owned(),
                git_ref: git_ref.map(str::to_owned),
                dotfiles: None,
                inherit_dotfiles,
                legacy_sync_from: None,
                legacy_sync_pending: None,
                devcontainer: None,
                pending_hook: None,
                rebuild: None,
                compose: None,
            },
        );
}

pub(crate) fn container_name(workspace: &str, provider: &str) -> String {
    format!("sshpod-{}-{}", sanitize(workspace), sanitize(provider))
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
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
mod tests {
    use super::container_name;

    #[test]
    fn deterministic_container_names_include_provider() {
        assert_eq!(
            container_name("My.Workspace", "sand_box"),
            "sshpod-my-workspace-sand_box"
        );
        assert_eq!(
            container_name("My.Workspace", "sand_box"),
            container_name("My.Workspace", "sand_box")
        );
    }
}
