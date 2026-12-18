//! Read framed, bounded telemetry from a foreground provider command.

use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};

use super::{ProcessGroup, Reap, signals};

pub(in crate::provider) fn run(
    mut command: Command,
    group: ProcessGroup,
    timeout: Duration,
    limit: usize,
    mut receive: impl FnMut(&[u8]) -> Result<()>,
) -> Result<ExitStatus> {
    // The parent still owns cancellation when SSH needs the foreground group.
    let _signals = signals::Guard::enter(ProcessGroup::Isolated)?;
    if matches!(group, ProcessGroup::Isolated) {
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("start provider telemetry command")?;
    let stdout = child.stdout.take();
    let mut child = Reap::new(child, group);
    let mut stdout = stdout.context("missing provider telemetry pipe")?;
    let mut deadline = Instant::now() + timeout;
    let mut sample = Vec::new();
    let mut received = false;
    let mut chunk = [0; 4096];
    let wait = Timespec::try_from(Duration::from_millis(100))?;
    loop {
        ensure!(!signals::interrupted(), "telemetry interrupted");
        ensure!(Instant::now() < deadline, "provider telemetry timed out");
        let mut fds = [PollFd::new(&stdout, PollFlags::IN)];
        match poll(&mut fds, Some(&wait)) {
            Ok(0) | Err(Errno::INTR) => continue,
            Ok(_) => (),
            Err(error) => return Err(error).context("poll provider telemetry"),
        }
        let count = match stdout.read(&mut chunk) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result.context("read provider telemetry")?,
        };
        if count == 0 {
            break;
        }
        let bytes = chunk
            .get(..count)
            .context("invalid provider telemetry read size")?;
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            ensure!(
                sample.len() + part.len() <= limit,
                "provider telemetry sample exceeds its size limit"
            );
            sample.extend_from_slice(part);
            if part.ends_with(b"\n") {
                receive(&sample)?;
                received = true;
                sample.clear();
                deadline = Instant::now() + timeout;
            }
        }
    }
    ensure!(sample.is_empty(), "incomplete provider telemetry sample");
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                received || !status.success(),
                "provider telemetry returned no samples"
            );
            return Ok(status);
        }
        ensure!(
            !signals::interrupted() && Instant::now() < deadline,
            "provider telemetry did not finish"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_samples_across_reads_and_checks_the_exit_status() -> Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf first; sleep 0.05; printf '\\nsecond\\n'; exit 7",
        ]);
        let mut samples = Vec::new();
        let status = run(
            command,
            ProcessGroup::Isolated,
            Duration::from_secs(2),
            16,
            |sample| {
                samples.push(sample.to_owned());
                Ok(())
            },
        )?;
        assert_eq!(samples, [b"first\n".as_slice(), b"second\n".as_slice()]);
        assert_eq!(status.code(), Some(7));
        Ok(())
    }

    #[test]
    fn refuses_oversize_and_partial_samples_and_idle_commands() {
        // Only the idle command may run into its limit: a slow shell start
        // must not turn the other two into timeouts.
        for (script, limit, diagnostic) in [
            ("printf 'too-long\\n'", 30_000, "exceeds its size limit"),
            ("printf bad", 30_000, "incomplete provider telemetry"),
            ("exec sleep 10", 200, "provider telemetry timed out"),
        ] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            let result = run(
                command,
                ProcessGroup::Isolated,
                Duration::from_millis(limit),
                4,
                |_| Ok(()),
            );
            assert!(
                result.is_err_and(|error| error.to_string().contains(diagnostic)),
                "{script}"
            );
        }
    }
}
