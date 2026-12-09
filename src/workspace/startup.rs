use anyhow::{Context, Result, ensure};

use super::{
    Project, UpResult, container_name, lifecycle, plan::CreationPlan, resolved_remote_environment,
};
use crate::{
    config::{Config, Dotfiles, Hook, Store, WorkspaceTarget},
    podman,
    provider::Executor,
};

pub(super) struct Checkpoint<'a> {
    pub(super) store: &'a Store,
    pub(super) config: &'a mut Config,
    pub(super) workspace: &'a str,
    pub(super) provider: &'a str,
}

impl Checkpoint<'_> {
    pub(super) fn target(&mut self) -> Result<&mut WorkspaceTarget> {
        self.config
            .workspaces
            .get_mut(self.workspace)
            .and_then(|w| w.targets.get_mut(self.provider))
            .context("workspace target disappeared")
    }

    pub(super) fn save(&mut self, next: Option<Hook>) -> Result<()> {
        self.target()?.pending_hook = next;
        self.store.save(self.config)
    }
}
/// Identity and personal setup for a container lifecycle run.
#[derive(Clone, Copy)]
pub(super) struct HookTarget<'a> {
    pub(super) id: &'a str,
    pub(super) workspace: &'a str,
    pub(super) folder: &'a str,
    pub(super) dotfiles: Option<&'a Dotfiles>,
}

pub(super) fn finish_hooks(
    executor: &Executor,
    project: &Project,
    target: HookTarget<'_>,
    mut next: Option<Hook>,
    mut save: impl FnMut(Option<Hook>) -> Result<()>,
) -> Result<()> {
    let HookTarget {
        id,
        workspace,
        folder,
        dotfiles,
    } = target;
    let config = project.config();
    let remote = resolved_remote_environment(
        executor,
        id,
        &config.environment.remote,
        &project.root(),
        folder,
        workspace,
    )?;
    // Record the next hook only after success. A killed hook may have partially
    // run, so retries have at-least-once semantics for that hook.
    while let Some(hook) = next {
        let personal;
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
                Some(if dotfiles.is_some() {
                    Hook::Dotfiles
                } else {
                    Hook::PostStart
                }),
            ),
            Hook::Dotfiles => {
                personal = dotfiles.map(super::dotfiles::installer);
                (
                    "dotfiles installer",
                    personal.as_ref(),
                    Some(Hook::PostStart),
                )
            }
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
            &remote,
            stage,
            command,
        )?;
        save(following)?;
        next = following;
    }
    Ok(())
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
    executor.progress(format_args!("Checking the workspace container"));
    let current = podman::managed_container(executor, &name, workspace)?;
    lifecycle::run_host(executor, &source, config.lifecycle.initialize.as_ref())?;
    let plan = CreationPlan::resolve(executor, project, workspace)?;
    let fingerprint = plan.fingerprint()?;
    if let Some(previous) = current.as_ref().and_then(|c| c.fingerprint.as_ref()) {
        ensure!(
            previous == &fingerprint,
            "configuration drift for {name}; run sshpod rebuild {workspace} --provider {provider} to replace it or restore its creation settings. The existing container has been preserved"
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
            executor.progress(format_args!("Reusing the running container"));
            (existing, "reused")
        }
    } else {
        let image = plan.image(executor)?;
        next = Some(Hook::OnCreate);
        checkpoint.save(next)?;
        let id = plan.create(executor, &name, workspace, &image, &fingerprint, None)?;
        let created = podman::managed_container(executor, &id, workspace)?
            .context("created workspace container disappeared before startup")?;
        podman::start(executor, &created.id)?;
        (created, "created and started")
    };
    let dotfiles = checkpoint
        .config
        .target_dotfiles(workspace, provider)
        .cloned();
    finish_hooks(
        executor,
        project,
        HookTarget {
            id: &container.id,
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
        diagnostics: diagnostics(config, container.has_devcontainer_metadata),
        legacy,
    })
}

pub(super) fn diagnostics(
    config: &crate::devcontainer::NormalizedDevContainer,
    has_image_metadata: bool,
) -> Vec<crate::devcontainer::Diagnostic> {
    let mut diagnostics = config.diagnostics.clone();
    if has_image_metadata {
        diagnostics.push(crate::devcontainer::Diagnostic::warning(
            "devcontainer.metadata",
            "image-metadata",
            "sshpod does not apply settings from this image label. Set required session settings such as remoteUser explicitly in devcontainer.json.",
        ));
    }
    diagnostics
}
