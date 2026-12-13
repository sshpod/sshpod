//! A foreground provider process with bounded payload delivery, readiness and
//! completion.

use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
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
    output: BufReader<ChildStdout>,
    group: ProcessGroup,
    status: Option<ExitStatus>,
}

#[derive(Clone, Copy)]
pub(crate) struct Deadline<'a> {
    pub(crate) until: Instant,
    pub(crate) cancelled: Option<&'a AtomicBool>,
}

impl Deadline<'_> {
    pub(crate) fn interrupted(self) -> bool {
        self.cancelled
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    // A signal can land between checking the flag and entering poll.
    pub(super) fn poll_interval(self, remaining: Duration) -> Duration {
        if self.cancelled.is_some() {
            remaining.min(Duration::from_millis(100))
        } else {
            remaining
        }
    }
}

impl From<Duration> for Deadline<'_> {
    fn from(timeout: Duration) -> Self {
        uninterrupted(Instant::now() + timeout)
    }
}

fn uninterrupted(until: Instant) -> Deadline<'static> {
    Deadline {
        until,
        cancelled: None,
    }
}

const TIMED_OUT: &str = "private transfer timed out; output withheld";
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
            .context("start private provider process")?;
        let input = child.stdin.take().context("missing staging input")?;
        let output = child.stdout.take().context("missing staging output")?;
        let conversation = Self {
            child,
            input: Some(input),
            output: BufReader::new(output),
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
        let deadline = uninterrupted(Instant::now() + timeout);
        self.write(payload, deadline)?;
        self.line(128, deadline)
            .context("private Feature staging failed; output withheld")
    }

    /// Read a bounded frame without retaining remote bytes in error chains.
    pub(crate) fn line(&mut self, limit: usize, deadline: Deadline<'_>) -> Result<String> {
        let mut line = Vec::new();
        loop {
            let bytes = self.available(deadline)?;
            ensure!(!bytes.is_empty(), "incomplete private response");
            let end = bytes.iter().position(|&b| b == b'\n');
            let size = end.unwrap_or(bytes.len());
            ensure!(
                size <= limit.saturating_sub(line.len()),
                "private response too long"
            );
            line.extend_from_slice(bytes.get(..size).context("invalid frame")?);
            self.output.consume(size + usize::from(end.is_some()));
            if end.is_some() {
                return String::from_utf8(line)
                    .map_err(|_| anyhow::anyhow!("invalid private response"));
            }
        }
    }

    fn available(&mut self, deadline: Deadline<'_>) -> Result<&[u8]> {
        if self.output.buffer().is_empty() {
            wait_for(self.output.get_ref(), PollFlags::IN, deadline)?;
        }
        Ok(self.output.fill_buf()?)
    }

    /// EOF is part of the protocol. No trailing output is permitted.
    pub(crate) fn complete(&mut self, deadline: Deadline<'_>) -> Result<ExitStatus> {
        self.input.take();
        ensure!(
            self.available(deadline)?.is_empty(),
            "unexpected private output"
        );
        self.wait_until(deadline)?.context(TIMED_OUT)
    }

    /// Stop a peer that owns no cleanup, or has exhausted its cleanup
    /// deadline. Drop still reaps the child.
    pub(crate) fn terminate(&self) {
        if self.status.is_none() {
            self.signal(Signal::KILL);
        }
    }

    /// Close input and collect the bounded final reply, including any frame
    /// sent while cancellation was in flight. Do not add the normal build
    /// grace period if the peer ignores EOF.
    pub(crate) fn cancel(&mut self, deadline: Deadline<'_>) -> Result<(ExitStatus, Vec<u8>)> {
        self.input.take();
        let result = self.drain_reply(deadline);
        if result.is_err() {
            self.terminate();
        }
        result
    }

    fn drain_reply(&mut self, deadline: Deadline<'_>) -> Result<(ExitStatus, Vec<u8>)> {
        let mut reply = Vec::new();
        loop {
            let bytes = self.available(deadline)?;
            if bytes.is_empty() {
                break;
            }
            let size = bytes.len();
            ensure!(reply.len() + size <= 512, "unexpected private output");
            reply.extend_from_slice(bytes);
            self.output.consume(size);
        }
        Ok((self.wait_until(deadline)?.context(TIMED_OUT)?, reply))
    }

    /// Send exactly the payload after the peer has verified its destination.
    pub(crate) fn binary(
        &mut self,
        ready: &str,
        bytes: &[u8],
        deadline: Deadline<'_>,
    ) -> Result<()> {
        let result = self.send_binary(ready, bytes, deadline);
        // A file writer owns no cleanup. Stop a blocked writer before the
        // coordinator is asked to retire its staging directory.
        if deadline.interrupted() || Instant::now() >= deadline.until {
            self.terminate();
        }
        result
    }

    fn send_binary(&mut self, ready: &str, bytes: &[u8], deadline: Deadline<'_>) -> Result<()> {
        ensure!(
            self.line(256, deadline)? == ready,
            "missing private readiness"
        );
        self.write(bytes, deadline)?;
        ensure!(
            self.complete(deadline)?.success(),
            "private transfer failed"
        );
        Ok(())
    }

    /// Confirm the build and wait for it. The input stays open until the
    /// script exits because its EOF cancels the build.
    pub(crate) fn finish(&mut self, timeout: Duration) -> Result<ExitStatus> {
        let deadline = uninterrupted(Instant::now() + timeout);
        self.write(b"build\n", deadline)?;
        let status = self
            .wait_until(deadline)?
            .context("Feature build timed out; output withheld")?;
        self.input.take();
        Ok(status)
    }

    pub(crate) fn write(&mut self, mut bytes: &[u8], deadline: Deadline<'_>) -> Result<()> {
        let input = self.input.as_mut().context("staging input closed")?;
        while !bytes.is_empty() {
            wait_for(&*input, PollFlags::OUT, deadline)?;
            match input.write(bytes) {
                Ok(0) => bail!("private transfer failed; output withheld"),
                Ok(written) => bytes = bytes.get(written..).unwrap_or_default(),
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => bail!("private transfer failed; output withheld"),
            }
        }
        Ok(())
    }

    /// Wait for the script to exit, observing it without reaping until its
    /// local group is cleaned up: an unreaped leader keeps the group ID
    /// allocated, so the signal cannot reach a group that reused it.
    fn wait_until(&mut self, deadline: Deadline<'_>) -> Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let pid = Pid::from_child(&self.child);
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        loop {
            match waitid(WaitId::Pid(pid), options) {
                Ok(Some(_)) => break,
                Ok(None) | Err(Errno::INTR) => {}
                Err(error) => return Err(error).context("wait for private provider process"),
            }
            if deadline.interrupted() || Instant::now() >= deadline.until {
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

fn wait_for(fd: &impl rustix::fd::AsFd, flags: PollFlags, deadline: Deadline<'_>) -> Result<()> {
    loop {
        ensure!(!deadline.interrupted(), "private transfer interrupted");
        let remaining = deadline
            .until
            .checked_duration_since(Instant::now())
            .context(TIMED_OUT)?;
        let mut fds = [PollFd::new(fd, flags)];
        match poll(
            &mut fds,
            Some(&Timespec::try_from(deadline.poll_interval(remaining))?),
        ) {
            Ok(0) | Err(Errno::INTR) => continue,
            Ok(_) => {}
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
        if matches!(
            self.wait_until(uninterrupted(Instant::now() + OWNER_GRACE)),
            Ok(Some(_))
        ) {
            return;
        }
        self.signal(Signal::TERM);
        if matches!(
            self.wait_until(uninterrupted(Instant::now() + SIGNAL_GRACE)),
            Ok(Some(_))
        ) {
            return;
        }
        self.signal(Signal::KILL);
        let _ = self.wait_until(uninterrupted(Instant::now() + SIGNAL_GRACE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_is_exact_and_waits_for_readiness_and_checked_eof() -> Result<()> {
        let tmp = crate::config::TempDir::new()?;
        let mut payload = vec![0; 1 << 20];
        for (offset, byte) in payload.iter_mut().enumerate() {
            *byte = match offset % 4096 {
                4095 => 16,
                0 => 17,
                _ => 0,
            };
        }
        for bytes in [&[][..], payload.as_slice()] {
            let mut cmd = Command::new("sh");
            cmd.current_dir(tmp.path())
                .args(["-c", "echo ready; cat > received"]);
            Conversation::start(cmd, ProcessGroup::Isolated)?.binary(
                "ready",
                bytes,
                uninterrupted(Instant::now() + Duration::from_secs(5)),
            )?;
            assert!(std::fs::read(tmp.path().join("received"))? == bytes);
        }
        for script in [
            "echo wrong",
            "printf 'ready'",
            "printf '%4096s' x",
            "printf '\\377\\n'",
        ] {
            // Close the response pipe even for a partial line, then drain all
            // input until the client closes its end.
            let mut cmd = Command::new("sh");
            cmd.current_dir(tmp.path())
                .args(["-c", &format!("{script}; exec 1>&-; cat > rejected")]);
            let mut peer = Conversation::start(cmd, ProcessGroup::Isolated)?;
            assert!(
                peer.binary("ready", b"must stay private", Duration::from_secs(2).into())
                    .is_err()
            );
            drop(peer);
            assert_eq!(std::fs::metadata(tmp.path().join("rejected"))?.len(), 0);
            std::fs::remove_file(tmp.path().join("rejected"))?;
        }
        for script in [
            "echo ready; cat >/dev/null; exit 1",
            "echo ready; echo extra; cat >/dev/null",
        ] {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let mut peer = Conversation::start(cmd, ProcessGroup::Isolated)?;
            assert!(
                peer.binary("ready", b"payload", Duration::from_secs(2).into())
                    .is_err()
            );
        }
        Ok(())
    }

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
        assert_eq!(error.root_cause().to_string(), TIMED_OUT);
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
        assert_eq!(error.root_cause().to_string(), TIMED_OUT);
        Ok(())
    }
}
