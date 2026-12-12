use super::account_archive::{STREAM_LIMIT, account_file};
use crate::provider::Executor;
use anyhow::{Context, Result};
use std::{fs::File, io::Read, time::Duration};

const DEADLINE: Duration = Duration::from_secs(30);

pub(crate) fn with_image_accounts<T>(
    executor: &Executor,
    image: &str,
    resolve: impl FnOnce(&[u8], &mut dyn FnMut() -> Result<Vec<u8>>) -> Result<T>,
) -> Result<T> {
    // The CLI integration fixture runs a separate process. Its private switch
    // selects a fixed shorter bound; no environment value can extend or disable it.
    let timeout = if std::env::var("SSHPOD_TEST_SHORT_ACCOUNT_PROBE_TIMEOUT").as_deref() == Ok("1")
    {
        Duration::from_secs(1)
    } else {
        DEADLINE
    };
    with_deadline(executor, image, timeout, resolve)
}

fn with_deadline<T>(
    executor: &Executor,
    image: &str,
    timeout: Duration,
    resolve: impl FnOnce(&[u8], &mut dyn FnMut() -> Result<Vec<u8>>) -> Result<T>,
) -> Result<T> {
    let mut random = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token = format!("{:016x}", u64::from_ne_bytes(random));
    let name = format!("sshpod-probe-{token}");
    let label = format!("sshpod.probe={token}");
    let podman = executor.provider().podman();
    let timed =
        |operation: &str, args: &[&str], limit, accepted: fn(std::process::ExitStatus) -> bool| {
            executor.timed_output(
                &podman,
                &args.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
                operation,
                limit,
                timeout,
                accepted,
            )
        };
    let run = |operation: &str, args: &[&str], limit| {
        timed(operation, args, limit, |status| status.success()).map(|(_, bytes)| bytes)
    };
    let read = |file: &str| -> Result<_> {
        let archive = run(
            &format!("podman cp /etc/{file}"),
            &["cp", &format!("{name}:/etc/{file}"), "-"],
            STREAM_LIMIT,
        )?;
        account_file(&archive, file)
            .with_context(|| format!("read /etc/{file} from user mapping probe"))
    };
    let created = run(
        "podman create user mapping probe",
        &[
            "create",
            "--pull",
            "never",
            "--network",
            "none",
            "--image-volume=ignore",
            "--user",
            "0:0",
            "--name",
            &name,
            "--label",
            &label,
            image,
            "/nonexistent",
        ],
        4096,
    );
    let uncertain_create = created.is_err();
    let result = created.and_then(|_| resolve(&read("passwd")?, &mut || read("group")));
    let cleanup_once = || -> Result<()> {
        let removed = run(
            &format!("podman rm user mapping probe {name}"),
            &["rm", "-f", &name],
            4096,
        );
        if result.is_ok() && removed.is_ok() {
            return Ok(());
        }
        let observed = timed(
            &format!("podman container exists {name}"),
            &["container", "exists", &name],
            4096,
            |status| matches!(status.code(), Some(0 | 1)),
        );
        if observed
            .as_ref()
            .is_ok_and(|(status, _)| status.code() == Some(1))
        {
            return Ok(());
        }
        removed?;
        observed?;
        anyhow::bail!("leftover user mapping probe: {name}")
    };
    let mut cleanup = cleanup_once();
    for _ in 1..3 {
        // A failed create may commit even after the first observed absence.
        // Use the entire retry window when creation was never acknowledged.
        if !uncertain_create && cleanup.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
        cleanup = cleanup_once();
    }
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => Err(anyhow::Error::context(
            error,
            format!("probe cleanup also failed: {cleanup:#}"),
        )),
        (Ok(accounts), Ok(())) => Ok(accounts),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command, time::Instant};

    #[test]
    fn kills_stalled_copy_and_removes_probe() -> Result<()> {
        let output = Command::new("mktemp").arg("-d").output()?;
        anyhow::ensure!(output.status.success(), "mktemp failed");
        let dir = PathBuf::from(String::from_utf8(output.stdout)?.trim());
        let script = dir.join("runtime");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\n{}",
                include_str!("../../tests/fixtures/mapping-probe.sh")
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        fs::write(dir.join("stall"), "")?;
        let exec = Executor::new("fixture", &Provider::Local { podman: script });
        let now = Instant::now();
        let error = with_deadline(&exec, "image", Duration::from_millis(250), |_, _| Ok(()))
            .err()
            .context("stalled copy succeeded")?;
        assert!(format!("{error:#}").contains("timed out"));
        assert!(now.elapsed() < Duration::from_secs(10));
        let cleanup = fs::read_to_string(dir.join("probe-cleanup"))?;
        assert!(cleanup.starts_with("rm\n-f\nsshpod-probe-"));
        fs::remove_file(dir.join("stall"))?;
        fs::write(dir.join("passwd"), "dev:x:1:2::/:/sh\n")?;
        fs::write(dir.join("group"), "staff:x:3:\n")?;
        with_image_accounts(&exec, "image", |passwd, group| {
            assert_eq!(passwd, b"dev:x:1:2::/:/sh\n");
            assert_eq!(group()?, b"staff:x:3:\n");
            Ok(())
        })?;
        let facts = super::super::mapping_info::mapping_facts(&exec)?;
        assert!(!facts.rootless && facts.supports_mapping);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
