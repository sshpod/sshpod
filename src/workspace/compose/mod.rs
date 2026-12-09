//! Orchestrate a named Podman Compose project as a workspace target.

mod plan;

use std::path::Path;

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

    start_services(executor, &state, &plan.services, &plan.override_file)?;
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

fn start_services(
    executor: &Executor,
    state: &ComposeState,
    services: &[String],
    override_file: &[u8],
) -> Result<()> {
    let mut args = compose_args(state);
    args.extend([
        "--file".into(),
        "-".into(),
        "up".into(),
        "--detach".into(),
        "--no-recreate".into(),
    ]);
    if !services.is_empty() {
        args.push("--".into());
        args.extend(services.iter().cloned());
    }
    executor.progress(format_args!("Starting the Compose services"));
    executor
        .run_logged_with_input(
            directory(state)?,
            &executor.provider().podman(),
            &args,
            override_file,
        )
        .context(
            "start Compose services with a podman compose backend that supports stdin overrides",
        )
}

pub(super) fn stop(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<bool> {
    update_project(executor, workspace, state, "stop", &[])?;
    // Other services may have been running even when the selected one was stopped.
    Ok(false)
}

pub(super) fn delete(executor: &Executor, workspace: &str, state: &ComposeState) -> Result<()> {
    update_project(executor, workspace, state, "down", &["--remove-orphans"])
}

fn update_project(
    executor: &Executor,
    workspace: &str,
    state: &ComposeState,
    operation: &str,
    options: &[&str],
) -> Result<()> {
    let current = podman::managed_container(
        executor,
        &container_name(workspace, executor.provider_name()),
        workspace,
    )?;
    verify_project(current.as_ref(), state)?;
    let mut args = compose_args(state);
    // Explicitly started profiled services must also stop with the workspace.
    args.extend(["--profile".into(), "*".into(), operation.into()]);
    args.extend(options.iter().map(|option| (*option).to_owned()));
    executor.progress(format_args!(
        "Running Compose {operation} for the workspace services"
    ));
    executor.run_logged(
        Some(directory(state)?),
        &executor.provider().podman(),
        &args,
    )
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

fn compose_args(state: &ComposeState) -> Vec<String> {
    vec![
        "compose".into(),
        "--project-name".into(),
        state.project.clone(),
        "--file".into(),
        state.file.clone(),
    ]
}

fn directory(state: &ComposeState) -> Result<&str> {
    Path::new(&state.file)
        .parent()
        .and_then(Path::to_str)
        .context("Compose file has no parent directory")
}
