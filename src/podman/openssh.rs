//! Non-interactive commands used to prepare an OpenSSH client entry.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result, bail, ensure};

use super::{commands::exec_args, environment_file::Delivery, time_limit};
use crate::provider::{Bounded, Deadline, Executor, validate_name};

pub(crate) fn session_with_ssh_environment(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    session_command: &[String],
    payload: &[u8],
) -> Result<()> {
    let (program, rest) = session_command
        .split_first()
        .context("missing OpenSSH server command")?;
    let environment = BTreeMap::new();
    let mut args = exec_args(
        container,
        folder,
        user,
        &environment,
        program,
        rest,
        Delivery::Arguments,
    )
    .args;
    args.insert(1, "-i".into());
    if payload.is_empty() {
        return executor.session(&args, false, None);
    }
    let mut staging = command(
        container,
        user,
        "/bin/sh",
        &[
            "-c".into(),
            include_str!("ssh_environment.sh").into(),
            "sshpod-stage-ssh-environment".into(),
            payload.len().to_string(),
        ],
    );
    staging.insert(1, "-i".into());
    let mut lease = executor.private_conversation(&executor.provider().podman(), &staging)?;
    let deadline = Deadline::from(time_limit(Duration::from_secs(15)));
    lease
        .write(payload, deadline)
        .context("stage the private OpenSSH environment")?;
    let staged = lease
        .line(128, deadline)
        .context("open the private OpenSSH environment directory")?;
    let (directory, persistent) = staged
        .strip_suffix(PERSISTENT_STAGE)
        .map_or((staged.as_str(), false), |directory| (directory, true));
    ensure!(
        valid_stage_directory(directory),
        "provider returned an invalid OpenSSH staging directory"
    );
    if persistent {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "the OpenSSH session environment on provider {:?} is staged on the container's disk under /tmp because /dev/shm is not writable. Resolved remoteEnv values rest there until the session closes; free space in /dev/shm or mount a tmpfs at /tmp",
                executor.provider_name()
            ),
        );
    }
    args.push(directory.to_owned());
    let status = executor.wait_for_binary_session(&args);
    if !lease
        .complete(time_limit(Duration::from_secs(5)).into())
        .is_ok_and(|status| status.success())
    {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "could not confirm OpenSSH environment cleanup on provider {:?}",
                executor.provider_name()
            ),
        );
    }
    crate::provider::exit_session(status?)
}

/// Ends the staging script's reply when the directory is not memory-backed.
const PERSISTENT_STAGE: &str = " persistent";

fn valid_stage_directory(path: &str) -> bool {
    path.strip_prefix("/dev/shm/sshpod-stdio.")
        .or_else(|| path.strip_prefix("/tmp/sshpod-stdio."))
        .is_some_and(|suffix| {
            suffix.len() == 10 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

#[derive(Debug)]
pub(crate) struct NoAuthorizedKeys;

impl std::fmt::Display for NoAuthorizedKeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "no authorized keys for the workspace session user in ~/.ssh/authorized_keys",
        )
    }
}

impl std::error::Error for NoAuthorizedKeys {}

pub(crate) fn verify_ssh_keys(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
) -> Result<()> {
    let args = command(
        container,
        user,
        "/bin/sh",
        &[
            "-c".into(),
            r#"case ${HOME:-} in /*) ;; *) exit 2 ;; esac
keys=$HOME/.ssh/authorized_keys
[ -e "$keys" ] || exit 1
[ -f "$keys" ] && [ -r "$keys" ] || exit 2
grep -Eq '^[[:blank:]]*[^[:blank:]#]' "$keys""#
                .into(),
            "sshpod-ssh-check-keys".into(),
        ],
    );
    let status = executor
        .timed_quiet_status(
            &executor.provider().podman(),
            &args,
            time_limit(Duration::from_secs(5)),
        )
        .context("check workspace authorized_keys")?;
    if let Some(error) = executor.connection_lost(status, "check workspace authorized_keys") {
        return Err(error.into());
    }
    match status.code() {
        Some(0) => Ok(()),
        Some(1) => Err(NoAuthorizedKeys.into()),
        _ => bail!("could not inspect the workspace session user's authorized_keys ({status})"),
    }
}

/// A missing passwd entry, a provider failure, or malformed output leaves
/// the client free to supply a login name. The SSH banner check is separate.
pub(crate) fn ssh_login_user(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
) -> Option<String> {
    let args = command(container, user, "id", &["-un".into()]);
    let Bounded::Completed(output) = executor
        .bounded_probe(
            &executor.provider().podman(),
            &args,
            "resolve workspace SSH login user",
            256,
            time_limit(Duration::from_secs(5)),
        )
        .ok()?
    else {
        return None;
    };
    let name = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
    (output.status.success() && validate_name(name, "SSH user").is_ok()).then(|| name.to_owned())
}

pub(crate) fn install_ssh_keys(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
    script: &str,
    keys: &[u8],
) -> Result<()> {
    let mut args = command(
        container,
        user,
        "/bin/sh",
        &["-c".into(), script.into(), "sshpod-ssh-authorize".into()],
    );
    args.insert(1, "-i".into());
    let deadline = Deadline::from(time_limit(Duration::from_secs(15)));
    let mut transfer = executor.private_conversation(&executor.provider().podman(), &args)?;
    let sent = transfer.write(keys, deadline);
    let completed = transfer.complete(deadline);
    if completed.is_err() {
        transfer.terminate();
    }
    let status = completed.context("install workspace authorized_keys")?;
    if let Some(error) = executor.connection_lost(status, "install workspace authorized_keys") {
        return Err(error.into());
    }
    if status.success() {
        return sent.context("send SSH public keys to the workspace");
    }
    let detail = match status.code() {
        Some(20) => "the session HOME must be absolute and contain no control characters",
        Some(21) => "the installer refuses a symlink at ~/.ssh",
        Some(22) => "the installer refuses a symlink at ~/.ssh/authorized_keys",
        Some(23) => "~/.ssh/authorized_keys must be a regular file",
        Some(24) => {
            "could not lock ~/.ssh; check its permissions and retry when other installers finish"
        }
        Some(127) => {
            "a required container utility was not found (ensure mkdir, chmod, mktemp, ln, mv, rm, and rmdir are available on PATH)"
        }
        _ => {
            "check the session user's home permissions and container utilities (including ln -T and mv -T)"
        }
    };
    bail!("could not install workspace authorized_keys ({status}): {detail}")
}

fn command(container: &str, user: Option<&str>, program: &str, args: &[String]) -> Vec<String> {
    // Both commands use the session identity and the container's own HOME.
    // A workspace directory and remoteEnv overrides are unnecessary here.
    exec_args(
        container,
        "/",
        user,
        &BTreeMap::new(),
        program,
        args,
        Delivery::Arguments,
    )
    .args
}

#[cfg(test)]
mod tests {
    use super::valid_stage_directory;

    #[test]
    fn accepts_only_the_two_staging_directories_the_script_creates() {
        for path in [
            "/dev/shm/sshpod-stdio.a1B2c3D4e5",
            "/tmp/sshpod-stdio.XXXXDyctqH",
        ] {
            assert!(valid_stage_directory(path), "{path}");
        }
        // The path is provider output that becomes an argument of the
        // session command: nothing but the expected shape may pass.
        for path in [
            "",
            "/",
            "/tmp",
            "/tmp/sshpod-stdio.",
            "/tmp/sshpod-stdio.short",
            "/tmp/sshpod-stdio.a1B2c3D4e5f",
            "/tmp/sshpod-stdio.a1B2c3D4e5/",
            "/tmp/sshpod-stdio.a1B2c3D4e5/../x",
            "/tmp/sshpod-stdio.a1B2/../e5",
            "/tmp/sshpod-stdio.a1B2c3D4e5 ",
            "/tmp/sshpod-stdio.a1B2c3D4e5\n",
            "/tmp/sshpod-stdio.a1B2c3D4e5 persistent",
            "/tmp/sshpod-stdio.a1B2c3D4\u{e9}",
            "/tmp/sshpod-stdio.a1B2c3;4e5",
            "/tmp/sshpod-stdio.$(id)aaaa",
            " /tmp/sshpod-stdio.a1B2c3D4e5",
            "/var/tmp/sshpod-stdio.a1B2c3D4e5",
            "/run/user/1000/sshpod-stdio.a1B2c3D4e5",
            "/dev/shm/../tmp/sshpod-stdio.a1B2c3D4e5",
            "tmp/sshpod-stdio.a1B2c3D4e5",
        ] {
            assert!(!valid_stage_directory(path), "{path:?}");
        }
    }
}
