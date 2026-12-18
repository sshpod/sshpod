//! Pin the destination directory and serialize updates across file replacements.

use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, FileType, FlockOperation, Mode, OFlags, Stat, fchmod, flock, fstat, mkdirat, open,
        openat, renameat, stat, statat, unlinkat,
    },
    io::Errno,
};

use super::MAX_BYTES;

const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

pub(super) fn update(
    path: &Path,
    home: Option<&Path>,
    create: bool,
    edit: impl FnOnce(&str) -> Result<Option<Vec<u8>>>,
) -> Result<bool> {
    let Some((dir, name)) = open_protected(path, home, create)? else {
        return Ok(false);
    };

    // Lock the directory inode for the whole transaction. Locking the file
    // being replaced would let another writer lock the new inode early.
    loop {
        match flock(&dir, FlockOperation::LockExclusive) {
            Err(Errno::INTR) => {}
            result => break result.context("lock managed SSH config directory")?,
        }
    }

    let (original, observed) =
        match openat(&dir, name, READ_FLAGS | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(fd) => {
                let observed = fstat(&fd)?;
                require_regular(&observed)?;
                (read_bounded(fd)?, Some(observed))
            }
            Err(Errno::NOENT) if !create => return Ok(false),
            Err(Errno::NOENT) => (String::new(), None),
            Err(error) => {
                return Err(error).context("open managed SSH config without following symlinks");
            }
        };
    let Some(updated) = edit(&original)? else {
        return Ok(false);
    };
    ensure!(
        updated.len() <= MAX_BYTES,
        "managed SSH config would exceed 1 MiB"
    );
    if updated == original.as_bytes() {
        return Ok(false);
    }
    persist(&dir, name, observed.as_ref(), &updated)?;
    Ok(true)
}

fn open_parent(path: &Path, create: bool) -> Result<Option<OwnedFd>> {
    let mut dir = open("/", DIRECTORY_FLAGS, Mode::empty())?;
    let mut walked = PathBuf::from("/");
    let mut components = path.components().peekable();
    let mut inside_ssh = false;
    while let Some(part) = components.next() {
        let name = match part {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => name,
            Component::ParentDir => OsStr::new(".."),
            Component::Prefix(_) => anyhow::bail!("expected an absolute Unix path"),
        };
        walked.push(name);
        inside_ssh |= name.eq_ignore_ascii_case(".ssh");
        // Platform-owned aliases such as macOS /var can occur on the way
        // to HOME. The final parent, .ssh, and all its descendants must
        // be real directories. Newly created components always use NOFOLLOW.
        let mut flags = DIRECTORY_FLAGS;
        if inside_ssh || components.peek().is_none() {
            flags |= OFlags::NOFOLLOW;
        }
        let next = match openat(&dir, name, flags, Mode::empty()) {
            Err(Errno::NOENT) if create && name != ".." => {
                let created = match mkdirat(&dir, name, Mode::RWXU) {
                    Ok(()) => true,
                    Err(Errno::EXIST) => false,
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("create parent directory {}", walked.display())
                        });
                    }
                };
                let next = openat(
                    &dir,
                    name,
                    DIRECTORY_FLAGS | OFlags::NOFOLLOW,
                    Mode::empty(),
                );
                if created && let Ok(fd) = &next {
                    fchmod(fd, Mode::RWXU)
                        .with_context(|| format!("secure parent directory {}", walked.display()))?;
                }
                next
            }
            Err(Errno::NOENT) if !create => return Ok(None),
            result => result,
        };
        dir = next.with_context(|| {
            format!(
                "open parent directory {}; use real directories for .ssh and the immediate parent",
                walked.display()
            )
        })?;
    }
    Ok(Some(dir))
}

fn protect_config_name(parent: &Path, name: &OsStr) -> Result<()> {
    if name.eq_ignore_ascii_case("config") {
        ensure!(
            !parent
                .file_name()
                .is_some_and(|part| part.eq_ignore_ascii_case(".ssh")),
            "choose a separate managed SSH config file; ~/.ssh/config is read-only to sshpod"
        );
    }
    Ok(())
}

fn protect_user_config(dir: &OwnedFd, name: &OsStr, home: Option<&Path>) -> Result<()> {
    if name.eq_ignore_ascii_case("config")
        && let Some(home) = home
    {
        match stat(home.join(".ssh")) {
            Ok(ssh) => ensure!(
                !same_file(&fstat(dir)?, &ssh),
                "choose a separate managed SSH config file; ~/.ssh/config is read-only to sshpod"
            ),
            Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(error) => {
                return Err(error).context("identify the directory containing ~/.ssh/config");
            }
        }
    }
    Ok(())
}

fn same_file(first: &Stat, second: &Stat) -> bool {
    (first.st_dev, first.st_ino) == (second.st_dev, second.st_ino)
}

fn require_regular(stat: &Stat) -> Result<()> {
    ensure!(
        FileType::from_raw_mode(stat.st_mode).is_file(),
        "managed SSH config must be a regular file; directories and symlinks are refused"
    );
    Ok(())
}

fn read_bounded(fd: OwnedFd) -> Result<String> {
    let mut contents = Vec::new();
    File::from(fd)
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut contents)
        .context("read SSH config")?;
    ensure!(contents.len() <= MAX_BYTES, "SSH config exceeds 1 MiB");
    String::from_utf8(contents).context("SSH config must be UTF-8")
}

pub(super) fn read_user_config(path: &Path) -> Result<String> {
    // A user may link their main config to their dotfiles. This read is
    // advisory only and will never wait on a special file like a FIFO.
    let fd = open(path, READ_FLAGS, Mode::empty())?;
    require_regular(&fstat(&fd)?)?;
    read_bounded(fd)
}

/// Open the directory of a managed file after the checks on its name and
/// on the user's own configuration. `None` when the directory is missing
/// and may not be created.
fn open_protected<'a>(
    path: &'a Path,
    home: Option<&Path>,
    create: bool,
) -> Result<Option<(OwnedFd, &'a OsStr)>> {
    let parent = path
        .parent()
        .context("managed SSH config path has no parent")?;
    let name = path
        .file_name()
        .context("managed SSH config path has no filename")?;
    protect_config_name(parent, name)?;
    let Some(directory) = open_parent(parent, create)? else {
        return Ok(None);
    };
    protect_user_config(&directory, name, home)?;
    Ok(Some((directory, name)))
}

pub(super) fn read_managed(path: &Path, home: Option<&Path>) -> Result<Option<String>> {
    let Some((directory, name)) = open_protected(path, home, false)? else {
        return Ok(None);
    };
    let fd = match openat(
        &directory,
        name,
        READ_FLAGS | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => {
            return Err(error).context("open managed SSH config without following symlinks");
        }
    };
    require_regular(&fstat(&fd)?)?;
    read_bounded(fd).map(Some)
}

fn persist(dir: &OwnedFd, name: &OsStr, observed: Option<&Stat>, contents: &[u8]) -> Result<()> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let temp = format!(".sshpod-{:032x}", u128::from_ne_bytes(random));
    let mut file = File::from(
        openat(
            dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )
        .context("create private temporary SSH config")?,
    );
    let mut replace = || -> Result<()> {
        fchmod(&file, Mode::RUSR | Mode::WUSR).context("secure temporary SSH config")?;
        file.write_all(contents)
            .context("write temporary SSH config")?;
        file.flush()?;
        file.sync_all().context("sync temporary SSH config")?;
        verify_target(dir, name, observed)?;
        // renameat never follows the destination. Using the pinned parent
        // prevents a path swap from redirecting the write to another directory.
        renameat(dir, temp.as_str(), dir, name).context("replace managed SSH config atomically")
    };
    let result = replace();
    if let Err(error) = result {
        unlinkat(dir, temp.as_str(), AtFlags::empty())
            .with_context(|| format!("{error:#}; could not remove temporary SSH config"))?;
        return Err(error);
    }
    Ok(())
}

fn verify_target(dir: &OwnedFd, name: &OsStr, observed: Option<&Stat>) -> Result<()> {
    let unchanged = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(current) => {
            require_regular(&current)?;
            observed.is_some_and(|observed| {
                same_file(&current, observed)
                    && current.st_size == observed.st_size
                    && current.st_mtime == observed.st_mtime
                    && current.st_mtime_nsec == observed.st_mtime_nsec
                    && current.st_ctime == observed.st_ctime
                    && current.st_ctime_nsec == observed.st_ctime_nsec
            })
        }
        Err(Errno::NOENT) => observed.is_none(),
        Err(error) => return Err(error).context("recheck managed SSH config before replacing it"),
    };
    ensure!(
        unchanged,
        "managed SSH config changed during the update; retry"
    );
    Ok(())
}
