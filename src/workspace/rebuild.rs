//! A staged replacement has one commit point: the config save after the
//! candidate has completed setup and acquired the canonical container name.
//! Before that point recovery restores the original; after it recovery only
//! finishes retirement of the original.
use anyhow::{Context, Result, bail, ensure};

use super::{
    Project, UpResult, checkout_path, container_name, ensure_runtime_supported, lifecycle,
    load_project, plan::CreationPlan, resolve_configured_target, startup,
};
use crate::{
    config::{Config, Hook, RebuildJournal, Store, WorkspaceTarget},
    devcontainer::Diagnostic,
    podman::{self, ManagedContainer},
    provider::{Executor, validate_name},
};

pub(super) fn require_idle(config: &Config, workspace: &str, provider: &str) -> Result<()> {
    ensure!(
        config
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(provider))
            .is_none_or(|t| t.rebuild.is_none()),
        "interrupted rebuild; run sshpod rebuild {workspace} --provider {provider} to recover it"
    );
    Ok(())
}

struct Replacement<'a> {
    store: &'a Store,
    config: &'a mut Config,
    executor: &'a Executor,
    workspace: &'a str,
    name: String,
    staging: String,
    backup: String,
    journal: RebuildJournal,
}

impl<'a> Replacement<'a> {
    fn new(
        store: &'a Store,
        config: &'a mut Config,
        executor: &'a Executor,
        workspace: &'a str,
        journal: RebuildJournal,
    ) -> Self {
        Self {
            name: container_name(workspace, executor.provider_name()),
            staging: format!("sshpod-staging-{}", journal.original),
            backup: format!("sshpod-previous-{}", journal.original),
            store,
            config,
            executor,
            workspace,
            journal,
        }
    }

    fn inspect(&self, name: &str) -> Result<Option<ManagedContainer>> {
        podman::managed_container(self.executor, name, self.workspace)
    }

    fn target(&mut self) -> Result<&mut WorkspaceTarget> {
        self.config
            .workspaces
            .get_mut(self.workspace)
            .and_then(|w| w.targets.get_mut(self.executor.provider_name()))
            .context("workspace target disappeared")
    }

    fn persist(&mut self, done: bool) -> Result<()> {
        let journal = (!done).then(|| self.journal.clone());
        let committed = self.journal.committed;
        let target = self.target()?;
        target.rebuild = journal;
        if committed {
            target.pending_hook = None;
        }
        self.store.save(self.config)
    }

    fn verify_replacement(&self, candidate: &ManagedContainer) -> Result<()> {
        ensure!(
            candidate.rebuild_token.as_deref() == Some(&self.journal.token)
                && self
                    .journal
                    .replacement
                    .as_ref()
                    .is_none_or(|id| *id == candidate.id),
            "container identity changed during rebuild; refusing to alter it"
        );
        Ok(())
    }

    fn replace(
        &mut self,
        plan: &CreationPlan<'_>,
        project: &Project,
        image: &str,
        fingerprint: &str,
    ) -> Result<()> {
        let id = plan.create(
            self.executor,
            &self.staging,
            self.workspace,
            image,
            fingerprint,
            Some(&self.journal.token),
        )?;
        let candidate = self
            .inspect(&self.staging)?
            .context("staged container disappeared")?;
        ensure!(
            candidate.id == id,
            "staged container changed during creation"
        );
        self.verify_replacement(&candidate)?;
        self.journal.replacement = Some(id.clone());
        self.persist(false)?;
        ensure!(
            self.inspect(&self.name)?
                .is_some_and(|c| c.id == self.journal.original),
            "active container changed during rebuild"
        );
        if self.journal.was_running {
            podman::stop(self.executor, &self.journal.original)?;
        }
        podman::start(self.executor, &id)?;
        // Never advance the old container's hook checkpoint. An interrupted
        // candidate is discarded, including its partial writable layer.
        let dotfiles = self
            .config
            .target_dotfiles(self.workspace, self.executor.provider_name())
            .cloned();
        startup::finish_hooks(
            self.executor,
            project,
            startup::HookTarget {
                id: &id,
                workspace: self.workspace,
                folder: &plan.folder,
                dotfiles: dotfiles.as_ref(),
            },
            Some(Hook::OnCreate),
            |_| Ok(()),
        )?;
        podman::rename(self.executor, &self.journal.original, &self.backup)?;
        podman::rename(self.executor, &id, &self.name)?;
        self.target()?.devcontainer = Some(project.config_path().to_owned());
        self.journal.committed = true;
        self.persist(false)
    }

    fn rollback(&mut self) -> Result<()> {
        // The old container cannot have been stopped until the candidate ID
        // was checkpointed. Another client might have won the staging name
        // between our preflight and Podman's create.
        if self.journal.replacement.is_none() {
            if let Some(stage) = podman::staged_container(
                self.executor,
                &self.staging,
                self.workspace,
                &self.journal.token,
            )? {
                podman::remove(self.executor, &stage.id)?;
            }
            return self.persist(true);
        }
        let canonical = self.inspect(&self.name)?;
        let backup = self.inspect(&self.backup)?;
        let staged = self.inspect(&self.staging)?;
        let original = match (&canonical, &backup) {
            (Some(old), None) | (_, Some(old)) if old.id == self.journal.original => old,
            _ => bail!(
                "original container is missing or has changed identity; preserving remaining containers"
            ),
        };
        let promoted = canonical.as_ref().filter(|c| c.id != original.id);
        ensure!(
            promoted.is_none() || staged.is_none(),
            "multiple candidate containers; refusing to guess which to remove"
        );
        if let Some(candidate) = promoted.or(staged.as_ref()) {
            self.verify_replacement(candidate)?;
            podman::remove(self.executor, &candidate.id)?;
        }
        if backup.is_some() {
            podman::rename(self.executor, &original.id, &self.name)?;
        }
        if self.journal.was_running && original.status != "running" {
            ensure!(
                original.is_stopped(),
                "original container is {}; retry after it settles",
                original.status
            );
            // Leave the original's hooks for up with its own configuration.
            // Save before start so a disconnect after Podman restarts it still
            // leaves a checkpoint, including any unfinished creation hook.
            self.target()?.pending_hook.get_or_insert(Hook::PostStart);
            self.store.save(self.config)?;
            podman::start(self.executor, &original.id)?;
        }
        self.persist(true)
    }

    fn resume_hint(&self) -> Option<String> {
        let target = self
            .config
            .workspaces
            .get(self.workspace)?
            .targets
            .get(self.executor.provider_name())?;
        target.pending_hook.map(|_| format!(
            "restore the original Dev Container configuration and run sshpod up {} --provider {} to resume pending hooks",
            self.workspace,
            self.executor.provider_name()
        ))
    }

    fn recover_failure(&mut self, error: anyhow::Error) -> anyhow::Error {
        let workspace = self.workspace;
        let provider = self.executor.provider_name();
        // A failed atomic save leaves the previous journal on disk.
        *self.config = match self.store.load() {
            Ok(config) => config,
            Err(reload) => return error.context(format!(
                "could not reload the rebuild journal ({reload:#}); retry sshpod rebuild {workspace} --provider {provider} to recover"
            )),
        };
        self.journal.committed = false;
        if let Err(recovery) = self.rollback() {
            return error.context(format!(
                "rollback also failed ({recovery:#}); run sshpod rebuild {workspace} --provider {provider} to recover"
            ));
        }
        let mut message = String::from("rebuild failed; restored original workspace container");
        if let Some(hint) = self.resume_hint() {
            message.push_str("; ");
            message.push_str(&hint);
        }
        error.context(message)
    }

    fn retire_original(&mut self) -> Result<bool> {
        let active = self
            .inspect(&self.name)?
            .context("replacement container disappeared; preserving original")?;
        self.verify_replacement(&active)?;
        if let Some(old) = self.inspect(&self.backup)? {
            ensure!(
                old.id == self.journal.original && old.is_stopped(),
                "backup has changed identity or is running; refusing to remove it"
            );
            podman::remove(self.executor, &old.id)?;
        }
        self.persist(true)?;
        Ok(active.has_devcontainer_metadata)
    }
}

fn rebuild_target<'a>(
    config: &'a Config,
    workspace: &str,
    provider: &str,
) -> Result<&'a crate::config::WorkspaceTarget> {
    let target = config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(provider))
        .context("workspace target disappeared")?;
    ensure!(
        target.compose.is_none(),
        "rebuild does not support Compose projects; use sshpod delete {workspace} and then sshpod up {workspace}"
    );
    Ok(target)
}

pub(crate) fn rebuild(store: &Store, workspace: &str, provider: Option<&str>) -> Result<UpResult> {
    validate_name(workspace, "workspace")?;
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let target = resolve_configured_target(&config, workspace, provider)?;
    super::logs::record_attempt(store, workspace, &target.provider_name, "Rebuild", || {
        rebuild_target_runtime(store, &mut config, workspace, &target)
    })
}

fn rebuild_target_runtime(
    store: &Store,
    config: &mut Config,
    workspace: &str,
    target: &super::ResolvedTarget,
) -> Result<UpResult> {
    let executor = Executor::new(&target.provider_name, &target.provider);
    let saved = rebuild_target(config, workspace, &target.provider_name)?;
    let result = |operation, diagnostics| UpResult {
        workspace: workspace.to_owned(),
        provider: target.provider_name.clone(),
        container: container_name(workspace, &target.provider_name),
        operation,
        diagnostics,
        legacy: false,
    };
    if let Some(journal) = saved.rebuild.clone() {
        executor.progress(format_args!("Recovering the interrupted rebuild"));
        let mut txn = Replacement::new(store, config, &executor, workspace, journal);
        return if txn.journal.committed {
            txn.retire_original()?;
            Ok(result(
                "finished cleanup of the committed replacement",
                vec![],
            ))
        } else {
            txn.rollback()?;
            let diagnostics = txn
                .resume_hint()
                .map(|hint| Diagnostic::warning(workspace, "pending-hooks", hint))
                .into_iter()
                .collect();
            Ok(result(
                "restored original container after an interrupted rebuild",
                diagnostics,
            ))
        };
    }
    saved.require_completed_legacy_sync(workspace, &target.provider_name)?;
    executor.progress(format_args!("Checking the workspace container"));
    let name = container_name(workspace, &target.provider_name);
    let old = podman::managed_container(&executor, &name, workspace)?.with_context(|| {
        format!("workspace has no managed container {name}; use sshpod up {workspace}")
    })?;
    ensure!(
        old.status == "running" || old.is_stopped(),
        "cannot rebuild container in state {}",
        old.status
    );
    let source = checkout_path(&executor, workspace, target)?;
    executor.progress(format_args!("Loading the Dev Container configuration"));
    let project = load_project(
        &executor,
        &source,
        None,
        target.devcontainer.as_deref(),
        workspace,
    )?;
    ensure!(
        !matches!(
            project.config().source,
            crate::devcontainer::ContainerSource::Compose(_)
        ),
        "delete the standalone workspace before switching to Compose"
    );
    ensure_runtime_supported(project.config())?;
    lifecycle::run_host(
        &executor,
        &source,
        project.config().lifecycle.initialize.as_ref(),
    )?;
    let plan = CreationPlan::resolve(&executor, &project, workspace)?;
    let fingerprint = plan.fingerprint()?;
    let image = plan.image(&executor)?;
    let journal = RebuildJournal {
        token: super::new_token()?,
        original: old.id,
        was_running: old.status == "running",
        replacement: None,
        committed: false,
    };
    let mut txn = Replacement::new(store, config, &executor, workspace, journal);
    ensure!(
        txn.inspect(&txn.staging)?.is_none() && txn.inspect(&txn.backup)?.is_none(),
        "temporary rebuild name is occupied; existing containers preserved"
    );
    txn.persist(false)?;
    if let Err(error) = txn.replace(&plan, &project, &image, &fingerprint) {
        return Err(txn.recover_failure(error));
    }
    let has_image_metadata = txn.retire_original().with_context(|| format!("replacement committed; retry sshpod rebuild {workspace} --provider {} to finish cleanup", target.provider_name))?;
    Ok(result(
        "rebuilt and started",
        startup::diagnostics(project.config(), has_image_metadata),
    ))
}
