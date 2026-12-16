//! All cache writes are relative to a pinned, private directory descriptor.

use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};

use anyhow::{Context, Result, ensure};
use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, FileType, Mode, OFlags, Stat, fchmod, fstat, fsync, mkdirat, open, openat,
        readlinkat, renameat, statat, unlinkat,
    },
    io::Errno,
    process::{getegid, geteuid},
};

use crate::config::CompanionConfig;

use super::{BINARY, Release, VERSION, bounded_read};

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);
const BINARY_MODE: Mode = Mode::RUSR.union(Mode::XUSR);
const MAX_SYMLINKS: usize = 16;

pub(super) fn create_cache(root: &Path, target: &str) -> Result<OwnedFd> {
    let mut dir = walk(root, WalkMode::Cache).context("open sshpod-agent client cache root")?;
    for name in ["sshpod", "agent", VERSION, target] {
        dir = open_directory(&dir, name.as_ref(), true).with_context(|| {
            format!("open client cache directory {name} without following symlinks")
        })?;
        let stat = fstat(&dir)?;
        ensure!(
            stat.st_uid == geteuid().as_raw() && Mode::from_raw_mode(stat.st_mode) == Mode::RWXU,
            "sshpod-agent client cache directory {name} must be owned by the current user with mode 0700"
        );
    }
    Ok(dir)
}

pub(super) fn open_release_dir(path: &Path) -> Result<OwnedFd> {
    walk(path, WalkMode::Release).context("open sshpodAgent.releaseDir")
}

#[derive(Clone, Copy)]
enum WalkMode {
    Cache,
    Release,
    LinkTarget,
}

impl WalkMode {
    const fn requires_trust(self) -> bool {
        !matches!(self, Self::Release)
    }
}

fn walk(path: &Path, mode: WalkMode) -> Result<OwnedFd> {
    ensure!(
        CompanionConfig::valid_absolute_path(path),
        "use an absolute directory without control characters or .. components"
    );
    let mut walker = DirectoryWalk::new()?;
    let system_owner = walker.system_owner;
    let overflow_owner = walker.overflow_owner;
    walker.resolve(path, mode, |owner| {
        is_system_owner(owner, system_owner, overflow_owner)
    })?;
    let leaf = walker.dirs.pop().context("directory walk lost its root")?;
    Ok(leaf.fd)
}

struct WalkDirectory {
    fd: OwnedFd,
    trusted: bool,
}

struct DirectoryWalk {
    dirs: Vec<WalkDirectory>,
    system_owner: u32,
    overflow_owner: Option<u32>,
    links: usize,
}

impl DirectoryWalk {
    fn new() -> Result<Self> {
        let fd = open("/", DIR_FLAGS, Mode::empty())?;
        let stat = fstat(&fd)?;
        // A user namespace can present the filesystem root under a mapped UID
        // and unmapped host-root mounts under the kernel's overflow UID.
        let system_owner = stat.st_uid;
        let overflow_owner = unmapped_overflow_uid();
        Ok(Self {
            dirs: vec![WalkDirectory {
                fd,
                trusted: trusted_directory(&stat, system_owner, overflow_owner),
            }],
            system_owner,
            overflow_owner,
            links: 0,
        })
    }

    fn resolve(
        &mut self,
        path: &Path,
        mode: WalkMode,
        system_link: impl Fn(u32) -> bool + Copy,
    ) -> Result<()> {
        for component in path.components() {
            match component {
                Component::RootDir => self.dirs.truncate(1),
                Component::ParentDir => {
                    self.dirs.truncate(self.dirs.len().saturating_sub(1).max(1));
                }
                Component::Normal(name) => {
                    self.descend(name, mode, system_link).with_context(|| {
                        format!("open directory {}", name.to_string_lossy().escape_debug())
                    })?;
                }
                _ => {}
            }
        }
        if mode.requires_trust() {
            ensure!(
                self.current()?.trusted,
                "unsafe sshpod-agent directory ancestry"
            );
        }
        Ok(())
    }

    fn current(&self) -> Result<&WalkDirectory> {
        self.dirs.last().context("directory walk lost its root")
    }

    fn descend(
        &mut self,
        name: &OsStr,
        mode: WalkMode,
        system_link: impl Fn(u32) -> bool + Copy,
    ) -> Result<()> {
        let parent = self.current()?;
        if mode.requires_trust() {
            ensure!(parent.trusted, "unsafe sshpod-agent directory ancestry");
        }
        match open_directory(&parent.fd, name, matches!(mode, WalkMode::Cache)) {
            Ok(fd) => {
                let trusted = parent.trusted
                    && trusted_directory(&fstat(&fd)?, self.system_owner, self.overflow_owner);
                ensure!(
                    !mode.requires_trust() || trusted,
                    "unsafe sshpod-agent directory ancestry"
                );
                self.dirs.push(WalkDirectory { fd, trusted });
                Ok(())
            }
            Err(Errno::LOOP | Errno::NOTDIR) => {
                let target = read_system_link(parent, name, system_link)?;
                self.links += 1;
                ensure!(
                    self.links <= MAX_SYMLINKS,
                    "too many sshpod-agent directory symlinks"
                );
                // Read one link at a time. Walk relative targets from the
                // pinned parent and absolute targets from the pinned root.
                self.resolve(
                    Path::new(OsStr::from_bytes(target.to_bytes())),
                    WalkMode::LinkTarget,
                    system_link,
                )
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn read_system_link(
    parent: &WalkDirectory,
    name: &OsStr,
    system_link: impl Fn(u32) -> bool,
) -> Result<std::ffi::CString> {
    let before = statat(&parent.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        parent.trusted
            && FileType::from_raw_mode(before.st_mode).is_symlink()
            && system_link(before.st_uid),
        "only system-owned directory symlinks in trusted directories are allowed"
    );
    let target = readlinkat(&parent.fd, name, Vec::new())?;
    let after = statat(&parent.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        (before.st_dev, before.st_ino, before.st_uid) == (after.st_dev, after.st_ino, after.st_uid)
            && FileType::from_raw_mode(after.st_mode).is_symlink(),
        "directory symlink changed during resolution"
    );
    ensure!(
        target.to_str().is_ok_and(|path| !path.is_empty()
            && path.len() <= CompanionConfig::MAX_PATH
            && !path.chars().any(char::is_control)),
        "unsafe system directory symlink target"
    );
    Ok(target)
}

fn is_system_owner(owner: u32, system_owner: u32, overflow_owner: Option<u32>) -> bool {
    let uid = geteuid().as_raw();
    owner == 0
        || (owner == system_owner && (uid == 0 || system_owner != uid))
        || overflow_owner == Some(owner)
}

fn trusted_directory(stat: &Stat, system_owner: u32, overflow_owner: Option<u32>) -> bool {
    let mode = Mode::from_raw_mode(stat.st_mode);
    let uid = geteuid().as_raw();
    let owned_by_user = stat.st_uid == uid;
    let owner_ok = is_system_owner(stat.st_uid, system_owner, overflow_owner) || owned_by_user;
    if !owner_ok {
        return false;
    }
    if mode.contains(Mode::SVTX) {
        return true;
    }
    if mode.contains(Mode::WOTH) {
        return false;
    }
    // Fedora/Ubuntu user-private groups (umask 0002) create ~/.cache and
    // ~/.local/state as 0775 owned by uid:gid; allow group-write only there.
    !mode.contains(Mode::WGRP) || (owned_by_user && stat.st_gid == getegid().as_raw())
}

/// On Linux inside a user namespace whose `uid_map` does not map the kernel
/// `overflowuid`, no process in the namespace can assume that UID, so mounts
/// owned by it (typically unmapped host root) are safe system ancestors.
fn unmapped_overflow_uid() -> Option<u32> {
    let overflow = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok()?;
    let map = std::fs::read_to_string("/proc/self/uid_map").ok()?;
    parse_unmapped_overflow_uid(&overflow, &map)
}

fn parse_unmapped_overflow_uid(overflow: &str, uid_map: &str) -> Option<u32> {
    let overflow = overflow.trim().parse::<u32>().ok()?;
    let overflow_u64 = u64::from(overflow);
    let mut has_mapping = false;
    for line in uid_map.lines() {
        let mut fields = line.split_ascii_whitespace();
        let inside = u64::from(fields.next()?.parse::<u32>().ok()?);
        let _outside = fields.next()?.parse::<u32>().ok()?;
        let count = u64::from(fields.next()?.parse::<u32>().ok()?);
        if fields.next().is_some() {
            return None;
        }
        has_mapping = true;
        if overflow_u64 >= inside && overflow_u64 - inside < count {
            return None;
        }
    }
    has_mapping.then_some(overflow)
}

fn open_directory(dir: &OwnedFd, name: &OsStr, create: bool) -> rustix::io::Result<OwnedFd> {
    match openat(dir, name, DIR_FLAGS, Mode::empty()) {
        Err(Errno::NOENT) if create => {
            match mkdirat(dir, name, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(error),
            }
            openat(dir, name, DIR_FLAGS, Mode::empty())
        }
        result => result,
    }
}

pub(super) fn read_asset(dir: &OwnedFd, name: &str, limit: usize) -> Result<Vec<u8>> {
    let file = openat(dir, name, READ_FLAGS, Mode::empty())?;
    ensure!(
        FileType::from_raw_mode(fstat(&file)?.st_mode).is_file(),
        "release asset must be a regular file"
    );
    bounded_read(File::from(file), limit)
}

fn check_binary(stat: &Stat) -> Result<()> {
    ensure!(
        FileType::from_raw_mode(stat.st_mode).is_file()
            && stat.st_uid == geteuid().as_raw()
            && Mode::from_raw_mode(stat.st_mode) == BINARY_MODE,
        "cached sshpod-agent must be a regular file owned by the current user with mode 0500"
    );
    Ok(())
}

pub(super) fn read_cached(dir: &OwnedFd, release: &Release<'_>) -> Result<Option<Vec<u8>>> {
    let file = match openat(dir, BINARY, READ_FLAGS, Mode::empty()) {
        Ok(file) => file,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => {
            return Err(error).context("open cached sshpod-agent without following symlinks");
        }
    };
    let stat = fstat(&file)?;
    check_binary(&stat)?;
    if u64::try_from(stat.st_size).ok() != Some(release.binary_size as u64) {
        return Ok(None);
    }
    // A corrupt cache file may be arbitrarily large or change after fstat.
    let mut bytes = Vec::with_capacity(release.binary_size + 1);
    File::from(file)
        .take(release.binary_size as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(release.verify_binary(&bytes).is_ok().then_some(bytes))
}

pub(super) fn publish(dir: &OwnedFd, contents: &[u8]) -> Result<()> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let temp = format!(".agent-{:032x}", u128::from_ne_bytes(random));
    let file = File::from(
        openat(
            dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )
        .context("create exclusive sshpod-agent cache file")?,
    );

    let result = replace(dir, &temp, file, contents);
    if let Err(error) = result {
        match unlinkat(dir, temp.as_str(), AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(cleanup) => {
                return Err(error)
                    .context(format!("remove sshpod-agent temporary file ({cleanup})"));
            }
        }
        return Err(error);
    }
    Ok(())
}

fn replace(dir: &OwnedFd, temp: &str, mut file: File, contents: &[u8]) -> Result<()> {
    file.write_all(contents)
        .context("write sshpod-agent cache file")?;
    fchmod(&file, BINARY_MODE).context("set sshpod-agent cache mode 0500")?;
    file.sync_all().context("sync sshpod-agent cache file")?;
    // Close the writer before making the inode executable by another process.
    drop(file);
    match statat(dir, BINARY, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => check_binary(&stat)?,
        Err(Errno::NOENT) => {}
        Err(error) => return Err(error).context("check sshpod-agent cache before publication"),
    }
    // Concurrent writers publish the same verified bytes. renameat replaces
    // the directory entry atomically and never follows the destination.
    renameat(dir, temp, dir, BINARY).context("publish sshpod-agent cache file")?;
    fsync(dir).context("sync sshpod-agent cache directory")
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    use crate::config::TempDir;

    use super::*;

    #[test]
    fn follows_system_links_to_existing_trusted_targets() -> Result<()> {
        let temp = TempDir::new()?;
        let root = temp.path().canonicalize()?;
        let real = root.join("var/home");
        let releases = real.join("releases");
        fs::create_dir_all(&releases)?;
        fs::write(releases.join("SHA256SUMS"), b"fixture")?;
        symlink(&real, root.join("home"))?;
        symlink("../home", root.join("var/run"))?;

        // Treat the fixture link owner's UID as the system owner without
        // requiring chown or changing the trust policy for real directories.
        let link_owner = geteuid().as_raw();
        let system_link = |owner| owner == link_owner;
        let mut walker = DirectoryWalk::new()?;
        walker.resolve(
            &root.join("var/run/releases"),
            WalkMode::Release,
            system_link,
        )?;
        assert_eq!(
            read_asset(&walker.current()?.fd, "SHA256SUMS", 32)?,
            b"fixture"
        );

        let mut walker = DirectoryWalk::new()?;
        walker.resolve(&root.join("home/.cache"), WalkMode::Cache, system_link)?;
        assert!(real.join(".cache").is_dir());
        Ok(())
    }

    #[test]
    fn parses_unmapped_overflow_uid_only_when_absent_from_uid_map() {
        assert_eq!(
            parse_unmapped_overflow_uid("65534\n", "      1000       1000          1\n"),
            Some(65534)
        );
        assert_eq!(
            parse_unmapped_overflow_uid("65534\n", "         0          0 4294967295\n"),
            None
        );
        assert_eq!(
            parse_unmapped_overflow_uid("65534\n", "0 100000 65535\n"),
            None
        );
        assert_eq!(parse_unmapped_overflow_uid("65534\n", ""), None);
        assert_eq!(
            parse_unmapped_overflow_uid("65534\n", "0 100000 65534\n"),
            Some(65534)
        );
    }

    #[test]
    fn rejects_untrusted_links_targets_and_excessive_hops() -> Result<()> {
        let temp = TempDir::new()?;
        let root = temp.path().canonicalize()?;
        let target = root.join("target");
        fs::create_dir(&target)?;
        symlink(&target, root.join("alias"))?;
        let mut walker = DirectoryWalk::new()?;
        assert!(
            walker
                .resolve(&root.join("alias"), WalkMode::Release, |_| false)
                .is_err()
        );
        assert!(!is_system_owner(1000, 65534, None));

        let link_owner = geteuid().as_raw();
        let system_link = |owner| owner == link_owner;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o777))?;
        let mut walker = DirectoryWalk::new()?;
        assert!(
            walker
                .resolve(&root.join("alias"), WalkMode::Release, system_link)
                .is_err()
        );
        symlink("second", root.join("first"))?;
        symlink("first", root.join("second"))?;
        let mut walker = DirectoryWalk::new()?;
        let error = walker
            .resolve(&root.join("first"), WalkMode::Cache, system_link)
            .err()
            .context("cyclic directory links must fail")?;
        assert!(format!("{error:#}").contains("too many sshpod-agent directory symlinks"));
        Ok(())
    }
}
