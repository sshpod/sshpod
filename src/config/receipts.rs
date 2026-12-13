//! Keep checkout creation receipts out of the shared configuration file.
//!
//! Earlier releases reject unknown binding fields, so a receipt saved in
//! `config.yaml` would make an ordinary post-clone configuration unreadable
//! for them. Receipts live in a private sibling file that those releases never
//! open. Only a pending purge marks the shared configuration itself.
//!
//! A fresh clone's receipt is saved as soon as the clone publishes it, even
//! for a new binding that is saved only later at its approval or creation
//! point. A failure before that save starts leaves the receipt for a retry.
//! An interrupted first save can look like a deleted binding, so the receipt
//! is then ignored rather than restoring purge authority.
//! A damaged file or entry never stops the configuration from loading: it
//! withholds purge authority, and only a purge of an affected target says so.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, open};
use serde::{Deserialize, Serialize};

use super::model::{CheckoutToken, Config};

const RECEIPTS_FILENAME: &str = "checkout-receipts.yaml";
/// Far beyond any real configuration; a larger file counts as damaged.
const MAX_BYTES: usize = 1 << 20;

type Entries = BTreeMap<String, BTreeMap<String, String>>;

/// The file layout. Entries stay unparsed here, so one invalid receipt
/// affects only its own target. No `Debug`: the values are receipts.
#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Document {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    bindings: Entries,
    /// Receipts of fresh clones whose new binding was not saved yet.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unsaved_bindings: Entries,
}

/// What loading the receipts file found beyond the attached receipts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReceiptState {
    /// Why the file could not be used; saves then leave it untouched.
    unreadable: Option<String>,
    /// Bindings whose saved entry is not a valid receipt.
    invalid: BTreeSet<(String, String)>,
    unsaved: BTreeMap<String, BTreeMap<String, CheckoutToken>>,
    /// Unsaved entries superseded by a saved binding or committed token.
    superseded: BTreeSet<(String, String)>,
}

impl ReceiptState {
    /// Whether the receipts file was usable when the configuration loaded,
    /// so a save may reconcile it.
    pub(super) fn readable(&self) -> bool {
        self.unreadable.is_none()
    }
}

/// Why a binding has no usable receipt although one may have been saved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReceiptProblem {
    Unreadable(String),
    Invalid,
}

impl fmt::Display for ReceiptProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(reason) => {
                write!(f, "{RECEIPTS_FILENAME} cannot be used: {reason}")
            }
            Self::Invalid => write!(f, "its entry in {RECEIPTS_FILENAME} is not a valid receipt"),
        }
    }
}

pub(super) fn path(config: &Path) -> PathBuf {
    config.with_file_name(RECEIPTS_FILENAME)
}

/// Read the receipts file. A failure reason never quotes the file: a parser
/// message could reproduce a receipt.
pub(super) fn read(path: &Path) -> Result<Document, String> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = match open(path, flags, Mode::empty()).map_err(io::Error::from) {
        Ok(fd) => fs::File::from(fd),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
        Err(error) => return Err(error.to_string()),
    };
    if !file
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("it is not a regular file".into());
    }
    let mut contents = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut contents)
        .map_err(|error| error.to_string())?;
    if contents.len() > MAX_BYTES {
        return Err("it is larger than 1 MiB".into());
    }
    let text = String::from_utf8(contents).map_err(|_| "it is not UTF-8".to_owned())?;
    serde_saphyr::from_str_with_options(
        &text,
        serde_saphyr::options! {
            strict_booleans: true,
            with_snippet: false,
        },
    )
    .map_err(|_| "it is not a valid receipts document".to_owned())
}

/// The receipt writes around one configuration save. `before` keeps every
/// receipt the old or the new configuration names and is written first;
/// `after` keeps only what the new configuration needs.
pub(super) struct Update {
    pub(super) current: Document,
    pub(super) before: Document,
    pub(super) after: Document,
}

impl Update {
    pub(super) fn new(config: &Config, current: Document) -> Self {
        let wanted = config.bound_entries();
        let mut bindings = current.bindings.clone();
        for (workspace, targets) in &wanted {
            bindings
                .entry(workspace.clone())
                .or_default()
                .extend(targets.iter().map(|(p, t)| (p.clone(), t.clone())));
        }
        // Once the binding is gone, a leftover unsaved copy would look like
        // a fresh clone again. Drop superseded copies before replacement,
        // retaining the committed receipt until the new config is durable.
        let mut unsaved = current.unsaved_bindings.clone();
        for (workspace, provider) in &config.receipts.superseded {
            if let Some(targets) = unsaved.get_mut(workspace) {
                targets.remove(provider);
            }
        }
        unsaved.retain(|_, targets| !targets.is_empty());
        let before = Document {
            bindings,
            unsaved_bindings: unsaved.clone(),
        };
        for (workspace, targets) in &mut unsaved {
            targets.retain(|provider, _| !config.binding_exists(workspace, provider));
        }
        unsaved.retain(|_, targets| !targets.is_empty());
        // An invalid entry stays for its owner to repair while its binding
        // exists, so a purge keeps reporting it.
        let mut bindings = wanted;
        for (workspace, provider) in &config.receipts.invalid {
            let saved = current
                .bindings
                .get(workspace)
                .and_then(|t| t.get(provider));
            if let Some(value) = saved.filter(|_| config.binding_exists(workspace, provider)) {
                bindings
                    .entry(workspace.clone())
                    .or_default()
                    .entry(provider.clone())
                    .or_insert_with(|| value.clone());
            }
        }
        let after = Document {
            bindings,
            unsaved_bindings: unsaved,
        };
        Self {
            current,
            before,
            after,
        }
    }
}

impl Document {
    pub(super) fn with_unsaved(
        &self,
        workspace: &str,
        provider: &str,
        token: &CheckoutToken,
    ) -> Self {
        let mut next = self.clone();
        next.unsaved_bindings
            .entry(workspace.to_owned())
            .or_default()
            .insert(provider.to_owned(), token.as_str().to_owned());
        next
    }

    pub(super) fn serialize(&self) -> Result<Option<String>> {
        if self.bindings.is_empty() && self.unsaved_bindings.is_empty() {
            return Ok(None);
        }
        let document =
            serde_saphyr::to_string(self).context("failed to serialize checkout receipts")?;
        ensure!(
            document.len() <= MAX_BYTES,
            "could not record the checkout receipt: {RECEIPTS_FILENAME} would exceed 1 MiB"
        );
        Ok(Some(document))
    }
}

impl Config {
    /// Attach saved receipts to the bindings they name. A receipt whose
    /// binding no longer exists grants nothing and the next save drops it.
    pub(super) fn attach_receipts(&mut self, document: Result<Document, String>) {
        let document = match document {
            Ok(document) => document,
            Err(reason) => {
                self.receipts.unreadable = Some(reason);
                return;
            }
        };
        // A plain delete may have removed a binding while this file was
        // unreadable. An interrupted promotion's unsaved copy must never
        // become a fresh receipt, even after the orphaned binding is pruned.
        let committed: BTreeSet<_> = document
            .bindings
            .values()
            .flat_map(BTreeMap::values)
            .collect();
        for (workspace, targets) in document.unsaved_bindings {
            for (provider, value) in targets {
                if self.binding_exists(&workspace, &provider) || committed.contains(&value) {
                    self.receipts
                        .superseded
                        .insert((workspace.clone(), provider));
                    continue;
                }
                if let Ok(token) = CheckoutToken::from_receipt(value) {
                    self.receipts
                        .unsaved
                        .entry(workspace.clone())
                        .or_default()
                        .insert(provider, token);
                }
            }
        }
        for (workspace, targets) in document.bindings {
            for (provider, value) in targets {
                let Some(target) = self
                    .workspaces
                    .get_mut(&workspace)
                    .and_then(|binding| binding.targets.get_mut(&provider))
                else {
                    continue;
                };
                match CheckoutToken::from_receipt(value) {
                    Ok(token) => target.checkout_token = Some(token),
                    Err(_) => {
                        self.receipts.invalid.insert((workspace.clone(), provider));
                    }
                }
            }
        }
    }

    /// The receipt a fresh clone published for a binding not saved yet.
    pub(crate) fn unsaved_receipt(
        &self,
        workspace: &str,
        provider: &str,
    ) -> Option<&CheckoutToken> {
        self.receipts.unsaved.get(workspace)?.get(provider)
    }

    /// Why a binding without a receipt may have lost the one it had.
    pub(crate) fn receipt_problem(
        &self,
        workspace: &str,
        provider: &str,
    ) -> Option<ReceiptProblem> {
        if let Some(reason) = &self.receipts.unreadable {
            return Some(ReceiptProblem::Unreadable(reason.clone()));
        }
        self.receipts
            .invalid
            .contains(&(workspace.to_owned(), provider.to_owned()))
            .then_some(ReceiptProblem::Invalid)
    }

    fn binding_exists(&self, workspace: &str, provider: &str) -> bool {
        self.workspaces
            .get(workspace)
            .is_some_and(|binding| binding.targets.contains_key(provider))
    }

    fn bound_entries(&self) -> Entries {
        self.workspaces
            .iter()
            .filter_map(|(workspace, binding)| {
                let targets = binding
                    .targets
                    .iter()
                    .filter_map(|(provider, target)| {
                        target
                            .checkout_token
                            .as_ref()
                            .map(|token| (provider.clone(), token.as_str().to_owned()))
                    })
                    .collect::<BTreeMap<_, _>>();
                (!targets.is_empty()).then(|| (workspace.clone(), targets))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use anyhow::{Context, Result};

    use super::ReceiptProblem;
    use crate::config::{CheckoutToken, Store, TempDir};

    const CONFIG: &str = "providers:\n  remote:\n    type: ssh\n    host: alias\nworkspaces:\n  demo:\n    targets:\n      remote:\n        source: 'git@example.invalid:org/demo.git'\n";

    fn token(store: &Store) -> Result<Option<String>> {
        Ok(store
            .load()?
            .workspaces
            .get("demo")
            .and_then(|w| w.targets.get("remote"))
            .context("missing binding")?
            .checkout_token
            .as_ref()
            .map(|token| token.as_str().to_owned()))
    }

    #[test]
    fn an_oversized_addition_preserves_existing_receipts() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let receipts = super::path(&path);
        let value = "0123456789abcdef0123456789abcdef";
        let mut document = format!("bindings:\n  demo:\n    remote: {value}\nunsavedBindings:\n");
        let limit = super::MAX_BYTES;
        let mut index = 0;
        loop {
            let row = format!("  workspace{index}:\n    remote: {value}\n");
            if document.len() + row.len() > limit {
                break;
            }
            document.push_str(&row);
            index += 1;
        }
        fs::write(&receipts, &document)?;
        assert_eq!(token(&store)?.as_deref(), Some(value));
        let receipt = CheckoutToken::from_receipt(value.to_owned())?;
        let error = store
            .record_unsaved_receipt("one-more-workspace", "remote", &receipt)
            .err()
            .context("receipt document would exceed the read limit")?;
        assert!(error.to_string().contains("1 MiB"), "{error}");
        assert_eq!(fs::read_to_string(&receipts)?, document);
        assert_eq!(token(&store)?.as_deref(), Some(value));
        Ok(())
    }

    #[test]
    fn receipts_stay_out_of_the_strict_configuration() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let value = "0123456789abcdef0123456789abcdef";
        store.commit(|config| {
            config
                .workspaces
                .get_mut("demo")
                .and_then(|w| w.targets.get_mut("remote"))
                .context("missing binding")?
                .checkout_token = Some(CheckoutToken::from_receipt(value.to_owned())?);
            Ok(())
        })?;
        let receipts = super::path(&path);
        assert!(!fs::read_to_string(&path)?.contains(value));
        assert!(fs::read_to_string(&receipts)?.contains(value));
        assert_eq!(fs::metadata(&receipts)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(token(&store)?.as_deref(), Some(value));
        store.commit(|config| {
            config.workspaces.clear();
            Ok(())
        })?;
        assert!(!receipts.exists());
        Ok(())
    }

    #[test]
    fn a_damaged_receipt_affects_only_purge_and_is_never_quoted() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let receipts = super::path(&path);
        let sentinel = "fedcba9876543210fedcba9876543210";
        for (document, problem) in [
            (
                format!("bindings:\n  demo:\n    remote: [{sentinel}\n"),
                "not a valid receipts document",
            ),
            (
                format!("bindings:\n  demo:\n    remote: {sentinel}x\n"),
                "not a valid receipt",
            ),
        ] {
            fs::write(&receipts, &document)?;
            let config = store.load()?;
            let reported = config
                .receipt_problem("demo", "remote")
                .context("missing receipt problem")?
                .to_string();
            assert!(reported.contains(problem), "{reported}");
            assert!(!format!("{reported} {config:?}").contains(sentinel));
            // A save leaves a damaged file or entry for its owner to restore,
            // and a purge keeps reporting it.
            store.commit(|config| {
                config.default_provider = Some("remote".into());
                Ok(())
            })?;
            assert_eq!(fs::read_to_string(&receipts)?, document);
            assert!(
                store
                    .load()?
                    .receipt_problem("demo", "remote")
                    .is_some_and(|reported| reported.to_string().contains(problem))
            );
            store.commit(|config| {
                config.default_provider = None;
                Ok(())
            })?;
        }
        assert_eq!(
            store.load()?.receipt_problem("demo", "other"),
            None::<ReceiptProblem>
        );
        Ok(())
    }

    #[test]
    fn receipts_unreadable_at_load_are_never_reconciled() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        let leaf = crate::naming::hashed_checkout_leaf("demo", "remote")?;
        fs::write(
            &path,
            format!(
                "{CONFIG}        purgePending: true\ntargetOptions:\n  demo:\n    remote:\n      checkout: {leaf}\n"
            ),
        )?;
        let store = Store::new(path.clone());
        let receipts = super::path(&path);
        let document = "bindings:\n  demo:\n    remote: 0123456789abcdef0123456789abcdef\n  gone:\n    remote: 00112233445566778899aabbccddeeff\n";
        let aside = temp.path().join("aside");
        fs::write(&aside, document)?;
        // The first read fails; the read while saving succeeds.
        fs::create_dir(&receipts)?;
        store.commit(|config| {
            assert!(config.receipt_problem("demo", "remote").is_some());
            fs::remove_dir(&receipts)?;
            fs::rename(&aside, &receipts)?;
            config.default_provider = Some("remote".into());
            Ok(())
        })?;
        assert_eq!(fs::read_to_string(&receipts)?, document);
        assert!(token(&store)?.is_some());
        Ok(())
    }

    #[test]
    fn removing_a_saved_binding_discards_its_saved_and_unsaved_receipts() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let receipts = super::path(&path);
        let value = "0123456789abcdef0123456789abcdef";
        // A promotion interrupted after the binding was saved with its receipt.
        fs::write(
            &receipts,
            format!(
                "bindings:\n  demo:\n    remote: {value}\nunsavedBindings:\n  demo:\n    remote: {value}\n"
            ),
        )?;
        store.commit_removal("demo", "remote", None)?;
        assert!(!receipts.exists());
        // A new binding of the same name never inherits it.
        assert!(store.load()?.unsaved_receipt("demo", "remote").is_none());
        Ok(())
    }

    #[test]
    fn failed_cleanup_cannot_revive_an_interrupted_promotion() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let receipts = super::path(&path);
        let entry = "\n  demo:\n    remote: 0123456789abcdef0123456789abcdef\n";
        fs::write(
            &receipts,
            format!("bindings:{entry}unsavedBindings:{entry}"),
        )?;
        let mut config = store.load()?;
        config.workspaces.clear();
        // Stop at the durable state left if the final receipt cleanup failed.
        let current = super::read(&receipts).map_err(anyhow::Error::msg)?;
        let before = super::Update::new(&config, current).before;
        fs::write(
            &receipts,
            before.serialize()?.context("lost committed receipt")?,
        )?;
        assert!(token(&store)?.is_some());
        fs::write(
            &path,
            "providers:\n  remote:\n    type: ssh\n    host: alias\n",
        )?;
        store.commit(|config| {
            config.default_provider = Some("remote".into());
            Ok(())
        })?;
        assert!(store.load()?.unsaved_receipt("demo", "remote").is_none());
        fs::write(&path, CONFIG)?;
        assert!(token(&store)?.is_none());
        Ok(())
    }

    #[test]
    fn an_unsaved_binding_keeps_its_receipt_until_it_is_saved() -> Result<()> {
        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        fs::write(&path, CONFIG)?;
        let store = Store::new(path.clone());
        let value = "00112233445566778899aabbccddeeff";
        let receipt = CheckoutToken::from_receipt(value.to_owned())?;
        store.record_unsaved_receipt("fresh", "remote", &receipt)?;
        // Unrelated saves keep it.
        store.commit(|config| {
            config.default_provider = Some("remote".into());
            Ok(())
        })?;
        let config = store.load()?;
        assert_eq!(
            config
                .unsaved_receipt("fresh", "remote")
                .map(CheckoutToken::as_str),
            Some(value)
        );
        // Saving the binding with its receipt promotes it.
        store.commit(|config| {
            let mut target = config
                .workspaces
                .get("demo")
                .and_then(|w| w.targets.get("remote"))
                .context("missing binding")?
                .clone();
            target.checkout_token = Some(receipt.clone());
            config
                .workspaces
                .entry("fresh".into())
                .or_default()
                .targets
                .insert("remote".into(), target);
            Ok(())
        })?;
        let saved = fs::read_to_string(super::path(&path))?;
        assert_eq!(saved.matches(value).count(), 1, "{saved}");
        assert!(!saved.contains("unsavedBindings"), "{saved}");
        Ok(())
    }
}
