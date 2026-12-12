//! A staged replacement has one commit point: the config save after the
//! candidate has completed setup and acquired the canonical container name.
//! Before that point recovery restores the original; after it recovery only
//! finishes retirement of the original.
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};

use super::{
    Project, UpResult, binding_mut, container, lifecycle, load_project,
    plan::{CreationPlan, PlanPurpose},
    source::resolve_checkout,
    startup,
};
use crate::{
    config::{
        AllowList, Config, Dotfiles, Hook, LockError, RebuildJournal, Store, TargetWrite,
        WorkspaceTarget,
    },
    devcontainer::Diagnostic,
    naming,
    podman::{
        self, ContainerCommand, ContainerLookup, Liveness, Logs, ManagedContainer, Outcome, Sample,
        StartupError, StoppedRemoval,
    },
    provider::{Executor, ProviderUnavailable, shell_quote, validate_name},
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

/// What rollback confirmed about the restored original, checked through the
/// canonical name against the original's ID once the names are restored.
enum Restored {
    /// Running when the rebuild started with it running, otherwise untouched.
    Confirmed,
    /// Confirmed not to be running.
    Stopped(StartupError),
    /// Running, but as a different instance than the one first observed.
    Restarted(StartupError),
    /// Its state could not be read, so it may or may not be running.
    Unknown(StartupError),
    /// Left stopped, because the ports it was created to publish could not
    /// be confirmed to land on the provider's loopback.
    Held(anyhow::Error),
    /// The canonical name no longer refers to the original, so it was not
    /// restored.
    Displaced,
}

struct Replacement<'a> {
    agent: super::agent::Policy,
    store: &'a Store,
    config: &'a mut Config,
    executor: &'a Executor,
    workspace: &'a str,
    name: String,
    staging: String,
    backup: String,
    journal: RebuildJournal,
    /// The dotfiles the latest commit saved for this target. The replacement's
    /// hooks install these, so the decision that reached disk is the one that
    /// runs, not the snapshot the rebuild started from.
    dotfiles: Option<Dotfiles>,
    /// Rollback removed the replacement, and with it the replacement's logs.
    discarded: bool,
}

impl<'a> Replacement<'a> {
    fn new(
        store: &'a Store,
        config: &'a mut Config,
        executor: &'a Executor,
        workspace: &'a str,
        journal: RebuildJournal,
        name: String,
    ) -> Self {
        let dotfiles = config
            .target_dotfiles(workspace, executor.provider_name())
            .cloned();
        Self {
            agent: super::agent::Policy::Off,
            name,
            staging: format!("sshpod-staging-{}", journal.original),
            backup: format!("sshpod-previous-{}", journal.original),
            store,
            config,
            executor,
            workspace,
            journal,
            dotfiles,
            discarded: false,
        }
    }

    fn inspect(&self, name: &str) -> Result<Option<ManagedContainer>> {
        podman::managed_container(self.executor, name, self.workspace)
    }

    fn target(&mut self) -> Result<&mut WorkspaceTarget> {
        binding_mut(self.config, self.workspace, self.executor.provider_name())
    }

    fn persist(&mut self, done: bool) -> Result<()> {
        let journal = (!done).then(|| self.journal.clone());
        let committed = self.journal.committed;
        let target = self.target()?;
        target.rebuild = journal;
        if committed {
            target.pending_hook = None;
        }
        self.commit()
    }

    fn commit(&mut self) -> Result<()> {
        let saved = self.store.commit_target(
            self.config,
            self.workspace,
            self.executor.provider_name(),
            TargetWrite::Update,
        )?;
        *self.target()? = saved.target;
        self.dotfiles = saved.dotfiles;
        Ok(())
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

    /// Remove the agent directory of a container that is already gone. A
    /// failure keeps the generation recorded, so `delete` removes it later.
    fn forget_generation(&mut self, container: &ManagedContainer) -> Result<()> {
        let Some(name) = &container.agent_generation else {
            return Ok(());
        };
        let executor = self.executor;
        let records = &mut self.target()?.agent_generations;
        let Some(record) = records.iter().find(|record| record.name == *name) else {
            return Ok(());
        };
        crate::provider::agent::Generation::recorded(&record.name, &record.directory)?
            .remove(executor)?;
        super::agent::Inventory::Forget(name).apply(records);
        Ok(())
    }

    fn replace(
        &mut self,
        plan: &CreationPlan<'_>,
        project: &Project,
        image: &podman::PreparedImage,
        fingerprint: &str,
    ) -> Result<()> {
        let token = self.journal.token.clone();
        let staging = self.staging.clone();
        let (executor, workspace) = (self.executor, self.workspace);
        let options = super::plan::CreationOptions {
            rebuild_token: Some(&token),
            inventory: &mut |change| {
                change.apply(&mut self.target()?.agent_generations);
                self.commit()
            },
        };
        let candidate = plan.create(executor, &staging, workspace, image, fingerprint, options)?;
        let advise = |error| {
            super::publish::advise(
                error,
                &plan.runtime,
                super::publish::Failure::Rebuild,
                self.workspace,
                self.executor.provider_name(),
            )
        };
        let id = candidate.id.clone();
        self.verify_replacement(&candidate)?;
        plan.verify_record(&candidate)?;
        let user = super::mapping::session_user(
            project,
            &candidate,
            false,
            self.workspace,
            self.executor.provider_name(),
        )?;
        startup::report_metadata(image, project, candidate.image_metadata.as_deref());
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
        // Rollback may remove a failed candidate, so where its logs are is
        // reported after cleanup.
        let sample = startup::start_container(self.executor, &id, plan.command, Logs::Deferred)
            .map_err(advise)?;
        // Never advance the old container's hook checkpoint. An interrupted
        // candidate is discarded, including its partial writable layer.
        let generation = self
            .agent
            .hook_generation(self.executor, &candidate, false)?;
        let hooks = startup::finish_hooks(
            self.executor,
            project,
            startup::HookTarget {
                generation: generation.as_ref(),
                id: &id,
                user: user.as_deref(),
                workspace: self.workspace,
                folder: &plan.folder,
                dotfiles: self.dotfiles.as_ref(),
            },
            Some(Hook::OnCreate),
            &mut super::user_env::UserEnvCache::default(),
            |_| Ok(()),
        );
        let sample =
            startup::confirm_hooks(self.executor, &id, sample.as_ref(), Logs::Deferred, hooks)?;
        podman::rename(self.executor, &self.journal.original, &self.backup)?;
        podman::rename(self.executor, &id, &self.name)?;
        // The commit point needs the canonical name to still refer to the
        // candidate, and a confirmed instance to still be the one running, so
        // a candidate renamed by another client is never committed.
        match &sample {
            Some(sample) => {
                Liveness::named(self.executor, &self.name, &id, Logs::Deferred)
                    .recheck(sample)
                    .map_err(startup::remedy)?;
            }
            None => ensure!(
                self.inspect(&self.name)?.is_some_and(|c| c.id == id),
                "container name {} no longer refers to the replacement container {id}; refusing to commit it",
                self.name
            ),
        }
        self.target()?.devcontainer = Some(project.config_path().to_owned());
        self.journal.committed = true;
        self.persist(false)?;
        super::publish::report(self.executor, &plan.runtime, &id);
        Ok(())
    }

    fn rollback(&mut self) -> Result<Restored> {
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
                self.remove_unjournaled(&stage.id)?;
                self.forget_generation(&stage)?;
            }
            // The original was never stopped or renamed, but it may have
            // exited or been renamed since.
            let original = self
                .inspect(&self.name)?
                .filter(|original| original.id == self.journal.original);
            let inspected = Instant::now();
            if let Some(original) = original {
                return self.restored(&original, inspected, false);
            }
            self.persist(true)?;
            return Ok(Restored::Displaced);
        }
        let canonical = self.inspect(&self.name)?;
        let backup = self.inspect(&self.backup)?;
        // Both inspections finished before this instant, so it can date
        // either one as the original's first running sample.
        let inspected = Instant::now();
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
            self.discarded = true;
            self.forget_generation(candidate)?;
        }
        if backup.is_some() {
            podman::rename(self.executor, &original.id, &self.name)?;
        }
        let start = self.journal.was_running && original.status != "running";
        if start {
            ensure!(
                original.is_stopped(),
                "original container is {}; retry after it settles",
                original.status
            );
            // The names are restored and the candidate is gone, so a hold
            // clears the journal; `up` checks the ports again before any start.
            if let Err(hold) = super::publish::check_restart(self.executor, &original.id) {
                if hold.is::<ProviderUnavailable>() {
                    return Err(hold);
                }
                self.persist(true)?;
                return Ok(Restored::Held(hold));
            }
            // Leave the original's hooks for up with its own configuration.
            // Save before start so a disconnect after Podman restarts it still
            // leaves a checkpoint, including any unfinished creation hook.
            self.target()?.pending_hook.get_or_insert(Hook::PostStart);
            self.commit()?;
            let executor = self.executor;
            super::agent::ensure_mount_source(
                executor,
                original,
                &self.target()?.agent_generations,
            )?;
        }
        self.restored(original, inspected, start)
    }

    /// Remove a staged candidate before its ID is journaled. This rebuild
    /// never started it, so a running candidate belongs to another client:
    /// it is kept with the journal, never forced.
    fn remove_unjournaled(&self, id: &str) -> Result<()> {
        let provider = self.executor.provider_name();
        let recover = format!(
            "the rebuild journal remains; run sshpod rebuild {} --provider {provider} to recover",
            self.workspace
        );
        match podman::remove_stopped(self.executor, id)? {
            StoppedRemoval::Removed => Ok(()),
            StoppedRemoval::InUse => bail!(
                "the staged replacement container {id} on provider {provider:?} was started by another client, so it was kept and the original was left untouched; stop container {id}, then {recover}"
            ),
            StoppedRemoval::TimedOut => bail!(
                "the removal of the staged replacement container {id} on provider {provider:?} did not finish in time, so whether it still exists is unknown; {recover}"
            ),
        }
    }

    /// Confirm that the restored original keeps running one instance when
    /// the rebuild found it running, starting it first when `start` is set.
    /// Every probe resolves the canonical name and verifies the original's
    /// ID, and the rollback's ownership inspection is the first sample only
    /// when it saw the original running with a start marker. The names are
    /// restored either way, so the journal is cleared and `up` continues from
    /// the hook checkpoint. An unknown outcome is never retried here.
    fn restored(
        &mut self,
        original: &ManagedContainer,
        inspected: Instant,
        start: bool,
    ) -> Result<Restored> {
        let outcome = self.journal.was_running.then(|| {
            // The original's command mode is unknown here, so it gets the
            // stricter check.
            let liveness = Liveness::named(self.executor, &self.name, &original.id, Logs::Retained);
            if start {
                liveness.start()
            } else {
                let first = (original.status == "running")
                    .then(|| Sample::observed(original.started_at.as_deref(), inspected))
                    .flatten();
                liveness.confirm(first)
            }
        });
        self.persist(true)?;
        Ok(match outcome {
            None | Some(Ok(_)) => Restored::Confirmed,
            Some(Err(error)) => match error.outcome() {
                Outcome::Stopped => Restored::Stopped(error),
                Outcome::Restarted => Restored::Restarted(error),
                Outcome::Unknown => Restored::Unknown(error),
                Outcome::Gone => Restored::Displaced,
            },
        })
    }

    /// How to continue with the original, whose creation settings the
    /// failed configuration no longer matches: `up` would report drift.
    fn up_advice(&self, purpose: &str) -> String {
        format!(
            "restore the original creation settings in the Dev Container configuration, then run sshpod up {} --provider {} to {purpose}",
            self.workspace,
            self.executor.provider_name()
        )
    }

    fn displaced(&self) -> String {
        format!(
            "the original container {} no longer holds the workspace name {} on provider {:?}, so it was not restored; check which container holds that name before running sshpod up {} --provider {}",
            self.journal.original,
            self.name,
            self.executor.provider_name(),
            self.workspace,
            self.executor.provider_name()
        )
    }

    fn resume_hint(&self) -> Option<String> {
        let target = self
            .config
            .workspaces
            .get(self.workspace)?
            .targets
            .get(self.executor.provider_name())?;
        target
            .pending_hook
            .map(|_| self.up_advice("resume pending hooks"))
    }

    fn recover_failure(&mut self, error: anyhow::Error) -> anyhow::Error {
        let workspace = self.workspace;
        let provider = self.executor.provider_name();
        // Containers may already have changed, and the journal on disk is the
        // previous checkpoint. Rolling back while another process holds the
        // configuration lock could not record its outcome, so leave every
        // container in place for the next rebuild to recover from the journal.
        if LockError::is_configuration_busy(&error) {
            return error.context(format!(
                "the rebuild journal could not be updated; existing containers have been preserved. Retry sshpod rebuild {workspace} --provider {provider} to recover"
            ));
        }
        // A failed atomic save leaves the previous journal on disk.
        *self.config = match self.store.load_locked() {
            Ok(config) => config,
            Err(reload) => return error.context(format!(
                "could not reload the rebuild journal ({reload:#}); retry sshpod rebuild {workspace} --provider {provider} to recover"
            )),
        };
        self.journal.committed = false;
        let restored = self.rollback();
        let logs = self
            .logs_note(&error)
            .map(|note| format!("; {note}"))
            .unwrap_or_default();
        let message = match restored {
            Err(recovery) => format!(
                "rollback also failed ({recovery:#}){logs}; run sshpod rebuild {workspace} --provider {provider} to recover"
            ),
            Ok(Restored::Stopped(stopped)) => format!(
                "rebuild failed; restored the original workspace container, but it is not running ({stopped}){logs}; {}",
                self.up_advice("start it again")
            ),
            Ok(Restored::Restarted(restarted)) => format!(
                "rebuild failed; restored the original workspace container, but a different instance of it is running than the one first observed ({restarted}){logs}; {}",
                self.up_advice("confirm it")
            ),
            Ok(Restored::Unknown(unknown)) => format!(
                "rebuild failed; restored the original workspace container, but its state is unknown ({unknown}){logs}; {}",
                self.up_advice("check it and start it if needed")
            ),
            Ok(Restored::Held(hold)) => format!(
                "rebuild failed; restored the original workspace container but left it stopped ({hold:#}){logs}; {}",
                self.up_advice("start it once its ports can be published on the provider")
            ),
            Ok(Restored::Displaced) => format!("rebuild failed, and {}{logs}", self.displaced()),
            Ok(Restored::Confirmed) => {
                let resume = self
                    .resume_hint()
                    .map(|hint| format!("; {hint}"))
                    .unwrap_or_default();
                format!("rebuild failed; restored original workspace container{logs}{resume}")
            }
        };
        error.context(message)
    }

    /// Where a replacement that stopped during startup left its output,
    /// known only once rollback has finished.
    fn logs_note(&self, error: &anyhow::Error) -> Option<String> {
        let stopped = error
            .downcast_ref::<StartupError>()
            .is_some_and(StartupError::shows_output);
        let id = self.journal.replacement.as_deref().filter(|_| stopped)?;
        let removed =
            "the failed replacement's logs are not retained because the rollback removed it";
        if self.discarded {
            return Some(removed.to_owned());
        }
        // A removal whose outcome is unknown may still have taken effect, so
        // the logs command is named only for a replacement that still exists.
        Some(match podman::container_exists(self.executor, id) {
            Ok(true) => format!(
                "the failed replacement {id} was not removed; {}",
                podman::logs_hint(self.executor, id)
            ),
            Ok(false) => removed.to_owned(),
            Err(error) => {
                format!(
                    "could not check whether the failed replacement {id} still exists ({error:#})"
                )
            }
        })
    }

    fn retire_original(&mut self) -> Result<()> {
        // A retry after the original was removed only has the journal left to
        // clear, whatever state the other containers are in now. An original
        // that merely lost the backup name keeps the journal.
        let Some(old) = self.inspect(&self.backup)? else {
            return self.clear_without_backup();
        };
        ensure!(
            old.id == self.journal.original && old.is_stopped(),
            "backup has changed identity or is running; refusing to remove it"
        );
        // Resolved after the backup inspection, so a replacement renamed
        // meanwhile preserves the original.
        let active = self
            .inspect(&self.name)?
            .context("replacement container disappeared; preserving original")?;
        // The ownership inspection finished before this instant, so it can
        // be the replacement's first running sample.
        let inspected = Instant::now();
        self.verify_replacement(&active)?;
        // An override replacement keeps running its own shell; only an image
        // command can exit on its own, for example after a reboot.
        if self.journal.image_command {
            let first = (active.status == "running")
                .then(|| Sample::observed(active.started_at.as_deref(), inspected))
                .flatten();
            // The confirmation's last sample resolves the canonical name and
            // verifies the replacement's ID and start marker immediately
            // before the removal.
            Liveness::named(self.executor, &self.name, &active.id, Logs::Retained)
                .confirm(first)
                .map_err(|error| self.preserved(error, &active.id))?;
        }
        // Never forced: a backup someone started meanwhile keeps running.
        match podman::remove_stopped(self.executor, &old.id)? {
            StoppedRemoval::Removed => {
                self.forget_generation(&old)?;
                self.persist(true)
            }
            StoppedRemoval::InUse => bail!(
                "the original container {} was started during cleanup, so it has been kept as {} and the rebuild journal remains; stop it, then run sshpod rebuild {} --provider {} again to finish cleanup",
                old.id,
                self.backup,
                self.workspace,
                self.executor.provider_name()
            ),
            StoppedRemoval::TimedOut => bail!(
                "the removal of the original container {} did not finish in time, so whether it still exists is unknown and the rebuild journal remains; run sshpod rebuild {} --provider {} again to finish cleanup",
                old.id,
                self.workspace,
                self.executor.provider_name()
            ),
        }
    }

    fn clear_without_backup(&mut self) -> Result<()> {
        let original = &self.journal.original;
        let provider = self.executor.provider_name();
        let retry = format!(
            "then run sshpod rebuild {} --provider {provider} again to finish cleanup",
            self.workspace
        );
        match podman::container_exists(self.executor, original) {
            Ok(false) => self.persist(true),
            Ok(true) => bail!(
                "the original container {original} on provider {provider:?} no longer holds the backup name {} but still exists, so the rebuild journal remains; rename it back with `{} rename {original} {}` or remove it, {retry}",
                self.backup,
                shell_quote(&self.executor.provider().podman()),
                self.backup,
            ),
            Err(error) => Err(error.context(format!(
                "could not check whether the original container {original} on provider {provider:?} still exists, so the rebuild journal remains; check for it, {retry}"
            ))),
        }
    }

    fn preserved(&self, error: StartupError, replacement: &str) -> anyhow::Error {
        let provider = self.executor.provider_name();
        anyhow::Error::from(error).context(format!(
            "could not confirm that the committed replacement container {replacement} on provider {provider:?} keeps running, so the original container has been preserved as {}; make sure the replacement runs, for example with `{} start {replacement}`, then run sshpod rebuild {} --provider {provider} again to finish cleanup",
            self.backup,
            shell_quote(&self.executor.provider().podman()),
            self.workspace,
        ))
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

/// Journals from earlier releases omit the name. Those releases always used
/// the legacy name, but it is trusted only while this pair's container holds it.
fn journal_container_name(
    executor: &Executor,
    workspace: &str,
    journal: &RebuildJournal,
) -> Result<String> {
    if let Some(name) = &journal.container_name {
        return Ok(name.clone());
    }
    let legacy = naming::legacy_container_name(workspace, executor.provider_name());
    match podman::lookup_container(executor, &legacy, workspace)? {
        ContainerLookup::Owned(_) => Ok(legacy),
        ContainerLookup::Absent | ContainerLookup::Foreign => bail!(
            "the interrupted rebuild was recorded by an earlier sshpod and no container of this workspace holds {legacy}; finish the recovery with the sshpod version that started the rebuild. Existing containers have been preserved"
        ),
    }
}

pub(crate) fn rebuild(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    allow: &AllowList,
    forward_agent: Option<bool>,
) -> Result<UpResult> {
    ensure!(
        allow.is_empty() || provider.is_some(),
        "--allow requires --provider"
    );
    validate_name(workspace, "workspace")?;
    // The guards stay held through recovery and the final checkpoint.
    let (_guards, mut config, mut target) =
        super::guard_configured_target(store, workspace, provider)?;
    target.agent = super::agent::Policy::resolve(&config, &target.provider_name, forward_agent);
    if super::compose_state(&config, workspace, &target.provider_name).is_some() {
        target.agent.compose()?;
        target.agent = super::agent::Policy::Off;
    }
    let approval = super::RuntimeApproval::for_provider(
        &config,
        store,
        &target.provider_name,
        allow,
        super::ApprovalCommand::Create,
    )?;
    super::logs::record_attempt(store, workspace, &target.provider_name, "Rebuild", || {
        rebuild_target_runtime(store, &mut config, workspace, &target, &approval)
    })
}

fn recover(
    store: &Store,
    config: &mut Config,
    executor: &Executor,
    workspace: &str,
    journal: RebuildJournal,
) -> Result<(String, &'static str, Vec<Diagnostic>)> {
    executor.progress(format_args!("Recovering the interrupted rebuild"));
    let name = journal_container_name(executor, workspace, &journal)?;
    let mut txn = Replacement::new(store, config, executor, workspace, journal, name.clone());
    let unrecorded = txn.target()?.container_name.is_none();
    if unrecorded || txn.journal.container_name.is_none() {
        // The legacy name is trusted only while a container of this pair
        // holds it, and rollback may release it. Record it in the journal and
        // the target in one save before any container changes so a retry
        // after a failed rollback recovers the same container.
        txn.journal.container_name = Some(name.clone());
        txn.target()?.container_name = Some(name.clone());
        txn.persist(false)?;
    }
    if txn.journal.committed {
        txn.retire_original()?;
        return Ok((
            name,
            "finished cleanup of the committed replacement",
            vec![],
        ));
    }
    match txn.rollback()? {
        Restored::Confirmed => {}
        Restored::Stopped(stopped) => {
            return Err(anyhow::Error::from(stopped).context(format!(
                "restored the original container after an interrupted rebuild, but it is not running; {}",
                txn.up_advice("start it again")
            )));
        }
        Restored::Restarted(restarted) => {
            return Err(anyhow::Error::from(restarted).context(format!(
                "restored the original container after an interrupted rebuild, but a different instance of it is running than the one first observed; {}",
                txn.up_advice("confirm it")
            )));
        }
        Restored::Unknown(unknown) => {
            return Err(anyhow::Error::from(unknown).context(format!(
                "restored the original container after an interrupted rebuild, but its state is unknown; {}",
                txn.up_advice("check it and start it if needed")
            )));
        }
        Restored::Held(hold) => {
            return Err(hold.context(format!(
                "restored the original container after an interrupted rebuild but left it stopped; {}",
                txn.up_advice("start it once its ports can be published on the provider")
            )));
        }
        Restored::Displaced => {
            bail!("after an interrupted rebuild, {}", txn.displaced());
        }
    }
    let diagnostics = txn
        .resume_hint()
        .map(|hint| Diagnostic::warning(workspace, "pending-hooks", hint))
        .into_iter()
        .collect();
    Ok((
        name,
        "restored original container after an interrupted rebuild",
        diagnostics,
    ))
}

fn rebuild_target_runtime(
    store: &Store,
    config: &mut Config,
    workspace: &str,
    target: &super::ResolvedTarget,
    approval: &super::RuntimeApproval,
) -> Result<UpResult> {
    let executor = Executor::new(&target.provider_name, &target.provider);
    let saved = rebuild_target(config, workspace, &target.provider_name)?;
    let result = |container, operation, diagnostics| UpResult {
        workspace: workspace.to_owned(),
        provider: target.provider_name.clone(),
        container,
        operation,
        diagnostics,
        legacy: false,
    };
    if let Some(journal) = saved.rebuild.clone() {
        let (name, operation, diagnostics) = recover(store, config, &executor, workspace, journal)?;
        return Ok(result(name, operation, diagnostics));
    }
    saved.require_completed_legacy_sync(workspace, &target.provider_name)?;
    executor.progress(format_args!("Checking the workspace container"));
    let mut resolved = container::resolve(&executor, workspace, saved.into())?;
    let name = resolved.name.clone();
    let old = resolved.current.take().with_context(|| {
        format!("workspace has no managed container {name}; use sshpod up {workspace}")
    })?;
    ensure!(
        old.status == "running" || old.is_stopped(),
        "cannot rebuild container in state {}",
        old.status
    );
    let checkout = resolve_checkout(&executor, workspace, target)?;
    let root = target.workspace_root(&executor, checkout.root.clone())?;
    executor.progress(format_args!("Loading the Dev Container configuration"));
    let project = load_project(
        &executor,
        root,
        None,
        target.devcontainer.as_deref(),
        workspace,
        super::selection::Prompt::Terminal,
    )?;
    ensure!(
        !matches!(
            project.config().source,
            crate::devcontainer::ContainerSource::Compose(_)
        ),
        "delete the standalone workspace before switching to Compose"
    );
    let runtime = super::runtime::authorize_runtime(&project, approval, &target.provider_name)?;
    if project.physical_subdir().is_some() {
        super::plan::workspace_mounts(&executor, &project, workspace, PlanPurpose::Create)?;
    }
    let runtime = super::publish::preflight(&executor, runtime)?;
    lifecycle::run_host(
        &executor,
        project.root()?,
        project.config().lifecycle.initialize.as_ref(),
    )?;
    project.reverify_root(&executor)?;
    let mut plan =
        CreationPlan::resolve(&executor, &project, workspace, PlanPurpose::Create, runtime)?;
    plan.forward_agent = target.agent != super::agent::Policy::Off;
    let image = plan.prepare(&executor, &project, approval)?;
    let fingerprint = plan.fingerprint()?;
    let journal = RebuildJournal {
        token: super::new_token()?,
        original: old.id,
        was_running: old.status == "running",
        replacement: None,
        committed: false,
        container_name: Some(name.clone()),
        image_command: plan.command == ContainerCommand::Image,
    };
    // The resolved names reach disk in the same save as the journal.
    let binding = binding_mut(config, workspace, &target.provider_name)?;
    resolved.record(binding);
    checkout.record(binding);
    let mut txn = Replacement::new(store, config, &executor, workspace, journal, name.clone());
    txn.agent = target.agent;
    ensure!(
        txn.inspect(&txn.staging)?.is_none() && txn.inspect(&txn.backup)?.is_none(),
        "temporary rebuild name is occupied; existing containers preserved"
    );
    txn.persist(false)?;
    if let Err(error) = txn.replace(&plan, &project, &image, &fingerprint) {
        return Err(txn.recover_failure(error));
    }
    txn.retire_original().with_context(|| format!("replacement committed; retry sshpod rebuild {workspace} --provider {} to finish cleanup", target.provider_name))?;
    Ok(result(
        name,
        "rebuilt and started",
        project.config().diagnostics.clone(),
    ))
}
