use std::{
    env,
    ffi::OsString,
    fmt::Display,
    fs::{self, DirBuilder, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use crate::provider::{Executor, Provider};
use anyhow::{Context, Result, anyhow, ensure};

pub(super) fn nonce() -> Result<String> {
    let mut bytes = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:016x}", u64::from_ne_bytes(bytes)))
}

pub(crate) fn valid_hex(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The longest path `bind` accepts: `sun_path` holds the path and its
/// terminating NUL, 108 bytes on Linux and 104 on macOS and the BSDs. Other
/// platforms get the smaller limit, so an overlong path fails here with a
/// clear error rather than as a bind error.
const SOCKET_PATH_MAX: usize = if cfg!(any(target_os = "linux", target_os = "android")) {
    107
} else {
    103
};

pub(super) fn socket_path(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.as_os_str().len() <= SOCKET_PATH_MAX,
        "agent socket path must be absolute and at most {SOCKET_PATH_MAX} bytes"
    );
    Ok(())
}

fn shown(path: &Path) -> impl Display + '_ {
    path.as_os_str().as_encoded_bytes().escape_ascii()
}

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn directory(path: &Path, uid: u32, mode: u32) -> Result<()> {
    let meta = fs::symlink_metadata(path).with_context(|| {
        format!(
            "missing agent runtime directory '{}'; configure a private per-user runtime directory",
            shown(path)
        )
    })?;
    ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o7777 == mode,
        "agent runtime directory '{}' must be a real directory owned by the current user with mode {mode:04o}",
        shown(path)
    );
    Ok(())
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e).with_context(|| format!("cannot inspect '{}'", shown(path))),
    }
}

/// Create a directory with `mode`; false when something already exists there.
fn make_directory(path: &Path, mode: u32) -> Result<bool> {
    match DirBuilder::new().mode(mode).create(path) {
        Ok(()) => {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot create '{}'", shown(path))),
    }
}

/// Restore the mode of an existing generation directory: a process in the
/// container can change it through the mount. The descriptor pins a real
/// directory, so a symlink is refused rather than followed.
fn repair(path: &Path) -> Result<()> {
    use rustix::fs::{Mode, OFlags, fchmod, fstat, open};
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .with_context(|| {
        format!(
            "agent generation directory '{}' must be a real directory",
            shown(path)
        )
    })?;
    ensure!(
        fstat(&fd)?.st_uid == uid(),
        "agent generation directory '{}' must be owned by the current user",
        shown(path)
    );
    fchmod(&fd, Mode::RWXU | Mode::XGRP | Mode::XOTH)
        .with_context(|| format!("cannot restore the mode of '{}'", shown(path)))
}

pub(super) fn runtime() -> Result<PathBuf> {
    runtime_from(env::var_os("XDG_RUNTIME_DIR"))
}

fn runtime_from(value: Option<OsString>) -> Result<PathBuf> {
    let path = value
        .map(PathBuf::from)
        .context("set XDG_RUNTIME_DIR to an existing private per-user runtime directory")?;
    ensure!(
        path.is_absolute(),
        "XDG_RUNTIME_DIR must be an absolute directory"
    );
    directory(&path, uid(), 0o700)?;
    path.canonicalize()
        .context("cannot resolve private XDG_RUNTIME_DIR")
}

fn home() -> Result<PathBuf> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("agent forwarding for automatic restart requires an absolute HOME")?;
    let home = home
        .canonicalize()
        .context("cannot resolve provider HOME")?;
    let meta = fs::metadata(&home)
        .with_context(|| format!("cannot inspect provider HOME '{}'", shown(&home)))?;
    ensure!(
        meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o022 == 0,
        "agent forwarding for automatic restart requires HOME owned by the provider user and writable only by that user"
    );
    Ok(home)
}

fn remote(executor: &Executor, action: &str, name: &str, directory: &str) -> Result<String> {
    let args = [
        "-c",
        include_str!("generation.sh"),
        "sshpod-agent-generation",
        action,
        name,
        directory,
    ]
    .map(str::to_owned);
    String::from_utf8(
        executor
            .run_bytes("/bin/sh", &args)
            .with_context(|| format!("provider agent generation: {action}"))?,
    )
    .context("invalid agent runtime directory")
}

#[cfg(test)]
mod tests;

pub(crate) struct Generation {
    name: String,
    directory: String,
    storage: GenerationStorage,
    relabel: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum GenerationStorage {
    Runtime,
    Persistent,
}

impl GenerationStorage {
    const fn parent(self) -> &'static str {
        match self {
            Self::Runtime => "sshpod-agent",
            Self::Persistent => ".sshpod-agent",
        }
    }

    fn local_root(self) -> Result<PathBuf> {
        match self {
            Self::Runtime => runtime(),
            Self::Persistent => home(),
        }
    }

    const fn remote_action(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Persistent => "home",
        }
    }
}

impl Generation {
    fn checked(name: &str, directory: String) -> Result<Self> {
        ensure!(valid_hex(name), "invalid agent generation name");
        let path = Path::new(&directory);
        let storage =
            if path.ends_with(Path::new(GenerationStorage::Persistent.parent()).join(name)) {
                GenerationStorage::Persistent
            } else {
                GenerationStorage::Runtime
            };
        ensure!(
            path.is_absolute()
                && path
                    .components()
                    .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
                && path.ends_with(Path::new(storage.parent()).join(name)),
            "invalid agent generation directory '{}'",
            shown(path)
        );
        ensure!(
            !directory.contains([',', '"']) && !directory.chars().any(char::is_control),
            "agent runtime path '{}' contains unsupported mount characters",
            shown(path)
        );
        socket_path(&path.join("0000000000000000.sock"))?;
        Ok(Self {
            name: name.to_owned(),
            directory,
            storage,
            relabel: false,
        })
    }

    fn locate(executor: &Executor, name: &str, storage: GenerationStorage) -> Result<Self> {
        ensure!(valid_hex(name), "invalid agent generation label");
        let root = match executor.provider() {
            Provider::Local { .. } => storage.local_root()?,
            Provider::Ssh { .. } => {
                PathBuf::from(remote(executor, storage.remote_action(), name, "")?)
            }
        };
        let directory = root
            .join(storage.parent())
            .join(name)
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("agent runtime path must be UTF-8"))?;
        Self::checked(name, directory)
    }

    /// Choose a new generation. Nothing exists until [`Self::create`], so
    /// the caller can record it first.
    pub(crate) fn new(executor: &Executor, storage: GenerationStorage) -> Result<Self> {
        Self::locate(executor, &nonce()?, storage)
    }

    /// A generation sshpod recorded, at the directory it was created in,
    /// whatever the runtime directory is now.
    pub(crate) fn recorded(name: &str, directory: &str) -> Result<Self> {
        Self::checked(name, directory.to_owned())
    }

    /// A container's generation, verified against its observed bind source
    /// under the current runtime or home directory.
    pub(crate) fn observed(executor: &Executor, name: &str, source: &str) -> Result<Self> {
        let recorded = Self::recorded(name, source).context(
            "cannot verify the container's agent mount; restore its source directory or run sshpod rebuild --forward-agent",
        )?;
        let generation = Self::locate(executor, name, recorded.storage)?;
        ensure!(
            generation.directory == source,
            "the container mounts agent directory '{}', not '{}' under the current provider directory; restore the directory it was created in, or run sshpod rebuild --forward-agent",
            source.escape_debug(),
            shown(generation.path())
        );
        Ok(generation)
    }

    fn check_local_root(&self, root: &Path) -> Result<()> {
        match self.storage {
            GenerationStorage::Runtime => directory(root, uid(), 0o700),
            GenerationStorage::Persistent => {
                ensure!(root == home()?, "agent directory is outside provider HOME");
                Ok(())
            }
        }
    }

    pub(crate) fn create(&mut self, executor: &Executor) -> Result<()> {
        self.relabel = self.make(executor, false)?;
        Ok(())
    }

    /// Recreate a directory a logout or reboot removed, and repair its mode.
    pub(crate) fn ensure(&self, executor: &Executor) -> Result<()> {
        self.make(executor, true).map(drop)
    }

    fn make(&self, executor: &Executor, reuse: bool) -> Result<bool> {
        match executor.provider() {
            Provider::Local { .. } => {
                let path = self.path();
                let (parent, root) = path
                    .parent()
                    .and_then(|parent| Some((parent, parent.parent()?)))
                    .context("missing generation parent")?;
                self.check_local_root(root)?;
                if !make_directory(parent, 0o700)? {
                    directory(parent, uid(), 0o700)?;
                }
                if !make_directory(path, 0o711)? {
                    ensure!(
                        reuse,
                        "cannot create a new agent generation directory '{}': it already exists",
                        shown(path)
                    );
                    repair(path)?;
                }
                Ok(Path::new("/sys/fs/selinux/enforce").exists())
            }
            Provider::Ssh { .. } => Ok(remote(
                executor,
                if reuse { "ensure" } else { "create" },
                &self.name,
                &self.directory,
            )? == "selinux"),
        }
    }

    pub(super) fn prepare(&self, executor: &Executor) -> Result<()> {
        match executor.provider() {
            Provider::Local { .. } => {
                self.ensure(executor)?;
                super::relay::clean_stale(self.path(), "")
            }
            Provider::Ssh { .. } => {
                remote(executor, "prepare", &self.name, &self.directory).map(drop)
            }
        }
    }

    /// Remove the directory and its entries. A runtime directory that is
    /// already gone, with or without this generation, leaves nothing to do.
    pub(crate) fn remove(&self, executor: &Executor) -> Result<()> {
        match executor.provider() {
            Provider::Ssh { .. } => {
                remote(executor, "remove", &self.name, &self.directory).map(drop)
            }
            Provider::Local { .. } => {
                let path = self.path();
                let (parent, root) = path
                    .parent()
                    .and_then(|parent| Some((parent, parent.parent()?)))
                    .context("missing generation parent")?;
                if absent(root)? {
                    return Ok(());
                }
                self.check_local_root(root)?;
                if absent(parent)? {
                    return Ok(());
                }
                directory(parent, uid(), 0o700)?;
                if absent(path)? {
                    return Ok(());
                }
                ensure!(
                    fs::symlink_metadata(path)?.is_dir(),
                    "invalid agent generation directory '{}'",
                    shown(path)
                );
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    // unlink never follows a symlink and refuses directories.
                    fs::remove_file(entry.path()).with_context(|| {
                        format!(
                            "cannot remove agent generation entry '{}'",
                            name.as_encoded_bytes().escape_ascii()
                        )
                    })?;
                }
                fs::remove_dir(path).with_context(|| {
                    let remaining = fs::read_dir(path)
                        .ok()
                        .and_then(|mut entries| entries.next()?.ok())
                        .map(|e| {
                            format!(
                                "; remaining entry '{}'",
                                e.file_name().as_encoded_bytes().escape_ascii()
                            )
                        })
                        .unwrap_or_default();
                    format!("could not remove agent generation directory{remaining}")
                })
            }
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn directory(&self) -> &str {
        &self.directory
    }

    pub(super) fn path(&self) -> &Path {
        Path::new(&self.directory)
    }

    pub(crate) fn relabel(&self) -> bool {
        self.relabel
    }
}
