//! Orchestrate a named Podman Compose project as a workspace target.

mod plan;

use anyhow::{Context, Result, ensure};

use crate::{
    config::{ComposeState, Config, Hook, Store},
    devcontainer::ComposeConfig,
    podman,
    provider::Executor,
};

use super::{
    Project, UpResult, container_name, lifecycle, new_token,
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
    lifecycle::run_host(
        executor,
        &project.root(),
        config.lifecycle.initialize.as_ref(),
    )?;
    let plan = ComposePlan::resolve(executor, project, workspace, compose)?;
    let current = podman::managed_container(executor, &name, workspace)?;
    let target = checkpoint.target()?;
    let state = if let Some(saved) = &target.compose {
        ensure!(
            saved.file == plan.file && saved.fingerprint == plan.fingerprint,
            "Compose configuration drift for {name}; restore the creation settings or run sshpod delete {workspace} --provider {provider} before creating a replacement"
        );
        saved.clone()
    } else {
        ensure!(
            current.is_none(),
            "workspace already has a standalone container; delete it before switching to Compose"
        );
        ComposeState {
            project: format!("sshpod-{}", new_token()?),
            file: plan.file,
            fingerprint: plan.fingerprint,
        }
    };
    verify_project(current.as_ref(), &state)?;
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
    let dotfiles = target.dotfiles.clone();
    target.devcontainer = Some(project.config_path().to_owned());
    target.compose = Some(state.clone());
    checkpoint.save(next)?;

    executor.progress(format_args!("Starting the Compose services"));
    runtime_project(&state).start(executor, &plan.services, &plan.override_file)?;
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

pub(super) fn stop(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    verify_target(executor, workspace, state)?;
    executor.progress(format_args!("Stopping the Compose services"));
    runtime_project(state).stop(executor)
}

pub(super) fn delete(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    verify_target(executor, workspace, state)?;
    executor.progress(format_args!("Removing the Compose services"));
    runtime_project(state).remove(executor)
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
