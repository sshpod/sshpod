//! A foreground provider process with bounded payload delivery, readiness and
//! completion.

use std::{
    io::{ErrorKind, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, kill_process_group, waitid},
};

use super::probe::ProcessGroup;

/// The provider script owns its private state and cleans it up on EOF, which
/// is the only cancellation signal that crosses an SSH transport. Closing the
/// input therefore cancels the script both while it waits for a decision and
/// while its builder runs. A local script leads its own process group, so a
/// script that stops responding is terminated together with every descendant,
/// and a script that exits or is killed leaves no helper behind.
pub(crate) struct Conversation {
    child: Child,
    input: Option<ChildStdin>,
    output: ChildStdout,
    group: ProcessGroup,
    status: Option<ExitStatus>,
}

const TIMED_OUT: &str = "private Feature staging timed out; output withheld";
/// How long the script may take to stop its builder and clean up after EOF.
/// The script escalates its builder from TERM to KILL within five seconds, so
/// this must stay longer for its EXIT cleanup to run.
const OWNER_GRACE: Duration = Duration::from_secs(10);
const SIGNAL_GRACE: Duration = Duration::from_secs(5);

impl Conversation {
    pub(crate) fn start(mut command: Command, group: ProcessGroup) -> Result<Self> {
        if matches!(group, ProcessGroup::Isolated) {
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start private Feature staging process")?;
        let input = child.stdin.take().context("missing staging input")?;
        let output = child.stdout.take().context("missing staging output")?;
        let conversation = Self {
            child,
            input: Some(input),
            output,
            group,
            status: None,
        };
        // A provider that stops reading must not block the client past its deadline.
        if let Some(input) = &conversation.input {
            fcntl_setfl(input, fcntl_getfl(input)? | OFlags::NONBLOCK)?;
        }
        Ok(conversation)
    }

    /// Deliver the payload and read one response line under one deadline.
    pub(crate) fn ready(&mut self, payload: &[u8], timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        self.write(payload, deadline)?;
        let mut line = Vec::new();
        loop {
            wait_for(&self.output, PollFlags::IN, deadline)?;
            let mut byte = [0];
            match self.output.read(&mut byte) {
                Ok(1) => {}
                Ok(_) => bail!("private Feature staging failed; output withheld"),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("read private Feature staging response"),
            }
            if byte == *b"\n" {
                return String::from_utf8(line).context("invalid staging response");
            }
            ensure!(line.len() < 128, "invalid staging response");
            line.extend(byte);
        }
    }

    /// Confirm the build and wait for it. The input stays open until the
    /// script exits because its EOF cancels the build.
    pub(crate) fn finish(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        self.write(b"build\n", deadline)?;
        let status = self
            .wait_until(deadline)?
            .context("Feature build timed out; output withheld")?;
        self.input.take();
        Ok(status)
    }

    fn write(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<()> {
        let input = self.input.as_mut().context("staging input closed")?;
        while !bytes.is_empty() {
            wait_for(&*input, PollFlags::OUT, deadline)?;
            match input.write(bytes) {
                Ok(0) => bail!("private Feature staging failed; output withheld"),
                Ok(written) => bytes = bytes.get(written..).unwrap_or_default(),
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => bail!("private Feature staging failed; output withheld"),
            }
        }
        Ok(())
    }

    /// Wait for the script to exit, observing it without reaping until its
    /// local group is cleaned up: an unreaped leader keeps the group ID
    /// allocated, so the signal cannot reach a group that reused it.
    fn wait_until(&mut self, deadline: Instant) -> Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let pid = Pid::from_child(&self.child);
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        loop {
            match waitid(WaitId::Pid(pid), options) {
                Ok(Some(_)) => break,
                Ok(None) | Err(Errno::INTR) => {}
                Err(error) => return Err(error).context("wait for private Feature staging"),
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if matches!(self.group, ProcessGroup::Isolated) {
            // Best effort: the group may hold no other process.
            let _ = kill_process_group(pid, Signal::KILL);
        }
        let status = self.child.wait()?;
        self.status = Some(status);
        Ok(Some(status))
    }

    fn signal(&self, signal: Signal) {
        let pid = Pid::from_child(&self.child);
        // Best effort: the process may already have exited.
        let _ = match self.group {
            ProcessGroup::Isolated => kill_process_group(pid, signal),
            ProcessGroup::Inherited => kill_process(pid, signal),
        };
    }
}

fn wait_for(fd: &impl rustix::fd::AsFd, flags: PollFlags, deadline: Instant) -> Result<()> {
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context(TIMED_OUT)?;
        let mut fds = [PollFd::new(fd, flags)];
        match poll(&mut fds, Some(&Timespec::try_from(remaining)?)) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
        ensure!(
            fds.first().is_some_and(|fd| !fd.revents().is_empty()),
            TIMED_OUT
        );
        return Ok(());
    }
}

impl Drop for Conversation {
    fn drop(&mut self) {
        // EOF lets the script stop its builder and remove its private state.
        self.input.take();
        if matches!(self.wait_until(Instant::now() + OWNER_GRACE), Ok(Some(_))) {
            return;
        }
        self.signal(Signal::TERM);
        if matches!(self.wait_until(Instant::now() + SIGNAL_GRACE), Ok(Some(_))) {
            return;
        }
        self.signal(Signal::KILL);
        let _ = self.wait_until(Instant::now() + SIGNAL_GRACE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_delivery_shares_the_readiness_deadline_with_a_non_reading_provider() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 30"]);
        let mut conversation = Conversation::start(command, ProcessGroup::Isolated)?;
        let start = Instant::now();
        // Larger than any pipe buffer, so delivery itself must time out.
        let error = conversation
            .ready(&vec![b'x'; 4 << 20], Duration::from_millis(500))
            .err()
            .context("a non-reading provider must time out")?;
        assert_eq!(error.to_string(), TIMED_OUT);
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(conversation);
        assert!(start.elapsed() < Duration::from_secs(20));
        Ok(())
    }

    #[test]
    fn readiness_times_out_after_a_delivered_payload() -> Result<()> {
        let mut command = Command::new("sh");
        command.args(["-c", "cat >/dev/null; exec sleep 30"]);
        let mut conversation = Conversation::start(command, ProcessGroup::Isolated)?;
        let error = conversation
            .ready(b"payload\n", Duration::from_millis(300))
            .err()
            .context("a silent provider must time out")?;
        assert_eq!(error.to_string(), TIMED_OUT);
        Ok(())
    }
}
