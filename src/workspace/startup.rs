use anyhow::{Context, Result, ensure};

use super::{
    Project, UpResult, container_name, lifecycle, resolve_image, resolved_container_environment,
    resolved_mounts, resolved_remote_environment, substituted_workspace_folder,
};
use crate::{
    config::{Config, Hook, Store, WorkspaceTarget},
    podman::{self, ContainerSpec},
    provider::Executor,
};

struct Checkpoint<'a> {
    store: &'a Store,
    config: &'a mut Config,
    workspace: &'a str,
    provider: &'a str,
}

impl Checkpoint<'_> {
    fn target(&mut self) -> Result<&mut WorkspaceTarget> {
        self.config
            .workspaces
            .get_mut(self.workspace)
            .and_then(|w| w.targets.get_mut(self.provider))
            .context("workspace target disappeared")
    }

    fn save(&mut self, next: Option<Hook>) -> Result<()> {
        self.target()?.pending_hook = next;
        self.store.save(self.config)
    }
    fn finish_hooks(
        &mut self,
        executor: &Executor,
        id: &str,
        folder: &str,
        remote: &std::collections::BTreeMap<String, Option<String>>,
        config: &crate::devcontainer::NormalizedDevContainer,
        mut next: Option<Hook>,
    ) -> Result<()> {
        // Record the next hook only after success. A killed hook may have partially
        // run, so retries have at-least-once semantics for that hook.
        while let Some(hook) = next {
            let (stage, command, following) = match hook {
                Hook::OnCreate => (
                    "onCreateCommand",
                    config.lifecycle.on_create.as_ref(),
                    Some(Hook::UpdateContent),
                ),
                Hook::UpdateContent => (
                    "updateContentCommand",
                    config.lifecycle.update_content.as_ref(),
                    Some(Hook::PostCreate),
                ),
                Hook::PostCreate => (
                    "postCreateCommand",
                    config.lifecycle.post_create.as_ref(),
                    Some(Hook::PostStart),
                ),
                Hook::PostStart => (
                    "postStartCommand",
                    config.lifecycle.post_start.as_ref(),
                    None,
                ),
            };
            lifecycle::run_container(
                executor,
                id,
                folder,
                config.environment.remote_user.as_deref(),
                remote,
                stage,
                command,
            )?;
            self.save(following)?;
            next = following;
        }
        Ok(())
    }
}

pub(super) fn start_project(
    store: &Store,
    settings: &mut Config,
    executor: &Executor,
    workspace: &str,
    project: &Project,
) -> Result<UpResult> {
    let provider = executor.provider_name();
    let mut checkpoint = Checkpoint {
        store,
        config: settings,
        workspace,
        provider,
    };
    let config = project.config();
    let source = project.root();
    let folder = substituted_workspace_folder(config, &source, workspace)?;
    let name = container_name(workspace, provider);
    let mounts = resolved_mounts(config, &source, &folder, workspace)?;
    let environment =
        resolved_container_environment(&config.environment.container, &source, &folder, workspace)?;
    let remote =
        resolved_remote_environment(&config.environment.remote, &source, &folder, workspace)?;
    let current = podman::managed_container(executor, &name, workspace)?;
    lifecycle::run_host(executor, &source, config.lifecycle.initialize.as_ref())?;
    let target = checkpoint.target()?;
    let selection_changed = target.devcontainer.as_deref() != Some(project.config_path());
    if selection_changed {
        target.devcontainer = Some(project.config_path().to_owned());
    }
    let mut next = target.pending_hook;
    let (id, operation) = if let Some(existing) = current {
        if existing.is_stopped() {
            next = next.or(Some(Hook::PostStart));
            checkpoint.save(next)?;
            podman::start(executor, &existing.id)?;
            (existing.id, "started")
        } else {
            ensure!(
                existing.status == "running",
                "container {name} is {}; cannot start",
                existing.status
            );
            if selection_changed {
                checkpoint.save(next)?;
            }
            (existing.id, "reused")
        }
    } else {
        let image = resolve_image(executor, workspace, provider, project)?;
        next = Some(Hook::OnCreate);
        checkpoint.save(next)?;
        let id = podman::create(
            executor,
            &ContainerSpec {
                name: &name,
                workspace,
                provider,
                image: &image,
                mounts: &mounts,
                environment: &environment,
                user: config.environment.container_user.as_deref(),
            },
        )?;
        podman::start(executor, &id)?;
        (id, "created and started")
    };
    checkpoint.finish_hooks(executor, &id, &folder, &remote, config, next)?;
    Ok(UpResult {
        workspace: workspace.to_owned(),
        provider: provider.to_owned(),
        container: name,
        operation,
        diagnostics: config.diagnostics.clone(),
    })
}
