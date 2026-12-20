//! Persisted provider bindings and lifecycle state, including legacy fields.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    AllowList, extensions::TargetOptions, provider::ProviderConfig, subdir::WorkspaceSubdir,
};
use crate::{
    naming,
    provider::{
        Provider, is_git_source, validate_git_ref, validate_name, validate_network_git_source,
    },
};

/// Persistent sshpod configuration and workspace state.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ssh_config_path: Option<String>,
    /// Explicit client file choices, keyed by generated OpenSSH host alias.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) ssh_config_files: BTreeMap<String, PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dotfiles: Option<Dotfiles>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sshpod_agent: Option<CompanionConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) workspaces: BTreeMap<String, Workspace>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) target_options: TargetOptions,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) retained_compose_projects: BTreeMap<String, String>,
    /// Loaded from the private receipts file, never from this one.
    #[serde(skip)]
    pub(super) receipts: super::receipts::ReceiptState,
}

/// Optional source overrides for the pinned companion release.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct CompanionConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) release_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) release_base_url: Option<String>,
}

impl CompanionConfig {
    pub(crate) const MAX_PATH: usize = 1024;

    pub(crate) fn valid_absolute_path(path: &Path) -> bool {
        path.is_absolute()
            && path.to_str().is_some_and(|text| {
                text.len() <= Self::MAX_PATH && !text.chars().any(char::is_control)
            })
            && !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.release_dir.is_none() || self.release_base_url.is_none(),
            "sshpodAgent accepts either releaseDir or releaseBaseUrl"
        );
        if let Some(path) = &self.release_dir {
            ensure!(
                Self::valid_absolute_path(path),
                "sshpodAgent.releaseDir must be an absolute path of at most 1024 bytes without control characters or .. components"
            );
        }
        if let Some(url) = &self.release_base_url {
            ensure!(
                valid_release_url(url),
                "sshpodAgent.releaseBaseUrl must be an HTTPS base URL of at most 1024 bytes without credentials, whitespace, query, or fragment"
            );
        }
        Ok(())
    }
}

fn valid_release_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url.len() > 1024
        || url.contains(['?', '#', '\\'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let port = if let Some(address) = authority.strip_prefix('[') {
        let Some((ip, suffix)) = address.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        if suffix.is_empty() {
            None
        } else {
            let Some(port) = suffix.strip_prefix(':') else {
                return false;
            };
            Some(port)
        }
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(host, port)| (host, Some(port)));
        if !host
            .strip_suffix('.')
            .unwrap_or(host)
            .split('.')
            .all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return false;
        }
        port
    };
    port.is_none_or(|port| {
        !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|number| number != 0)
    }) && valid_release_url_path(path)
}

fn valid_release_url_path(path: &str) -> bool {
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !(b.is_ascii_alphanumeric()
            || b"-._~!$&'()*+,;=:@/".contains(&b)
            || !b.is_ascii())
        {
            return false;
        }
    }
    true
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
        validate_network_git_source(&self.repository).context("invalid dotfiles repository")?;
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
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    #[serde(default)]
    pub(crate) targets: BTreeMap<String, WorkspaceTarget>,
}

/// An agent directory sshpod created for a target, recorded where it was
/// created so cleanup still finds it after the runtime directory changes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentGeneration {
    pub(crate) name: String,
    pub(crate) directory: String,
}

/// Container start for which the standalone post-start hook completed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PostStartRecord {
    pub(crate) container_id: String,
    pub(crate) started_at: String,
}

/// One published checkout instance. Diagnostics must never expose its receipt.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct CheckoutToken(String);

impl CheckoutToken {
    pub(crate) fn from_receipt(value: String) -> Result<Self> {
        let token = Self(value);
        ensure!(token.valid(), "invalid checkout publication receipt");
        Ok(token)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn valid(&self) -> bool {
        self.0.len() == 32
            && self
                .0
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }
}

impl std::fmt::Debug for CheckoutToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Only paths belong in the operator's configuration. Never resolve a
/// relative client path against the working directory of a later invocation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretMapping {
    pub(crate) client: PathBuf,
    pub(crate) to: String,
}

impl SecretMapping {
    pub(crate) fn name(to: &str) -> Result<&str> {
        use crate::file_manifest::{MAPPED, basename};
        to.strip_prefix(MAPPED)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|name| basename(name))
            .with_context(|| format!("use --to {MAPPED}/<name> with a single portable filename"))
    }

    fn validate_all(mappings: &[Self]) -> Result<()> {
        ensure!(
            mappings.len() <= crate::file_manifest::MAX_FILES,
            "at most 64 secret mappings per target"
        );
        let mut names = std::collections::HashSet::new();
        for mapping in mappings {
            ensure!(
                names.insert(Self::name(&mapping.to)?),
                "duplicate secret mapping destination"
            );
            let path = &mapping.client;
            ensure!(
                path.is_absolute()
                    && path
                        .to_str()
                        .is_some_and(|s| !s.chars().any(char::is_control)
                            && !s.ends_with('/')
                            && !s.ends_with("/."))
                    && !path
                        .components()
                        .any(|part| part == std::path::Component::ParentDir)
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(crate::file_manifest::basename),
                "use an absolute client file path without traversal and with a portable basename"
            );
        }
        Ok(())
    }
}

/// Source used for a workspace on one provider.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceTarget {
    #[serde(
        default,
        rename = "purgePending",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub(crate) purge_pending: bool,
    #[serde(skip)]
    pub(crate) checkout_token: Option<CheckoutToken>,
    // Cleanup inventory, never authority to attach a session.
    #[serde(skip)]
    pub(crate) agent_generations: Vec<AgentGeneration>,
    #[serde(skip)]
    pub(crate) secret_mappings: Vec<SecretMapping>,
    pub(crate) source: String,
    #[serde(default, rename = "gitRef", skip_serializing)]
    pub(crate) git_ref: Option<String>,
    #[serde(default, skip_serializing)]
    pub(crate) dotfiles: Option<Dotfiles>,
    #[serde(default, skip_serializing, rename = "inheritDotfiles")]
    pub(crate) inherit_dotfiles: bool,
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
    #[serde(skip)]
    pub(crate) post_start: Option<PostStartRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rebuild: Option<RebuildJournal>,
    #[serde(default, skip_serializing)]
    pub(crate) compose: Option<ComposeState>,
    // Persisted only through targetOptions, so earlier releases fail closed.
    #[serde(skip)]
    pub(crate) container_name: Option<String>,
    #[serde(skip)]
    pub(crate) checkout: Option<String>,
    /// The checkout-relative workspace directory the operator selected.
    #[serde(skip)]
    pub(crate) subdir: Option<WorkspaceSubdir>,
    /// Where `subdir` physically led when the target was bound. Every later
    /// read must resolve to the same directory, so a retargeted link inside
    /// the checkout is refused rather than followed.
    #[serde(skip)]
    pub(crate) physical_subdir: Option<WorkspaceSubdir>,
}

impl WorkspaceTarget {
    fn validate_recorded_names(&self, name: &str, provider: &str) -> Result<()> {
        // The receipt is read from another file and is checked when a purge
        // needs it, so the two files never have to agree for a load.
        ensure!(
            !self.purge_pending
                || (self.checkout.is_some() && self.compose.is_none() && self.rebuild.is_none()),
            "incomplete pending checkout purge"
        );
        let journal_name = self
            .rebuild
            .as_ref()
            .and_then(|r| r.container_name.as_ref());
        for recorded in self.container_name.iter().chain(journal_name) {
            ensure!(
                naming::is_container_name_for(recorded, name, provider)?,
                "workspace {name:?} has an invalid recorded container name on provider {provider:?}"
            );
        }
        // Both derivations are valid for the pair, but a rebuild
        // journal must recover the very container the target records.
        // Recovery of a journal without a name records it in both in
        // one save, so a recorded target with an unnamed journal is
        // never produced.
        if let (Some(recorded), Some(_)) = (&self.container_name, &self.rebuild) {
            let Some(journal) = journal_name else {
                bail!(
                    "workspace {name:?} records container {recorded:?} but its rebuild journal records no container name on provider {provider:?}"
                );
            };
            ensure!(
                recorded == journal,
                "workspace {name:?} records container {recorded:?} but its rebuild journal names {journal:?} on provider {provider:?}"
            );
        }
        if let Some(leaf) = &self.checkout {
            ensure!(
                naming::is_checkout_leaf_for(leaf, name, provider)?,
                "workspace {name:?} has an invalid recorded checkout on provider {provider:?}"
            );
        }
        Ok(())
    }

    /// A subdirectory selects part of a managed Git checkout and is saved
    /// together with its physical resolution. Compose under a subdirectory
    /// is not supported yet.
    fn validate_subdir(&self, name: &str, provider_name: &str) -> Result<()> {
        match (&self.subdir, &self.physical_subdir) {
            (None, None) => Ok(()),
            (Some(_), Some(_)) => {
                ensure!(
                    is_git_source(&self.source),
                    "workspace {name:?} on provider {provider_name:?} records a workspace subdirectory, but only targets cloned from a Git URL support one; remove it from the configuration"
                );
                // `up` accepts only network sources for a subdirectory target;
                // a hand-edited file:// or credential-bearing URL is refused
                // before any provider command.
                validate_network_git_source(&self.source).with_context(|| {
                    format!(
                        "workspace {name:?} on provider {provider_name:?} records a workspace subdirectory for an unsupported Git source"
                    )
                })?;
                ensure!(
                    self.compose.is_none(),
                    "workspace {name:?} on provider {provider_name:?} records both a workspace subdirectory and Compose state, which sshpod does not support"
                );
                Ok(())
            }
            (Some(_), None) => bail!(
                "workspace {name:?} on provider {provider_name:?} has an incomplete workspace subdirectory record: targetOptions.{name}.{provider_name}.subdir is set without physicalSubdir; restore physicalSubdir to the checkout-relative directory the subdirectory led to when the target was created, or remove subdir to use the checkout root"
            ),
            (None, Some(_)) => bail!(
                "workspace {name:?} on provider {provider_name:?} has an incomplete workspace subdirectory record: targetOptions.{name}.{provider_name}.physicalSubdir is set without subdir; restore subdir to the selector the target was created with, or remove physicalSubdir"
            ),
        }
    }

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
    // Saved while the checkout still exists so cleanup can retain the same
    // namespace even after a symlink or its target has been removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_key: Option<String>,
    /// The verified Feature image survives restarts without rebuilding or pulling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) feature_image: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) relabel_checkout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recovery: Option<ComposeRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<ComposeAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secret_mount: Option<ComposeSecretMount>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeSecretMount {
    pub(crate) container: String,
    pub(crate) user: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeAgent {
    pub(crate) generation: AgentGeneration,
    pub(crate) relabel: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComposeRecovery {
    pub(crate) container: String,
    pub(crate) user: String,
    pub(crate) folder: String,
}

impl ComposeRecovery {
    fn is_valid(&self) -> bool {
        valid_hex(&self.container, 64)
            && crate::identity::Selector::parse(&self.user)
                .ok()
                .and_then(crate::identity::Selector::numeric)
                .is_some_and(|ids| ids.uid != 0 && ids.gid != 0)
            && Path::new(&self.folder).is_absolute()
            && !self.folder.chars().any(char::is_control)
    }
}

impl ComposeState {
    fn is_valid(&self) -> bool {
        Self::valid_project(&self.project)
            && self
                .source_key
                .as_deref()
                .is_none_or(|key| valid_hex(key, 64))
            && self
                .fingerprint
                .split_once(':')
                .is_some_and(|(version, value)| {
                    matches!(
                        version,
                        "compose-v1" | "compose-v2" | "compose-v3" | "compose-features-v1"
                    ) && valid_hex(value, 64)
                })
            && self
                .feature_image
                .as_deref()
                .is_none_or(|id| valid_hex(id, 64))
            && (self.feature_image.is_some()
                == self.fingerprint.starts_with("compose-features-v1:"))
            && self.recovery.as_ref().is_none_or(ComposeRecovery::is_valid)
            && self.agent.as_ref().is_none_or(|agent| {
                crate::provider::agent::Generation::recorded(
                    &agent.generation.name,
                    &agent.generation.directory,
                )
                .is_ok()
            })
            && self.secret_mount.as_ref().is_none_or(|mount| {
                valid_hex(&mount.container, 64)
                    && (mount.user == "@" || crate::identity::Selector::parse(&mount.user).is_ok())
            })
            && Path::new(&self.file).is_absolute()
            && !self.file.chars().any(char::is_control)
    }

    pub(crate) fn valid_project(name: &str) -> bool {
        name.strip_prefix("sshpod-")
            .is_some_and(|token| valid_hex(token, 32))
    }
}

fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
    /// Absent only in journals written before unambiguous naming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) container_name: Option<String>,
    /// The replacement runs its image's own command (`overrideCommand:
    /// false`), so cleanup must confirm it keeps running before discarding
    /// the original. Journals written before this was recorded never had
    /// such a replacement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) image_command: bool,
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

impl Hook {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::OnCreate => "onCreateCommand",
            Self::UpdateContent => "updateContentCommand",
            Self::PostCreate => "postCreateCommand",
            Self::Dotfiles => "dotfiles installer",
            Self::PostStart => "postStartCommand",
        }
    }
}

impl Config {
    pub(crate) fn target_dotfiles(&self, workspace: &str, provider: &str) -> Option<&Dotfiles> {
        let target = self.workspaces.get(workspace)?.targets.get(provider)?;
        target
            .dotfiles
            .as_ref()
            .or(self.dotfiles.as_ref().filter(|_| target.inherit_dotfiles))
    }

    pub(crate) fn provider(&self, name: &str) -> Option<&Provider> {
        self.providers.get(name).map(|provider| &provider.transport)
    }

    pub(crate) fn provider_allow(&self, name: &str) -> Option<&AllowList> {
        self.providers.get(name).map(|provider| &provider.allow)
    }

    pub(crate) fn provider_restart(&self, name: &str) -> super::RestartPolicy {
        self.providers
            .get(name)
            .map_or_else(super::RestartPolicy::default, |provider| provider.restart)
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

    fn validate_ssh_config_paths(&self) -> Result<()> {
        if let Some(path) = &self.ssh_config_path {
            ensure!(
                path.len() <= 1024
                    && (path.starts_with('/') || path.starts_with("~/"))
                    && !path.chars().any(char::is_control)
                    && !path.ends_with('/')
                    && !path.ends_with("/.")
                    && !path.split('/').any(|part| part == ".."),
                "sshConfigPath must name an absolute or ~/ file path of at most 1024 bytes, without control characters or .. components"
            );
        }
        ensure!(
            self.ssh_config_files.iter().all(|(alias, path)| {
                alias.ends_with(".sshpod")
                    && alias.len() <= 202
                    && alias
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && path.is_absolute()
                    && path
                        .to_str()
                        .is_some_and(|path| !path.chars().any(char::is_control))
            }),
            "invalid remembered ssh-config file destination"
        );
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        for (name, provider) in &self.providers {
            validate_name(name, "provider")?;
            provider.transport.validate(name)?;
        }
        self.default_provider()?;
        if let Some(agent) = &self.sshpod_agent {
            agent.validate()?;
        }
        self.validate_ssh_config_paths()?;
        ensure!(
            self.retained_compose_projects
                .iter()
                .all(|(key, name)| valid_hex(key, 64) && ComposeState::valid_project(name)),
            "invalid retained Compose projects"
        );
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
                self.provider(provider).with_context(|| {
                    format!("workspace {name:?} references unknown provider {provider:?}")
                })?;
                target.validate_subdir(name, provider)?;
                ensure!(
                    !target.source.trim().is_empty(),
                    "workspace {name:?} has an empty source for provider {provider:?}"
                );
                if let Some(dotfiles) = &target.dotfiles {
                    dotfiles.validate()?;
                }
                // Inline and targetOptions refs are merged before validation,
                // so a saved ref is checked before any provider command.
                if let Some(reference) = &target.git_ref {
                    validate_git_ref(reference).with_context(|| {
                        format!("workspace {name:?} has an invalid saved Git ref on provider {provider:?}")
                    })?;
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
                target.validate_recorded_names(name, provider)?;
                SecretMapping::validate_all(&target.secret_mappings).with_context(|| {
                    format!("invalid secret mappings for {name:?} on {provider:?}")
                })?;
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
        self.providers.insert(
            name.to_owned(),
            ProviderConfig {
                forward_agent: false,
                restart: super::RestartPolicy::No,
                transport: provider,
                allow: AllowList::new(),
            },
        );
        Ok(())
    }

    /// Delete `name` only while it is still the provider the caller observed.
    /// A provider deleted and re-added since then is a different provider,
    /// and its new targets must survive.
    pub(crate) fn delete_provider(&mut self, name: &str, observed: &ProviderConfig) -> Result<()> {
        ensure!(
            self.providers.get(name) == Some(observed),
            "provider {name:?} changed while sshpod was deleting it; run the command again"
        );
        ensure!(
            self.default_provider.as_deref() != Some(name),
            "cannot delete default provider {name:?}; change defaultProvider first"
        );
        ensure!(
            self.workspaces
                .values()
                .all(|w| w.targets.get(name).is_none_or(|t| !t.purge_pending)),
            "provider has a pending checkout purge; finish sshpod delete --purge first"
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

#[cfg(test)]
mod compose_tests {
    #[test]
    fn compose_state_requires_an_image_exactly_for_feature_fingerprints() {
        let mut state = super::ComposeState {
            project: format!("sshpod-{}", "1".repeat(32)),
            file: "/src/compose.yaml".into(),
            fingerprint: format!("compose-features-v1:{}", "a".repeat(64)),
            feature_image: None,
            source_key: None,
            relabel_checkout: false,
            recovery: None,
            agent: None,
            secret_mount: None,
        };
        for (fingerprint, image, valid) in [
            ("compose-features-v1", None, false),
            ("compose-features-v1", Some("a".repeat(64)), true),
            ("compose-features-v1", Some("A".repeat(64)), false),
            ("compose-features-v1", Some("short".into()), false),
            ("compose-v2", None, true),
            ("compose-v3", None, true),
            ("compose-v3", Some("a".repeat(64)), false),
        ] {
            state.fingerprint = format!("{fingerprint}:{}", "a".repeat(64));
            state.feature_image = image;
            assert_eq!(state.is_valid(), valid);
        }
    }
}
