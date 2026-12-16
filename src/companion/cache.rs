//! Acquire a verified client copy from the configured release source.

mod filesystem;

use std::{
    env,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use rustix::fd::OwnedFd;

use crate::config::CompanionConfig;

use super::{
    BINARY, CompanionError,
    release::{ARCHIVE_LIMIT, Arch, DEFAULT_BASE_URL, Release, SUMS, SUMS_LIMIT, VERSION},
};

pub(crate) struct ClientBinary<'a> {
    pub(super) path: PathBuf,
    pub(super) release: Release<'a>,
    pub(super) bytes: Vec<u8>,
}

pub(crate) fn acquire(
    config: &CompanionConfig,
    arch: Arch,
) -> Result<ClientBinary<'static>, CompanionError> {
    let acquire = || {
        let root = env::var_os("XDG_CACHE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".cache"))
            })
            .context("set XDG_CACHE_HOME or HOME to an absolute directory")?;
        #[cfg(test)]
        if let Some(fixture) = SESSION_FIXTURE.get() {
            return acquire_at(config, &root, fixture.release());
        }
        acquire_at(config, &root, arch.release())
    };
    acquire().map_err(CompanionError::during("acquire the client sshpod-agent"))
}

pub(super) fn acquire_at<'a>(
    config: &CompanionConfig,
    root: &Path,
    release: Release<'a>,
) -> Result<ClientBinary<'a>> {
    config.validate()?;
    let dir = filesystem::create_cache(root, release.target)?;
    let path = root
        .join("sshpod")
        .join("agent")
        .join(VERSION)
        .join(release.target)
        .join(BINARY);
    let bytes = if let Some(bytes) = filesystem::read_cached(&dir, &release)? {
        bytes
    } else {
        let source = if let Some(path) = &config.release_dir {
            ReleaseSource::Directory(filesystem::open_release_dir(path)?)
        } else {
            ReleaseSource::Https(
                config
                    .release_base_url
                    .as_deref()
                    .unwrap_or(DEFAULT_BASE_URL),
            )
        };
        let sums = source.read(SUMS, SUMS_LIMIT)?;
        release.verify_sums(&sums)?;
        let archive = source.read(release.archive, ARCHIVE_LIMIT)?;
        let bytes = release.extract(&archive)?;
        filesystem::publish(&dir, &bytes)?;
        bytes
    };
    Ok(ClientBinary {
        path,
        release,
        bytes,
    })
}

enum ReleaseSource<'a> {
    Directory(OwnedFd),
    Https(&'a str),
}

impl ReleaseSource<'_> {
    fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>> {
        match self {
            Self::Directory(dir) => filesystem::read_asset(dir, name, limit),
            Self::Https(base) => download(base, name, limit),
        }
        .with_context(|| format!("read pinned sshpod-agent release asset {name}"))
    }
}

fn download(base: &str, name: &str, limit: usize) -> Result<Vec<u8>> {
    let url = format!("{}/{VERSION}/{name}", base.trim_end_matches('/'));
    let mut child = Command::new("curl")
        // Disable user curlrc so it cannot add arguments or change protocols.
        .args([
            "-q",
            "-fsSL",
            "--globoff",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "--max-filesize",
        ])
        .arg(limit.to_string())
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start curl to download sshpod-agent; ensure curl is installed")?;
    let read = child
        .stdout
        .take()
        .context("missing curl stdout")
        .and_then(|stdout| bounded_read(stdout, limit));
    if read.is_err() {
        // The pipe is already closed. Reap even if curl has exited or raced
        // with cancellation.
        let _already_exited = child.kill();
    }
    let status = child.wait().context("wait for the sshpod-agent download")?;
    let bytes = read?;
    ensure!(
        status.success(),
        "curl could not download sshpod-agent ({status})"
    );
    Ok(bytes)
}

fn bounded_read(input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "sshpod-agent release asset exceeds its size limit"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests;

// Installed only in isolated session test processes. The normal executable
// always uses the pinned upstream manifest, including with releaseDir.
#[cfg(test)]
static SESSION_FIXTURE: std::sync::OnceLock<super::release::tests::Fixture> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn prepare_session_fixture(directory: &Path) -> Result<()> {
    let fixture = super::release::tests::Fixture::new()?;
    fixture.write_to(directory)?;
    std::fs::write(
        directory.join("expected-binary"),
        super::release::tests::BODY,
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn use_session_fixture() -> Result<()> {
    let fixture = super::release::tests::Fixture::new()?;
    ensure!(
        SESSION_FIXTURE.set(fixture).is_ok(),
        "session fixture already installed"
    );
    Ok(())
}
