use anyhow::{Context, Result, ensure};

use super::{
    Project, UpResult, container_name, lifecycle, plan::CreationPlan, resolved_remote_environment,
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
    let name = container_name(workspace, provider);
    let current = podman::managed_container(executor, &name, workspace)?;
    lifecycle::run_host(executor, &source, config.lifecycle.initialize.as_ref())?;
    let plan = CreationPlan::resolve(executor, project, workspace)?;
    let fingerprint = plan.fingerprint()?;
    if let Some(previous) = current.as_ref().and_then(|c| c.fingerprint.as_ref()) {
        ensure!(
            previous == &fingerprint,
            "configuration drift for {name}; restore its creation settings or create a separately named workspace. The existing container has been preserved"
        );
    }
    let legacy = current.as_ref().is_some_and(|c| c.fingerprint.is_none());
    let target = checkpoint.target()?;
    let selection_changed = target.devcontainer.as_deref() != Some(project.config_path());
    if selection_changed {
        target.devcontainer = Some(project.config_path().to_owned());
    }
    let mut next = target.pending_hook;
    let (container, operation) = if let Some(existing) = current {
        if existing.is_stopped() {
            next = next.or(Some(Hook::PostStart));
            checkpoint.save(next)?;
            podman::start(executor, &existing.id)?;
            (existing, "started")
        } else {
            ensure!(
                existing.status == "running",
                "container {name} is {}; cannot start",
                existing.status
            );
            if selection_changed {
                checkpoint.save(next)?;
            }
            (existing, "reused")
        }
    } else {
        let image = plan.image(executor)?;
        next = Some(Hook::OnCreate);
        checkpoint.save(next)?;
        let id = podman::create(
            executor,
            &ContainerSpec {
                name: &name,
                workspace,
                provider,
                image: &image,
                mounts: &plan.mounts,
                environment: &plan.environment,
                user: plan.user,
                fingerprint: &fingerprint,
                folder: &plan.folder,
                user_namespace: config.runtime.run_args.first().map(String::as_str),
            },
        )?;
        let created = podman::managed_container(executor, &id, workspace)?
            .context("created workspace container disappeared before startup")?;
        podman::start(executor, &created.id)?;
        (created, "created and started")
    };
    let remote = resolved_remote_environment(
        executor,
        &container.id,
        &config.environment.remote,
        &source,
        &plan.folder,
        workspace,
    )?;
    checkpoint.finish_hooks(executor, &container.id, &plan.folder, &remote, config, next)?;
    let mut diagnostics = config.diagnostics.clone();
    if container.has_devcontainer_metadata {
        diagnostics.push(crate::devcontainer::Diagnostic::warning(
            "devcontainer.metadata",
            "image-metadata",
            "sshpod does not apply settings from this image label. Set required session settings such as remoteUser explicitly in devcontainer.json.",
        ));
    }
    Ok(UpResult {
        workspace: workspace.to_owned(),
        provider: provider.to_owned(),
        container: name,
        operation,
        diagnostics,
        legacy,
    })
}
