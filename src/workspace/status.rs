//! Observe provider runtime state and report the next setup operation.

use super::{container_name, resolve_configured_target, source::checkout_path};
use crate::{
    config::{Config, Hook, Store, WorkspaceTarget},
    podman,
    provider::{Executor, ProviderUnavailable, validate_name},
};
use anyhow::{Context, Result};

#[derive(Debug, Eq, PartialEq)]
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
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) state: String,
    pub(crate) observed: ObservedState,
    pub(crate) source: String,
    pub(crate) devcontainer: Option<String>,
    pub(crate) setup: SetupState,
    pub(crate) pending_hook: Option<Hook>,
    pub(crate) git_ref: Option<String>,
}

/// The next operation needed to finish workspace setup.
#[derive(Clone, Copy)]
pub(crate) enum SetupState {
    Complete,
    PendingHooks,
    InterruptedRebuild,
}

impl SetupState {
    /// Prioritize rebuild recovery, which must finish before hooks can resume.
    pub(super) fn from_target(target: &WorkspaceTarget) -> Self {
        if target.rebuild.is_some() {
            Self::InterruptedRebuild
        } else if target.pending_hook.is_some() {
            Self::PendingHooks
        } else {
            Self::Complete
        }
    }
}

pub(crate) fn status(store: &Store, workspace: &str, provider: Option<&str>) -> Result<Status> {
    validate_name(workspace, "workspace")?;
    let config = store.load()?;
    let target = resolve_configured_target(&config, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container = container_name(workspace, &target.provider_name);
    let binding = config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(&target.provider_name))
        .context("workspace target disappeared")?;
    let (state, observed, source) = match live_status(&executor, workspace, &container, &target) {
        Ok(status) => status,
        Err(error) if error.is::<ProviderUnavailable>() => (
            "unreachable".into(),
            ObservedState::Unreachable,
            target.source.clone(),
        ),
        Err(error) => return Err(error),
    };
    Ok(Status {
        provider: target.provider_name,
        container,
        state,
        observed,
        source,
        devcontainer: target.devcontainer,
        setup: SetupState::from_target(binding),
        pending_hook: binding.pending_hook,
        git_ref: target.git_ref,
    })
}

fn live_status(
    executor: &Executor,
    workspace: &str,
    name: &str,
    target: &super::ResolvedTarget,
) -> Result<(String, ObservedState, String)> {
    let current = podman::managed_container(executor, name, workspace)?;
    let observed = observed_container(current.as_ref());
    let state = current.map_or_else(|| "missing".to_owned(), |c| c.status);
    let source = checkout_path(executor, workspace, target)?;
    Ok((state, observed, source))
}

pub(crate) fn list(store: &Store) -> Result<Vec<WorkspaceStatus>> {
    let config = store.load()?;
    let mut workspaces = Vec::new();
    for (workspace_name, workspace) in &config.workspaces {
        let mut targets = Vec::new();
        for (provider_name, target) in &workspace.targets {
            let state = observe_target(&config, workspace_name, provider_name);
            targets.push(TargetStatus {
                provider: provider_name.clone(),
                state,
                source: target.source.clone(),
                setup_pending: !matches!(SetupState::from_target(target), SetupState::Complete),
            });
        }
        workspaces.push(WorkspaceStatus {
            workspace: workspace_name.clone(),
            targets,
        });
    }
    Ok(workspaces)
}

fn observe_target(config: &Config, workspace: &str, provider_name: &str) -> ObservedState {
    let Some(provider) = config.providers.get(provider_name) else {
        return ObservedState::Error;
    };
    let executor = Executor::new(provider_name, provider);
    if let Err(error) = podman::check_available(&executor) {
        return if error.is::<ProviderUnavailable>() {
            ObservedState::Unreachable
        } else {
            ObservedState::Error
        };
    }
    match podman::managed_container(
        &executor,
        &container_name(workspace, provider_name),
        workspace,
    ) {
        Ok(container) => observed_container(container.as_ref()),
        Err(error) if error.is::<ProviderUnavailable>() => ObservedState::Unreachable,
        Err(_) => ObservedState::Error,
    }
}

fn observed_container(container: Option<&podman::ManagedContainer>) -> ObservedState {
    match container {
        Some(container) if container.status == "running" => ObservedState::Running,
        Some(container) if container.is_stopped() => ObservedState::Stopped,
        Some(_) => ObservedState::Error,
        None => ObservedState::Missing,
    }
}
