//! Persisted provider bindings and lifecycle state, including legacy fields.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::provider::{Provider, validate_name};

/// Persistent sshpod configuration and workspace state.
#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dotfiles: Option<Dotfiles>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) providers: BTreeMap<String, Provider>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) workspaces: BTreeMap<String, Workspace>,
}

/// Personal setup explicitly configured by the operator.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dotfiles {
    pub(crate) repository: String,
    pub(crate) script: Option<String>,
}

impl Dotfiles {
    pub(crate) fn script(&self) -> &str {
        self.script.as_deref().unwrap_or("install.sh")
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.script().is_empty()
                && Path::new(self.script())
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "dotfiles script must be a relative path within the dotfiles repository"
        );
        Ok(())
    }
}

/// One logical workspace with a target for each configured provider.
#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    #[serde(default)]
    pub(crate) targets: BTreeMap<String, WorkspaceTarget>,
}

/// Source used for a workspace on one provider.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceTarget {
    pub(crate) source: String,
    #[serde(default, rename = "gitRef", skip_serializing_if = "Option::is_none")]
    pub(crate) git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dotfiles: Option<Dotfiles>,
    // Keep the 0.2.0 sync metadata on disk so an unfinished sync can still
    // be resumed using that release after other configuration writes.
    #[serde(default, rename = "syncFrom", skip_serializing_if = "Option::is_none")]
    pub(crate) legacy_sync_from: Option<PathBuf>,
    #[serde(
        default,
        rename = "syncPending",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) legacy_sync_pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) devcontainer: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "pendingHook"
    )]
    pub(crate) pending_hook: Option<Hook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rebuild: Option<RebuildJournal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compose: Option<ComposeState>,
}

impl WorkspaceTarget {
    pub(crate) fn require_completed_legacy_sync(
        &self,
        workspace: &str,
        provider: &str,
    ) -> Result<()> {
        ensure!(
            self.legacy_sync_pending.is_none(),
            "workspace {workspace:?} on provider {provider:?} has an unfinished sync from sshpod 0.2.0; finish it with that version from its original local checkout or choose a different workspace name"
        );
        Ok(())
    }
}

/// The private Compose project used for one workspace target.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeState {
    pub(crate) project: String,
    pub(crate) file: String,
    pub(crate) fingerprint: String,
}

impl ComposeState {
    fn is_valid(&self) -> bool {
        let token = self.project.strip_prefix("sshpod-");
        let valid_hex = |value: &str, length| {
            value.len() == length
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        token.is_some_and(|value| valid_hex(value, 32))
            && self
                .fingerprint
                .strip_prefix("compose-v1:")
                .is_some_and(|value| valid_hex(value, 64))
            && Path::new(&self.file).is_absolute()
            && !self.file.chars().any(char::is_control)
    }
}

/// Persist before changing either container. Only the committed phase is
/// allowed to discard the old writable layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RebuildJournal {
    pub(crate) token: String,
    pub(crate) original: String,
    pub(crate) was_running: bool,
    pub(crate) replacement: Option<String>,
    pub(crate) committed: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Hook {
    OnCreate,
    UpdateContent,
    PostCreate,
    Dotfiles,
    PostStart,
}

impl Config {
    pub(crate) fn provider(&self, name: &str) -> Option<&Provider> {
        self.providers.get(name)
    }

    pub(crate) fn default_provider(&self) -> Result<Option<(&str, &Provider)>> {
        let Some(name) = self.default_provider.as_deref() else {
            return Ok(None);
        };
        let provider = self
            .provider(name)
            .with_context(|| format!("default provider {name:?} does not exist"))?;
        Ok(Some((name, provider)))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        for (name, provider) in &self.providers {
            validate_name(name, "provider")?;
            provider.validate(name)?;
        }
        self.default_provider()?;
        if let Some(dotfiles) = &self.dotfiles {
            dotfiles.validate()?;
        }
        for (name, workspace) in &self.workspaces {
            validate_name(name, "workspace")?;
            ensure!(
                !workspace.targets.is_empty(),
                "workspace {name:?} has no provider targets"
            );
            for (provider, target) in &workspace.targets {
                ensure!(
                    self.providers.contains_key(provider),
                    "workspace {name:?} references unknown provider {provider:?}"
                );
                ensure!(
                    !target.source.trim().is_empty(),
                    "workspace {name:?} has an empty source for provider {provider:?}"
                );
                if let Some(dotfiles) = &target.dotfiles {
                    dotfiles.validate()?;
                }
                if let Some(token) = &target.legacy_sync_pending {
                    ensure!(
                        target
                            .legacy_sync_from
                            .as_deref()
                            .is_some_and(Path::is_absolute)
                            && token.len() == 32
                            && token.bytes().all(|b| b.is_ascii_hexdigit()),
                        "workspace {name:?} has invalid legacy sync state on provider {provider:?}"
                    );
                }
                ensure!(
                    target.compose.as_ref().is_none_or(ComposeState::is_valid),
                    "workspace {name:?} has invalid Compose state on provider {provider:?}"
                );
                if let Some(rebuild) = &target.rebuild {
                    let valid_id =
                        |id: &str| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
                    ensure!(
                        rebuild.token.len() == 32
                            && rebuild.token.bytes().all(|b| b.is_ascii_hexdigit())
                            && valid_id(&rebuild.original)
                            && rebuild
                                .replacement
                                .as_deref()
                                .is_none_or(|id| id != rebuild.original && valid_id(id))
                            && (!rebuild.committed || rebuild.replacement.is_some()),
                        "workspace {name:?} has invalid rebuild state on provider {provider:?}"
                    );
                }
                if let Some(devcontainer) = &target.devcontainer {
                    ensure!(
                        !devcontainer.trim().is_empty(),
                        "workspace {name:?} has an empty devcontainer path for provider {provider:?}"
                    );
                }
            }
        }
        Ok(())
    }

    pub(crate) fn add_provider(&mut self, name: &str, provider: Provider) -> Result<()> {
        validate_name(name, "provider")?;
        provider.validate(name)?;
        if self.providers.contains_key(name) {
            bail!("provider {name:?} already exists");
        }
        self.providers.insert(name.to_owned(), provider);
        Ok(())
    }

    pub(crate) fn delete_provider(&mut self, name: &str) -> Result<()> {
        ensure!(
            self.providers.contains_key(name),
            "provider {name:?} does not exist"
        );
        ensure!(
            self.default_provider.as_deref() != Some(name),
            "cannot delete default provider {name:?}; change defaultProvider first"
        );
        ensure!(
            self.workspaces
                .values()
                .all(|w| w.targets.get(name).is_none_or(|t| t.rebuild.is_none())),
            "provider {name:?} has an unfinished workspace rebuild; recover it with sshpod rebuild first"
        );
        for workspace in self.workspaces.values_mut() {
            workspace.targets.remove(name);
        }
        self.workspaces
            .retain(|_, workspace| !workspace.targets.is_empty());
        self.providers.remove(name);
        Ok(())
    }
}
