//! Patches that lifecycle operations commit to a freshly loaded configuration.
//!
//! An operation owns its target while it holds the target lock, so each
//! commit replaces or removes only that entry. It never writes back a stale
//! snapshot of the rest of the configuration.

use anyhow::{Context, Result, bail};

use super::{
    Store,
    model::{Config, Dotfiles, WorkspaceTarget},
};

/// Whether a commit creates the target or replaces the operation's own entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TargetWrite {
    /// The first commit of a new binding: the target must still be absent.
    Insert,
    /// A later checkpoint of a binding this operation holds the lock for.
    Update,
}

/// A Compose project namespace kept after deletion so a matching workspace can
/// reattach its named volumes.
#[derive(Debug)]
pub(crate) struct ComposeRetention {
    pub(crate) key: String,
    pub(crate) project: String,
}

/// A target as its commit saved it, with the dotfiles its hooks must install.
/// The commit decides from the configuration on disk, which may differ from
/// the snapshot the operation started from.
pub(crate) struct SavedTarget {
    pub(crate) target: WorkspaceTarget,
    pub(crate) dotfiles: Option<Dotfiles>,
}

impl Store {
    pub(crate) fn commit_target(
        &self,
        model: &Config,
        workspace: &str,
        provider: &str,
        write: TargetWrite,
    ) -> Result<SavedTarget> {
        let entry = model
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(provider))
            .context("workspace target disappeared")?;
        self.commit(|fresh| fresh.upsert_target(workspace, provider, entry, write))
    }

    /// Remove one target. A target that is already gone counts as removed, so
    /// a retry after an interrupted delete succeeds.
    pub(crate) fn commit_removal(
        &self,
        workspace: &str,
        provider: &str,
        retention: Option<ComposeRetention>,
    ) -> Result<()> {
        // Removal reports post-rename warnings with the exact target and
        // retry command, since an unqualified retry could select another.
        self.commit_with(
            |fresh| {
                fresh.remove_target(workspace, provider, retention);
                Ok(())
            },
            |store, config| config.save_to(store.path()),
        )
    }
}

impl Config {
    pub(super) fn upsert_target(
        &mut self,
        workspace: &str,
        provider: &str,
        entry: &WorkspaceTarget,
        write: TargetWrite,
    ) -> Result<SavedTarget> {
        let saved = self
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(provider));
        // Lifecycle checkpoints must preserve operator edits made on disk
        // since the operation began.
        let mut entry = entry.clone();
        match (write, saved) {
            (TargetWrite::Insert, Some(_)) => bail!(
                "workspace {workspace:?} on provider {provider:?} was configured by another sshpod operation; retry the command"
            ),
            (TargetWrite::Insert, None) => entry.inherit_dotfiles = self.dotfiles.is_some(),
            (TargetWrite::Update, Some(saved)) => {
                entry.inherit_dotfiles = saved.inherit_dotfiles;
                entry.secret_mappings.clone_from(&saved.secret_mappings);
            }
            (TargetWrite::Update, None) => {}
        }
        self.ensure_unique_names(workspace, provider, &entry)?;
        self.workspaces
            .entry(workspace.to_owned())
            .or_default()
            .targets
            .insert(provider.to_owned(), entry.clone());
        Ok(SavedTarget {
            dotfiles: self.target_dotfiles(workspace, provider).cloned(),
            target: entry,
        })
    }

    pub(super) fn remove_target(
        &mut self,
        workspace: &str,
        provider: &str,
        retention: Option<ComposeRetention>,
    ) {
        if let Some(ComposeRetention { key, project }) = retention {
            self.retained_compose_projects.insert(key, project);
        }
        if let Some(entry) = self.workspaces.get_mut(workspace) {
            entry.targets.remove(provider);
            if entry.targets.is_empty() {
                self.workspaces.remove(workspace);
            }
        }
    }

    /// Refuse lifecycle work on a target whose recorded names another target
    /// also records, before any runtime or Git call. An absent target has no
    /// recorded names; its first commit checks the names it resolves.
    pub(crate) fn ensure_unique_recorded_names(
        &self,
        workspace: &str,
        provider: &str,
    ) -> Result<()> {
        match self
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(provider))
        {
            Some(entry) => self.ensure_unique_names(workspace, provider, entry),
            None => Ok(()),
        }
    }

    /// Another target that records a container name or checkout leaf this
    /// target records, if any.
    pub(crate) fn recorded_name_sharer(
        &self,
        workspace: &str,
        provider: &str,
    ) -> Option<SharedName<'_>> {
        let entry = self.workspaces.get(workspace)?.targets.get(provider)?;
        self.shared_name(workspace, provider, entry)
    }

    /// Defense in depth for per-target locking: two targets that record one
    /// container name, or one checkout leaf, would race under different
    /// target locks. Both are compared across every provider: differently
    /// named providers can reach one Podman, and checkout leaves are global,
    /// as for checkout rivals.
    fn ensure_unique_names(
        &self,
        workspace: &str,
        provider: &str,
        entry: &WorkspaceTarget,
    ) -> Result<()> {
        if let Some(SharedName {
            workspace: other_workspace,
            provider: other_provider,
            kind,
            name,
        }) = self.shared_name(workspace, provider, entry)
        {
            bail!(
                "workspace {workspace:?} on provider {provider:?} records {kind} {name:?}, which workspace {other_workspace:?} on provider {other_provider:?} also records; delete one of these targets"
            );
        }
        Ok(())
    }

    fn shared_name<'a>(
        &'a self,
        workspace: &str,
        provider: &str,
        entry: &'a WorkspaceTarget,
    ) -> Option<SharedName<'a>> {
        for (other_workspace, binding) in &self.workspaces {
            for (other_provider, other) in &binding.targets {
                if other_workspace == workspace && other_provider == provider {
                    continue;
                }
                let shared = |kind, mine: &'a Option<String>, theirs: &Option<String>| {
                    let name = mine.as_deref()?;
                    (theirs.as_deref() == Some(name)).then_some(SharedName {
                        workspace: other_workspace,
                        provider: other_provider,
                        kind,
                        name,
                    })
                };
                let found = shared("container", &entry.container_name, &other.container_name)
                    .or_else(|| shared("checkout", &entry.checkout, &other.checkout));
                if found.is_some() {
                    return found;
                }
            }
        }
        None
    }
}

/// A container name or checkout leaf that another target also records.
pub(crate) struct SharedName<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) provider: &'a str,
    kind: &'static str,
    name: &'a str,
}

#[cfg(test)]
mod tests;
