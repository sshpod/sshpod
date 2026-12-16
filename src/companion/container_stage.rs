//! Detect the running container architecture and stage as its session user.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::CompanionConfig,
    identity::Selector,
    podman::{ImageReference, time_limit, valid_id},
    provider::{Bounded, CommandOutput, Executor},
};

use super::{
    BINARY, CompanionError,
    provider_stage::ProviderBinary,
    release::{Arch, Release, VERSION},
};

const STAGE: &str = concat!(
    include_str!("staging_common.sh"),
    include_str!("container_stage.sh")
);
const LAUNCH: &str = include_str!("container_launch.sh");
const CLEANUP: &str = include_str!("container_cleanup.sh");

pub(crate) enum StagedBinary {
    Persistent(String),
    Ephemeral { binary: String, directory: String },
}

impl StagedBinary {
    /// Command and argv for a Podman exec as the same session user. The
    /// ephemeral wrapper preserves stdin and holds cleanup until the command
    /// exits or receives a signal.
    pub(crate) fn execution_args(&self, args: &[String]) -> Vec<String> {
        let mut command = match self {
            Self::Persistent(binary) => vec![binary.clone()],
            Self::Ephemeral { binary, directory } => {
                let mut command = cleanup_wrapper(directory);
                command.push(binary.clone());
                command
            }
        };
        command.extend_from_slice(args);
        command
    }

    /// Run with the session user if a staged directory is abandoned before
    /// launching the session. A persistent cache entry has no cleanup.
    pub(crate) fn cleanup_args(&self) -> Option<Vec<String>> {
        let Self::Ephemeral { directory, .. } = self else {
            return None;
        };
        let mut command = cleanup_wrapper(directory);
        command.push("/bin/true".into());
        Some(command)
    }
}

fn cleanup_wrapper(directory: &str) -> Vec<String> {
    ["/bin/sh", "-c", CLEANUP, "sshpod-agent-cleanup", directory]
        .map(str::to_owned)
        .into()
}

pub(crate) fn detect_arch(
    executor: &Executor,
    container: &str,
    image: &str,
) -> Result<Arch, CompanionError> {
    detect(executor, container, image).map_err(CompanionError::during(
        "detect the container architecture for sshpod-agent",
    ))
}

fn detect(executor: &Executor, container: &str, image: &str) -> Result<Arch> {
    ensure!(valid_id(container), "invalid Podman container ID");
    let podman = executor.provider().podman();
    let args = ["exec", container, "uname", "-m"].map(str::to_owned);
    let output = bounded(
        executor,
        &podman,
        &args,
        "read container architecture with uname",
        256,
        Duration::from_secs(10),
    )?;
    if output.status.success() {
        return match output.stdout.trim() {
            "x86_64" => Ok(Arch::X86_64),
            "aarch64" | "arm64" => Ok(Arch::Aarch64),
            _ => bail!(
                "unsupported container architecture from uname -m; sshpod-agent requires x86_64 or aarch64"
            ),
        };
    }
    ensure!(
        matches!(output.status.code(), Some(126 | 127)),
        "podman exec uname -m on provider {:?} failed ({})",
        executor.provider_name(),
        output.status
    );
    if !valid_id(image.strip_prefix("sha256:").unwrap_or(image)) {
        ImageReference::parse(image)
            .context("invalid Podman image reference for architecture inspection")?;
    }
    let args = [
        "image",
        "inspect",
        "--format",
        "{{.Architecture}}",
        "--",
        image,
    ]
    .map(str::to_owned);
    let output = bounded(
        executor,
        &podman,
        &args,
        "inspect image architecture",
        256,
        Duration::from_secs(10),
    )?;
    ensure!(
        output.status.success(),
        "podman image inspect on provider {:?} failed ({})",
        executor.provider_name(),
        output.status
    );
    match output.stdout.trim() {
        "amd64" => Ok(Arch::X86_64),
        "arm64" => Ok(Arch::Aarch64),
        _ => bail!("unsupported image architecture; sshpod-agent requires amd64 or arm64"),
    }
}

pub(crate) fn stage(
    provider: &ProviderBinary<'_>,
    container: &str,
    user: Option<&str>,
) -> Result<StagedBinary, CompanionError> {
    stage_as_user(provider, container, user).map_err(CompanionError::during(
        "stage sshpod-agent in the container",
    ))
}

fn stage_as_user(
    provider: &ProviderBinary<'_>,
    container: &str,
    user: Option<&str>,
) -> Result<StagedBinary> {
    ensure!(valid_id(container), "invalid Podman container ID");
    if let Some(user) = user {
        Selector::parse(user).context("invalid sshpod-agent container session user")?;
    }
    // Podman resolves a name or selects the default user. For a numeric
    // selector the script can also check that Podman used the requested UID.
    let expected_uid = user
        .and_then(|value| value.split(':').next())
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or_default();
    let (executor, path, release) = provider.parts();
    let source = path
        .to_str()
        .context("invalid verified provider cache path")?;
    let podman = executor.provider().podman();
    let mut args = Vec::with_capacity(19);
    args.extend(
        [
            "-c",
            LAUNCH,
            "sshpod-agent-launch",
            source,
            &podman,
            "exec",
            "-i",
        ]
        .map(str::to_owned),
    );
    if let Some(user) = user {
        args.extend(["--user".into(), user.into()]);
    }
    args.extend(
        [
            container,
            "/bin/sh",
            "-c",
            STAGE,
            "sshpod-agent-container",
            VERSION,
            release.target,
            &release.binary_size.to_string(),
            release.binary_sha256,
            expected_uid,
        ]
        .map(str::to_owned),
    );
    let output = bounded(
        executor,
        "sh",
        &args,
        "stage sshpod-agent as the container session user",
        CompanionConfig::MAX_PATH + 16,
        Duration::from_secs(120),
    )?;
    if !output.status.success() {
        let detail = match output.status.code() {
            Some(29) => "staging could not confirm the container session UID",
            Some(35) => "the provider cache entry disappeared or became unsafe; reacquire it",
            Some(36) => {
                "no writable, executable location passed the private directory, file integrity, and execution checks; make XDG_STATE_HOME, XDG_RUNTIME_DIR, or TMPDIR writable and executable for the session user"
            }
            _ => {
                "check that Podman exec works for the session user and the image provides /bin/sh and standard file utilities"
            }
        };
        bail!(
            "sshpod-agent container staging on provider {:?} failed ({}): {detail}",
            executor.provider_name(),
            output.status
        );
    }
    parse_stage(&output.stdout, &release)
}

fn bounded(
    executor: &Executor,
    program: &str,
    args: &[String],
    operation: &str,
    limit: usize,
    timeout: Duration,
) -> Result<CommandOutput> {
    match executor.bounded_probe(program, args, operation, limit, time_limit(timeout))? {
        Bounded::Completed(output) => Ok(output),
        Bounded::TimedOut => bail!(
            "{operation} on provider {:?} timed out",
            executor.provider_name()
        ),
    }
}

fn parse_stage(frame: &str, release: &Release<'_>) -> Result<StagedBinary> {
    let (kind, path) = frame
        .strip_suffix('\n')
        .and_then(|frame| frame.split_once('\t'))
        .context("invalid sshpod-agent container staging reply")?;
    ensure!(
        CompanionConfig::valid_absolute_path(Path::new(path)),
        "invalid sshpod-agent container path"
    );
    match kind {
        "persistent" => {
            let suffix = format!("/sshpod-agent/{VERSION}/{}/{BINARY}", release.target);
            ensure!(
                path.ends_with(&suffix),
                "unexpected sshpod-agent persistent path"
            );
            Ok(StagedBinary::Persistent(path.to_owned()))
        }
        "ephemeral" => {
            let (dir, _) = path
                .rsplit_once('/')
                .filter(|(_, name)| *name == BINARY)
                .context("invalid sshpod-agent temporary path")?;
            let (_, leaf) = dir
                .rsplit_once('/')
                .context("invalid sshpod-agent temporary directory")?;
            ensure!(
                leaf.strip_prefix(".sshpod-agent.")
                    .is_some_and(|token| token.len() == 10
                        && token.bytes().all(|b| b.is_ascii_alphanumeric())),
                "invalid sshpod-agent temporary directory"
            );
            Ok(StagedBinary::Ephemeral {
                binary: path.to_owned(),
                directory: dir.to_owned(),
            })
        }
        _ => bail!("invalid sshpod-agent container staging kind"),
    }
}

#[cfg(test)]
mod tests;
