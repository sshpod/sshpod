//! Keep the pinned executable on the host where Podman runs.

use std::{borrow::Cow, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::CompanionConfig,
    provider::{Deadline, Executor, Provider},
};

use super::{
    BINARY, CompanionError,
    cache::ClientBinary,
    release::{Release, VERSION},
};

const SCRIPT: &str = concat!(
    include_str!("staging_common.sh"),
    include_str!("provider_stage.sh")
);

/// A verified cache entry tied to the executor that can read it.
pub(crate) struct ProviderBinary<'a> {
    executor: &'a Executor,
    path: Cow<'a, Path>,
    release: Release<'a>,
}

impl<'a> ProviderBinary<'a> {
    pub(super) fn parts(&self) -> (&'a Executor, &Path, Release<'a>) {
        (self.executor, &self.path, self.release)
    }
}

pub(crate) fn stage<'a>(
    executor: &'a Executor,
    client: &'a ClientBinary<'a>,
) -> Result<ProviderBinary<'a>, CompanionError> {
    stage_verified(executor, client)
        .with_context(|| format!("verify provider cache on {:?}", executor.provider_name()))
        .map_err(CompanionError::during("stage sshpod-agent on the provider"))
}

fn stage_verified<'a>(
    executor: &'a Executor,
    client: &'a ClientBinary<'a>,
) -> Result<ProviderBinary<'a>> {
    let path = match executor.provider() {
        Provider::Local { .. } => Cow::Borrowed(client.path.as_path()),
        Provider::Ssh { .. } => Cow::Owned(remote_path(executor, client)?.into()),
    };
    Ok(ProviderBinary {
        executor,
        path,
        release: client.release,
    })
}

fn remote_path(executor: &Executor, client: &ClientBinary<'_>) -> Result<String> {
    let release = client.release;
    let args = [
        "-c".into(),
        SCRIPT.into(),
        "sshpod-agent-provider".into(),
        VERSION.into(),
        release.target.into(),
        release.binary_size.to_string(),
        release.binary_sha256.into(),
    ];
    let deadline = Deadline::from(Duration::from_secs(120));
    let mut transfer = executor.private_conversation("sh", &args)?;
    let frame = transfer.line(CompanionConfig::MAX_PATH + 8, deadline);
    let sent = match &frame {
        Ok(frame) if frame.starts_with("write\t") => {
            let path = frame
                .strip_prefix("write\t")
                .context("invalid provider cache reply")?;
            validate_path(path, &release)?;
            transfer.write(&client.bytes, deadline)
        }
        _ => Ok(()),
    };
    let status = match transfer.complete(deadline) {
        Ok(status) => status,
        Err(error) => {
            transfer.terminate();
            return Err(error).context("finish sshpod-agent provider transfer");
        }
    };
    if let Some(error) = executor.connection_lost(status, "stage sshpod-agent provider cache") {
        return Err(error.into());
    }
    if !status.success() {
        let detail = match status.code() {
            Some(23) => "the transfer was truncated, corrupt, or could not be written",
            Some(24) => {
                "could not publish the cache entry; check ownership and directory permissions"
            }
            _ => match frame.as_deref() {
                Ok("error\thash") => "install sha256sum, shasum, or openssl on the SSH host",
                Ok("error\tdirectory" | "error\tfile" | "error\ttemporary") => {
                    "check XDG_CACHE_HOME and the ownership and permissions of the private cache; symlinks are refused"
                }
                _ => "check that the SSH host has a writable cache and standard shell utilities",
            },
        };
        bail!("sshpod-agent provider cache failed ({status}): {detail}");
    }
    sent.context("send the verified sshpod-agent to the provider")?;
    let frame = frame?;
    let path = frame
        .strip_prefix("hit\t")
        .or_else(|| frame.strip_prefix("write\t"))
        .context("invalid sshpod-agent provider response")?;
    validate_path(path, &release)?;
    Ok(path.to_owned())
}

fn validate_path(path: &str, release: &Release<'_>) -> Result<()> {
    let suffix = format!("/sshpod/agent/{VERSION}/{}/{BINARY}", release.target);
    ensure!(
        CompanionConfig::valid_absolute_path(Path::new(path)) && path.ends_with(&suffix),
        "invalid path in sshpod-agent provider response"
    );
    Ok(())
}
