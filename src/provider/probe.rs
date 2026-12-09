//! Bound read-only subprocess probes, including failed remote connections.

use std::{
    io::{self, Read},
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, Signal, kill_process_group},
};

const OUTPUT_LIMIT: usize = 4096;

pub(crate) enum ProbeOutput {
    Completed(ExitStatus, String),
    Matched,
    TimedOut(String),
}

pub(crate) fn run(
    mut command: Command,
    timeout: Duration,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<ProbeOutput> {
    let (mut reader, writer) = io::pipe().context("open probe output pipe")?;
    let child = command
        .process_group(0)
        .stdout(OwnedFd::from(writer))
        .spawn()
        .context("start diagnostic probe")?;
    drop(command);
    let mut child = Reap(Some(child));
    let deadline = Instant::now() + timeout;
    let mut output = Vec::new();
    let mut buffer = [0; 512];
    loop {
        let Some(remaining) = time_left(deadline) else {
            return Ok(timed_out(&output));
        };
        let wait = Timespec::try_from(remaining).context("convert probe timeout")?;
        match poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&wait)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(error) => return Err(error).context("wait for diagnostic probe output"),
        }
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                output
                    .extend_from_slice(buffer.get(..count).context("invalid probe output length")?);
                ensure!(
                    output.len() <= OUTPUT_LIMIT,
                    "diagnostic probe returned too much output"
                );
                if accept(&output) {
                    return Ok(ProbeOutput::Matched);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("read diagnostic probe output"),
        }
    }
    loop {
        if let Some(status) = child
            .0
            .as_mut()
            .context("diagnostic probe is missing")?
            .try_wait()?
        {
            child.0 = None;
            return Ok(ProbeOutput::Completed(
                status,
                String::from_utf8_lossy(&output).into_owned(),
            ));
        }
        let Some(remaining) = time_left(deadline) else {
            return Ok(timed_out(&output));
        };
        thread::sleep(Duration::from_millis(10).min(remaining));
    }
}

fn time_left(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
}

fn timed_out(output: &[u8]) -> ProbeOutput {
    ProbeOutput::TimedOut(String::from_utf8_lossy(output).into_owned())
}

struct Reap(Option<Child>);

impl Drop for Reap {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            // The child owns a new process group. Kill it before reaping the
            // leader so its ID cannot be reused while it still identifies this group.
            if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                let _ = kill_process_group(group, Signal::KILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(crate) fn client_command(executable: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(executable);
    // Hold stdin open while waiting for the SSH identification line.
    command
        .args(args)
        .stdin(Stdio::piped())
        .stderr(Stdio::inherit());
    command
}

#[cfg(test)]
mod tests {
    use std::{process::Command, time::Duration};

    use super::{ProbeOutput, run};

    #[test]
    fn keeps_completed_probe_output_when_a_descendant_stalls() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'connected\n'; sleep 30 & wait"]);
        let result = run(command, Duration::from_millis(250), |_| false)?;
        assert!(matches!(result, ProbeOutput::TimedOut(ref output) if output == "connected\n"));
        Ok(())
    }
}
