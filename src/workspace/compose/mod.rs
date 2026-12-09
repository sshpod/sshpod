//! Orchestrate a named Podman Compose project as a workspace target.

mod plan;

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use crate::{
    config::{ComposeState, Config, Hook, Store},
    devcontainer::ComposeConfig,
    podman,
    provider::{Executor, Provider},
};

use super::{
    Project, ResolvedTarget, UpResult, container_name, lifecycle, logs, new_token,
    startup::{self, Checkpoint, HookTarget},
};
use plan::ComposePlan;

pub(super) fn start(
    store: &Store,
    settings: &mut Config,
    executor: &Executor,
    workspace: &str,
    project: &Project,
    compose: &ComposeConfig,
) -> Result<UpResult> {
    let provider = executor.provider_name();
    let name = container_name(workspace, provider);
    let config = project.config();
    let mut checkpoint = Checkpoint {
        store,
        config: settings,
        workspace,
        provider,
    };
    let current = podman::managed_container(executor, &name, workspace)?;
    let binding = checkpoint.target()?;
    let saved = binding.compose.clone();
    let source_key = match project {
        Project::Local { root, .. } => project_key(workspace, provider, &root.to_string_lossy())?,
        Project::Remote { .. } => project_key(workspace, provider, &binding.source)?,
    };
    let namespace = project_namespace(
        checkpoint.config,
        &source_key,
        saved.as_ref(),
        current.as_ref(),
    )?;
    lifecycle::run_host(
        executor,
        &project.root(),
        config.lifecycle.initialize.as_ref(),
    )?;
    let plan = ComposePlan::resolve(executor, project, workspace, compose, &namespace)?;
    let state = ComposeState {
        project: namespace,
        file: plan.file,
        fingerprint: plan.fingerprint,
        source_key: Some(source_key),
    };
    validate_replacement(
        executor,
        workspace,
        &state,
        saved.as_ref(),
        current.as_ref(),
    )?;
    let target = checkpoint.target()?;
    let (next, operation) = match current.as_ref() {
        None => (Some(Hook::OnCreate), "created and started"),
        Some(c) if c.is_stopped() => (target.pending_hook.or(Some(Hook::PostStart)), "started"),
        Some(c) => {
            ensure!(
                c.status == "running",
                "container {name} is {}; cannot start",
                c.status
            );
            (target.pending_hook, "reused")
        }
    };
    target.devcontainer = Some(project.config_path().to_owned());
    target.compose = Some(state.clone());
    checkpoint.save(next)?;
    let dotfiles = checkpoint
        .config
        .target_dotfiles(workspace, provider)
        .cloned();

    executor.progress(format_args!("Starting the Compose services"));
    runtime_project(&state)
        .start(executor, &plan.services, &plan.override_file)
        .inspect_err(|_| logs::record_failure("Podman could not start the Compose services"))?;
    let current = podman::managed_container(executor, &name, workspace)?
        .context("Compose did not create the selected workspace service")?;
    verify_project(Some(&current), &state)?;
    ensure!(
        current.status == "running",
        "the selected Compose service must keep running to start a workspace session"
    );
    startup::finish_hooks(
        executor,
        project,
        HookTarget {
            id: &current.id,
            workspace,
            folder: &plan.folder,
            dotfiles: dotfiles.as_ref(),
        },
        next,
        |following| checkpoint.save(following),
    )?;
    Ok(UpResult {
        workspace: workspace.to_owned(),
        provider: provider.to_owned(),
        container: name,
        operation,
        diagnostics: startup::diagnostics(config, current.has_devcontainer_metadata),
        legacy: false,
    })
}

fn project_namespace(
    config: &Config,
    source_key: &str,
    saved: Option<&ComposeState>,
    current: Option<&podman::ManagedContainer>,
) -> Result<String> {
    if let Some(saved) = saved {
        verify_project(current, saved)?;
        return Ok(saved.project.clone());
    }
    ensure!(
        current.is_none(),
        "workspace already has a standalone container; delete it before switching to Compose"
    );
    match config.retained_compose_projects.get(source_key) {
        Some(project) => Ok(project.clone()),
        None => Ok(format!("sshpod-{}", new_token()?)),
    }
}

fn validate_replacement(
    executor: &Executor,
    workspace: &str,
    state: &ComposeState,
    saved: Option<&ComposeState>,
    current: Option<&podman::ManagedContainer>,
) -> Result<()> {
    if let Some(saved) = saved
        && (saved.file != state.file || saved.fingerprint != state.fingerprint)
    {
        let has_resources = current.is_some()
            || !podman::project_containers(executor, &state.project, false)?.is_empty();
        if has_resources {
            logs::record_failure("Compose configuration drift blocked workspace startup");
            bail!(
                "Compose configuration drift for {workspace}; restore the creation settings or run sshpod delete {workspace} --provider {} before creating a replacement",
                executor.provider_name()
            );
        }
    }
    Ok(())
}

pub(super) fn retention_key(
    workspace: &str,
    target: &ResolvedTarget,
    state: &ComposeState,
) -> Result<String> {
    if let Some(key) = &state.source_key {
        return Ok(key.clone());
    }
    // Older bindings did not store the physical source identity. Recover it
    // if the checkout is still present and keep the historical fallback otherwise.
    if matches!(target.provider, Provider::Local { .. })
        && let Ok(root) = Path::new(&target.source).canonicalize()
    {
        return project_key(workspace, &target.provider_name, &root.to_string_lossy());
    }
    project_key(workspace, &target.provider_name, &target.source)
}

fn project_key(workspace: &str, provider: &str, source: &str) -> Result<String> {
    let input = serde_json::to_vec(&(workspace, provider, source))?;
    super::plan::hex_digest("", &Sha256::digest(input))
}

pub(super) fn stop(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    verify_target(executor, workspace, state)?;
    executor.progress(format_args!("Stopping the Compose services"));
    podman::stop_project(executor, &state.project)
}

pub(super) fn delete(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    verify_target(executor, workspace, state)?;
    executor.progress(format_args!("Removing the Compose services"));
    podman::remove_project(executor, &state.project)
}

fn verify_target(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    let current = podman::managed_container(
        executor,
        &container_name(workspace, executor.provider_name()),
        workspace,
    )?;
    verify_project(current.as_ref(), state)
}

fn verify_project(current: Option<&podman::ManagedContainer>, state: &ComposeState) -> Result<()> {
    ensure!(
        current.is_none_or(|container| container.compose_project.as_deref()
            == Some(&state.project)
            && container.fingerprint.as_deref() == Some(&state.fingerprint)),
        "workspace service does not match the saved Compose project; existing containers preserved"
    );
    Ok(())
}

fn runtime_project(state: &ComposeState) -> podman::ComposeProject<'_> {
    podman::ComposeProject {
        name: &state.project,
        file: &state.file,
    }
}
