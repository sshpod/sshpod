//! Discover, lock, and atomically update the YAML configuration file.
//! Every write is a short commit: take the configuration lock, load the file
//! fresh, apply one operation's patch, validate, and replace it atomically.

use std::{
    env,
    ffi::OsStr,
    fmt::Write as _,
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use crate::progress::{self, Level};

use super::{
    lock::{self, Access, LockGuard},
    model::{CheckoutToken, Config},
    receipts,
};

const CONFIG_DIRECTORY: &str = "sshpod";
const CONFIG_FILENAME: &str = "config.yaml";

/// Explicit YAML document start written by every sshpod release; the emitter
/// omits it, so keep on-disk configuration shape stable by prefixing it.
const DOCUMENT_START: &str = "---\n";

/// A path-bound facade retained for existing workspace and CLI call sites.
#[derive(Debug)]
pub(crate) struct Store {
    path: PathBuf,
}

impl Store {
    pub(crate) fn discover() -> Result<Self> {
        Ok(Self {
            path: config_path_from(
                env::var_os("XDG_CONFIG_HOME").as_deref(),
                env::var_os("HOME").as_deref(),
            )?,
        })
    }

    #[cfg(test)]
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn directory(&self) -> Result<&Path> {
        let parent = self.path.parent().context("config path has no parent")?;
        let new = !parent.exists();
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create configuration directory {}",
                parent.display()
            )
        })?;
        set_private_directory_permissions(parent, new)?;
        Ok(parent)
    }

    /// Private encryption key for the creation diagnostics attached to containers.
    /// Resume only reads it. Serialize first use so concurrent creates agree.
    pub(crate) fn creation_key(&self, create: bool) -> Result<Option<[u8; 32]>> {
        let path = self.path.with_file_name("creation-details-key");
        if !create {
            return read_creation_key(&path);
        }
        if let Some(key) = read_creation_key(&path)? {
            return Ok(Some(key));
        }
        let _lock = lock::configuration(self.directory()?)?;
        if let Some(key) = read_creation_key(&path)? {
            return Ok(Some(key));
        }
        let mut key = [0; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut key)?;
        let mut contents = String::with_capacity(64);
        for byte in key {
            write!(contents, "{byte:02x}")?;
        }
        write_private(&path, &contents)?;
        Ok(Some(key))
    }

    /// Exclude every other operation on one workspace target; fails fast.
    pub(crate) fn lock_target(&self, workspace: &str, provider: &str) -> Result<LockGuard> {
        lock::target(self.directory()?, workspace, provider)
    }

    /// Keep a provider registered while one of its targets is in use.
    pub(crate) fn lock_provider_shared(&self, provider: &str) -> Result<LockGuard> {
        lock::provider(self.directory()?, provider, Access::Shared)
    }

    /// Exclude every operation on a provider's targets; fails fast.
    pub(crate) fn lock_provider_exclusive(&self, provider: &str) -> Result<LockGuard> {
        lock::provider(self.directory()?, provider, Access::Exclusive)
    }

    /// Read the configuration without a lock. Saves replace the file
    /// atomically, so this always sees one complete commit.
    pub(crate) fn load(&self) -> Result<Config> {
        Config::load_from(&self.path)
    }

    /// Read the configuration after any in-flight commit finishes.
    pub(crate) fn load_locked(&self) -> Result<Config> {
        let _lock = lock::configuration(self.directory()?)?;
        self.load()
    }

    /// A visible change from a prior invocation may have survived a failed
    /// directory sync. Establish durability before relying on it for removal.
    pub(crate) fn sync_directory(&self) -> Result<()> {
        sync_parent(&self.path).context("could not sync the configuration directory")
    }

    /// The only production write path. The configuration lock is held only
    /// while the fresh file is patched and replaced, never across prompts,
    /// Git, builds, hooks, or runtime commands.
    pub(crate) fn commit<T>(&self, change: impl FnOnce(&mut Config) -> Result<T>) -> Result<T> {
        self.commit_with(change, Self::save)
    }

    pub(super) fn commit_with<T>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<T>,
        save: impl FnOnce(&Self, &Config) -> Result<()>,
    ) -> Result<T> {
        let _lock = lock::configuration(self.directory()?)?;
        let mut config = self.load()?;
        let before = config.clone();
        let value = change(&mut config)?;
        if config != before {
            save(self, &config)?;
        }
        Ok(value)
    }

    pub(super) fn save(&self, config: &Config) -> Result<()> {
        // Callers may roll back on error. Once the rename succeeds the new
        // configuration is visible, even if sync or receipt cleanup failed.
        match config.save_to(&self.path) {
            Err(error) if error.is::<UnsyncedSaveError>() || error.is::<ReceiptCleanupError>() => {
                progress::emit(Level::Warn, format_args!("{error:#}"));
                Ok(())
            }
            result => result,
        }
    }

    /// Keep a fresh clone's receipt for retries before the first binding
    /// save starts. Leave a damaged receipts file untouched; the clone
    /// simply earns no purge authority.
    pub(crate) fn record_unsaved_receipt(
        &self,
        workspace: &str,
        provider: &str,
        token: &CheckoutToken,
    ) -> Result<()> {
        let _lock = lock::configuration(self.directory()?)?;
        let path = receipts::path(&self.path);
        let Ok(current) = receipts::read(&path) else {
            return Ok(());
        };
        save_receipts(
            &path,
            &current,
            &current.with_unsaved(workspace, provider, token),
        )
    }
}

/// The configuration was saved, but receipts it no longer needs could not be
/// dropped from the private receipts file. The next save retries; a leftover
/// receipt names no saved binding and grants nothing.
#[derive(Debug)]
pub(crate) struct ReceiptCleanupError(anyhow::Error);

impl std::fmt::Display for ReceiptCleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("saved the configuration, but could not drop unused checkout receipts; the next configuration change retries")
    }
}

impl std::error::Error for ReceiptCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let source: &(dyn std::error::Error + 'static) = self.0.as_ref();
        Some(source)
    }
}

/// The configuration file was replaced, so the change is already visible,
/// but syncing its directory failed and a crash could still undo it. The
/// operation it recorded is done; repeating the command as typed could
/// select a different target.
#[derive(Debug)]
pub(crate) struct UnsyncedSaveError(std::io::Error);

impl std::fmt::Display for UnsyncedSaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("saved the configuration, but could not sync its directory, so a crash could undo the change")
    }
}

impl std::error::Error for UnsyncedSaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl Config {
    /// Load configuration from the XDG path without creating it.
    pub(crate) fn load() -> Result<Self> {
        Store::discover()?.load()
    }

    /// Load configuration from an explicit path without creating it.
    pub(super) fn load_from(path: &Path) -> Result<Self> {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        // serde-saphyr rejects duplicate mapping keys by default, so a
        // conflicting provider or workspace entry fails the load outright
        // instead of silently keeping one occurrence.
        //
        // Configuration values are strings; strict booleans keep YAML 1.1
        // spellings such as `host: no` from being coerced to false and
        // rejected as a type error. The serializer quotes such values, so
        // files written by sshpod always round-trip.
        let mut config = serde_saphyr::from_str_with_options::<Self>(
            &contents,
            serde_saphyr::options! {
                strict_booleans: true,
                // Source excerpts would undo approval-entry redaction.
                with_snippet: false,
            },
        )
        .with_context(|| format!("failed to parse sshpod config {}", path.display()))?;
        config.apply_target_options();
        config.attach_receipts(receipts::read(&receipts::path(path)));
        config
            .validate()
            .with_context(|| format!("invalid sshpod config {}", path.display()))?;
        Ok(config)
    }

    /// Validate and atomically save configuration to an explicit path.
    pub(super) fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()
            .with_context(|| format!("invalid sshpod config {}", path.display()))?;
        let parent = path
            .parent()
            .with_context(|| format!("configuration path {} has no parent", path.display()))?;
        let create_directory = !parent.exists();
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create configuration directory {}",
                parent.display()
            )
        })?;
        set_private_directory_permissions(parent, create_directory)?;

        // The document-start marker is written manually, so suppress the
        // saphyr `%YAML 1.2` directive to keep on-disk shape stable.
        let body = serde_saphyr::to_string_with_options(
            &self.with_target_options(),
            serde_saphyr::ser_options! {
                no_lang_directive: true,
            },
        )
        .with_context(|| format!("failed to serialize sshpod config {}", path.display()))?;
        let mut contents = String::with_capacity(DOCUMENT_START.len() + body.len());
        contents.push_str(DOCUMENT_START);
        contents.push_str(&body);
        // A receipt is saved before the binding that names it and dropped only
        // after that binding is gone, so a pending purge never loses its
        // receipt. A crash in between leaves a receipt without a binding; it
        // is ignored on load and dropped by the next save. A damaged file is
        // left for its owner to restore; only a purge reports it. Receipts
        // that could not be read when this configuration was loaded were
        // never attached, so reconciling now would drop valid ones.
        let receipts = receipts::path(path);
        let current = match receipts::read(&receipts) {
            Ok(current) if self.receipts.readable() => current,
            _ => return save_configuration(path, &contents),
        };
        let update = receipts::Update::new(self, current);
        save_receipts(&receipts, &update.current, &update.before)?;
        save_configuration(path, &contents)?;
        save_receipts(&receipts, &update.before, &update.after)
            .map_err(|error| ReceiptCleanupError(error).into())
    }
}

fn read_creation_key(path: &Path) -> Result<Option<[u8; 32]>> {
    use rustix::fs::{FileType, Mode, OFlags, fstat, open};

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW;
    let file = match open(path, flags, Mode::empty()).map_err(std::io::Error::from) {
        Ok(fd) => fs::File::from(fd),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open private creation details key"),
    };
    let stat = fstat(&file)?;
    ensure!(
        FileType::from_raw_mode(stat.st_mode).is_file()
            && !Mode::from_raw_mode(stat.st_mode).intersects(Mode::RWXG | Mode::RWXO),
        "creation details key must be a private regular file"
    );
    let mut contents = Vec::new();
    file.take(65).read_to_end(&mut contents)?;
    ensure!(contents.len() == 64, "invalid creation details key length");
    let mut key = [0; 32];
    for (byte, hex) in key.iter_mut().zip(contents.as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(hex)?, 16)
            .map_err(|_| anyhow::anyhow!("invalid creation details key"))?;
    }
    Ok(Some(key))
}

/// Replace the configuration file. A failure once the new file is in place
/// is an [`UnsyncedSaveError`], since the change is already visible.
fn save_configuration(path: &Path, contents: &str) -> Result<()> {
    replace_private(path, contents)?;
    sync_parent(path).map_err(|error| UnsyncedSaveError(error).into())
}

fn save_receipts(
    path: &Path,
    current: &receipts::Document,
    next: &receipts::Document,
) -> Result<()> {
    if current == next {
        return Ok(());
    }
    match next.serialize()? {
        Some(document) => write_private(path, &document),
        None => fs::remove_file(path)
            .and_then(|()| sync_parent(path))
            .with_context(|| format!("failed to remove {}", path.display())),
    }
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::File::open(parent)?.sync_all()
}

/// Durably replace `path` with a private file.
fn write_private(path: &Path, contents: &str) -> Result<()> {
    replace_private(path, contents)?;
    sync_parent(path).with_context(|| format!("failed to save {}", path.display()))
}

/// Replace `path` with a private file whose contents are synced. The
/// directory entry is synced separately.
fn replace_private(path: &Path, contents: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("configuration path {} has no parent", path.display()))?;
    // Exclusive creation prevents a stale file or symlink from redirecting
    // the write. Sibling files keep the final rename on one filesystem.
    for attempt in 0..128 {
        let temporary = path.with_extension(format!("tmp.{}.{attempt}", std::process::id()));
        let mut file = match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("create private temporary configuration"),
        };
        let result = file
            .write_all(contents.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, path));
        if result.is_err() {
            // Best effort cleanup; preserve the original save failure.
            let _cleanup = fs::remove_file(&temporary);
        }
        return result.with_context(|| format!("failed to save {}", path.display()));
    }
    bail!(
        "cannot allocate a temporary configuration file in {}",
        parent.display()
    )
}

pub(super) fn config_path_from(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf> {
    if let Some(xdg) = xdg_config_home {
        let xdg = Path::new(xdg);
        if !xdg.as_os_str().is_empty() && xdg.is_absolute() {
            return Ok(xdg.join(CONFIG_DIRECTORY).join(CONFIG_FILENAME));
        }
    }
    let home = home
        .context("cannot locate sshpod configuration: set HOME or an absolute XDG_CONFIG_HOME")?;
    ensure!(
        !home.is_empty(),
        "cannot locate sshpod configuration: HOME is empty"
    );
    Ok(PathBuf::from(home)
        .join(".config")
        .join(CONFIG_DIRECTORY)
        .join(CONFIG_FILENAME))
}

#[cfg(unix)]
fn set_private_directory_permissions(path: &Path, newly_created: bool) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if newly_created {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).with_context(|| {
            format!(
                "failed to secure configuration directory {}",
                path.display()
            )
        })?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_private_directory_permissions(_path: &Path, _newly_created: bool) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::config::TempDir;

    #[test]
    fn creation_details_key_requires_a_private_regular_file() -> Result<()> {
        let directory = TempDir::new()?;
        let store = Store::new(directory.path().join("config.yaml"));
        let path = directory.path().join("creation-details-key");
        assert_eq!(store.creation_key(false)?, None);
        let key = store.creation_key(true)?;
        assert_eq!(store.creation_key(false)?, key);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        assert!(store.creation_key(false).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o604))?;
        assert!(store.creation_key(false).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let alias = directory.path().join("key-alias");
        symlink(&path, &alias)?;
        assert!(read_creation_key(&alias).is_err());
        Ok(())
    }
}
