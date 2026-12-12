//! Advisory locks that let lifecycle operations on different targets overlap.
//!
//! A lifecycle operation holds its target lock exclusively and its provider
//! lock shared for its whole run, and takes the configuration lock only for
//! one brief read or commit. Provider deletion takes the provider lock
//! exclusively, so it fails fast while any target of that provider is busy.
//! Locks are always taken in this order: target, provider, configuration.
//! Nothing takes a target or provider lock while holding the configuration
//! lock, so the order cannot deadlock.
//!
//! The configuration lock is the `config.lock` file earlier releases hold for
//! a whole operation. Mixed versions therefore serialize on it instead of
//! losing each other's writes; earlier releases do not know the target and
//! provider locks and bypass those guards.
//!
//! Lock files are never unlinked. Removing a path that another process holds
//! open and locked would let a third process lock a fresh file at the same
//! path, and both would believe they own the lock.

use std::{
    fmt,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use sha2::{Digest, Sha256};

const LOCK_DIRECTORY: &str = "locks";
const CONFIGURATION_LOCK: &str = "config.lock";
/// Commits are short, so a concurrent commit finishes well within this wait.
/// An earlier release holds the lock for its whole operation instead.
const CONFIGURATION_WAIT: Duration = Duration::from_secs(5);
const FIRST_RETRY: Duration = Duration::from_millis(25);
const LAST_RETRY: Duration = Duration::from_millis(50);
const NOT_A_FILE: &str = "not a regular file; remove it so sshpod can recreate it";

/// A lock that sshpod could not take, or a lock path it refuses to use.
#[derive(Debug)]
pub(crate) enum LockError {
    TargetBusy { workspace: String, provider: String },
    ProviderBusy { provider: String },
    ConfigurationBusy,
    Insecure { path: PathBuf, reason: &'static str },
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetBusy {
                workspace,
                provider,
            } => write!(
                f,
                "workspace {workspace:?} on provider {provider:?} is busy with another sshpod operation"
            ),
            Self::ProviderBusy { provider } => write!(
                f,
                "provider {provider:?} is in use by another sshpod operation"
            ),
            Self::ConfigurationBusy => f.write_str(
                "another sshpod operation holds the configuration lock; retry after it finishes",
            ),
            Self::Insecure { path, reason } => {
                write!(f, "refusing to use lock path {}: {reason}", path.display())
            }
            Self::Io { path, .. } => write!(f, "cannot lock {}", path.display()),
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl LockError {
    /// Whether an operation failed only because the configuration lock stayed
    /// busy, so nothing was written and a retry can succeed.
    pub(crate) fn is_configuration_busy(error: &anyhow::Error) -> bool {
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref(), Some(Self::ConfigurationBusy)))
    }
}

/// Holds an advisory lock until dropped. The OS releases it when the process
/// exits for any reason, so an interrupted operation never leaves it held.
#[derive(Debug)]
#[must_use = "the lock is released when the guard is dropped"]
pub(crate) struct LockGuard {
    _file: File,
}

#[derive(Clone, Copy)]
pub(super) enum Access {
    Exclusive,
    Shared,
}

pub(super) fn target(directory: &Path, workspace: &str, provider: &str) -> Result<LockGuard> {
    let path = lock_directory(directory)?.join(lock_name("target", &[workspace, provider])?);
    try_once(&path, Access::Exclusive)?.ok_or_else(|| {
        LockError::TargetBusy {
            workspace: workspace.to_owned(),
            provider: provider.to_owned(),
        }
        .into()
    })
}

pub(super) fn provider(directory: &Path, provider: &str, access: Access) -> Result<LockGuard> {
    let path = lock_directory(directory)?.join(lock_name("provider", &[provider])?);
    try_once(&path, access)?.ok_or_else(|| {
        LockError::ProviderBusy {
            provider: provider.to_owned(),
        }
        .into()
    })
}

pub(super) fn configuration(directory: &Path) -> Result<LockGuard> {
    configuration_within(directory, CONFIGURATION_WAIT)
}

fn configuration_within(directory: &Path, wait: Duration) -> Result<LockGuard> {
    let path = directory.join(CONFIGURATION_LOCK);
    let file = open(&path)?;
    let deadline = Instant::now() + wait;
    let mut delay = FIRST_RETRY;
    loop {
        if acquire(&file, &path, Access::Exclusive)? {
            return Ok(LockGuard { _file: file });
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(LockError::ConfigurationBusy.into());
        }
        thread::sleep(delay.min(deadline - now));
        delay = (delay + Duration::from_millis(5)).min(LAST_RETRY);
    }
}

fn try_once(path: &Path, access: Access) -> Result<Option<LockGuard>, LockError> {
    let file = open(path)?;
    Ok(acquire(&file, path, access)?.then_some(LockGuard { _file: file }))
}

/// Only contention is retried; every other failure is a real I/O error.
fn acquire(file: &File, path: &Path, access: Access) -> Result<bool, LockError> {
    let attempt = match access {
        Access::Exclusive => file.try_lock(),
        Access::Shared => file.try_lock_shared(),
    };
    match attempt {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(source)) => Err(LockError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// The private lock directory, hardened like the workspace log directory.
/// The configuration directory is private to the user, so the directory
/// cannot be swapped between this check and opening a lock file in it.
fn lock_directory(directory: &Path) -> Result<PathBuf, LockError> {
    let path = directory.join(LOCK_DIRECTORY);
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(source) => return Err(LockError::Io { path, source }),
    }
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(source) => return Err(LockError::Io { path, source }),
    };
    if !metadata.is_dir() {
        return Err(LockError::Insecure {
            path,
            reason: "not a directory; remove it so sshpod can recreate it",
        });
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(LockError::Insecure {
            path,
            reason: "other users have access; restrict it to mode 0700",
        });
    }
    Ok(path)
}

/// Open without following a symlink and refuse anything but a regular file.
fn open(path: &Path) -> Result<File, LockError> {
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(source) => {
            // A directory fails to open for writing; name what is in the way.
            let reason = match fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() => {
                    Some("a symbolic link; remove it so sshpod can recreate it")
                }
                Ok(m) if !m.is_file() => Some(NOT_A_FILE),
                _ => None,
            };
            return Err(match reason {
                Some(reason) => LockError::Insecure {
                    path: path.to_owned(),
                    reason,
                },
                None => LockError::Io {
                    path: path.to_owned(),
                    source,
                },
            });
        }
    };
    let regular = file.metadata().map_err(|source| LockError::Io {
        path: path.to_owned(),
        source,
    })?;
    if !regular.is_file() {
        return Err(LockError::Insecure {
            path: path.to_owned(),
            reason: NOT_A_FILE,
        });
    }
    Ok(file)
}

/// A fixed-length name, so hostile or long names never leave the directory.
fn lock_name(kind: &str, key: &[&str]) -> Result<String> {
    use std::fmt::Write;

    // The JSON array keeps the boundary between the names unambiguous.
    let digest = Sha256::digest(serde_json::to_vec(key)?);
    let mut name = String::with_capacity(kind.len() + 70);
    name.push_str(kind);
    name.push('-');
    for byte in digest {
        write!(name, "{byte:02x}")?;
    }
    name.push_str(".lock");
    Ok(name)
}

#[cfg(test)]
pub(super) mod tests;
