//! Bound read-only subprocess probes, including failed remote connections.

pub(super) mod lines;
mod reap;
pub(crate) mod signals;

use std::{
    fmt,
    io::{self, Read},
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) use self::reap::ProcessGroup;
use self::reap::Reap;
use super::Deadline;
use anyhow::{Context, Result, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

const OUTPUT_LIMIT: usize = 4096;

/// Bound a helper's readiness handshake, including partial writes and EOF.
pub(super) fn wait_ready(
    mut stdout: std::process::ChildStdout,
    stderr: &mut std::process::ChildStderr,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let mut diagnostics = Vec::new();
    let mut stderr_open = true;
    let result = (|| -> Result<()> {
        for expected in b"ready\n" {
            loop {
                let remaining = time_left(deadline).context("agent helper readiness timed out")?;
                let wait = Timespec::try_from(remaining)?;
                let mut events = [
                    PollFd::new(&stdout, PollFlags::IN),
                    PollFd::new(&*stderr, PollFlags::IN),
                ];
                let count = if stderr_open { 2 } else { 1 };
                match poll(
                    events.get_mut(..count).context("missing readiness pipes")?,
                    Some(&wait),
                ) {
                    Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                    Err(e) => return Err(e.into()),
                    Ok(_) => (),
                }
                let [output, diagnostic] = events.map(|fd| !fd.revents().is_empty());
                if diagnostic {
                    let mut buffer = [0; OUTPUT_LIMIT];
                    let len = stderr.read(&mut buffer)?;
                    stderr_open = len != 0;
                    diagnostics.extend(
                        buffer
                            .iter()
                            .take(len.min(OUTPUT_LIMIT - diagnostics.len())),
                    );
                }
                if output {
                    break;
                }
            }
            let mut byte = [0];
            stdout
                .read_exact(&mut byte)
                .context("agent helper exited before readiness")?;
            ensure!(
                byte == [*expected],
                "unexpected agent helper readiness response"
            );
        }
        Ok(())
    })();
    if diagnostics.is_empty() {
        result
    } else {
        result.with_context(|| {
            format!(
                "helper stderr: {}",
                String::from_utf8_lossy(&diagnostics).escape_debug()
            )
        })
    }
}

/// What a probe does once a counted output stream passes its limit.
#[derive(Clone, Copy)]
pub(super) enum Overflow {
    /// Kill the probe and return the retained prefix as [`ProbeOutput::Exceeded`].
    Stop,
    /// Keep reading without retaining anything so the exit status stays known,
    /// then fail with [`OutputLimitExceeded`].
    Drain,
}

/// What a probe does with its child's stderr.
#[derive(Clone, Copy)]
pub(super) enum Stderr {
    /// Keep a bounded prefix for diagnostics.
    Collect,
    /// Send it to `/dev/null`; nothing is read or kept.
    Discard,
    /// Count bytes against this budget, independent of the stdout limit,
    /// without retaining sensitive diagnostics.
    Count(usize),
}

impl Stderr {
    /// The reader to drain, if any, and the child's stderr.
    fn open(self) -> Result<(Option<io::PipeReader>, Stdio)> {
        Ok(match self {
            Self::Collect | Self::Count(_) => {
                let (reader, writer) = io::pipe().context("open probe diagnostic pipe")?;
                (Some(reader), Stdio::from(OwnedFd::from(writer)))
            }
            Self::Discard => (None, Stdio::null()),
        })
    }
}

/// How a probe handles the child's output streams.
#[derive(Clone, Copy)]
pub(super) struct Streams {
    overflow: Overflow,
    stderr: Stderr,
    input_shutdown_grace: Option<Duration>,
}

impl Streams {
    pub(super) const fn new(overflow: Overflow) -> Self {
        Self {
            overflow,
            stderr: Stderr::Collect,
            input_shutdown_grace: None,
        }
    }

    /// For a command whose stderr may hold secrets.
    pub(super) const fn discarding_stderr(self) -> Self {
        Self {
            stderr: Stderr::Discard,
            ..self
        }
    }

    /// For a command whose stderr may hold secrets and must not grow without
    /// bound: stderr past `budget` bytes ends the probe.
    pub(super) const fn counting_stderr(self, budget: usize) -> Self {
        Self {
            stderr: Stderr::Count(budget),
            ..self
        }
    }
}

pub(crate) enum ProbeOutput<T = String> {
    Completed(ExitStatus, T, String),
    /// A counted stream passed the limit; stdout is kept and the probe killed.
    Exceeded(T),
    Matched,
    TimedOut(T, String),
}

/// A probe whose stdout exceeded its limit. Excess output is drained without
/// being retained, so the exit status stays known: an SSH disconnect (255)
/// after a flood of output must still read as a disconnect.
#[derive(Debug)]
pub(crate) struct OutputLimitExceeded {
    operation: String,
    /// `None` when the deadline passed before the process exited.
    status: Option<ExitStatus>,
}

impl OutputLimitExceeded {
    pub(crate) const fn status(&self) -> Option<ExitStatus> {
        self.status
    }
}

impl fmt::Display for OutputLimitExceeded {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} returned too much output", self.operation)
    }
}

impl std::error::Error for OutputLimitExceeded {}

pub(super) fn quiet_status(
    mut command: Command,
    group: ProcessGroup,
    timeout: Duration,
) -> Result<ExitStatus> {
    let guard = signals::Guard::enter(group)?;
    let deadline = Deadline {
        until: Instant::now() + timeout,
        cancelled: guard.as_ref().map(signals::Guard::cancelled),
    };
    ensure!(!deadline.interrupted(), "image presence probe interrupted");
    if matches!(group, ProcessGroup::Isolated) {
        command.process_group(0);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("start image presence probe")?;
    let mut child = Reap::new(child, group);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        ensure!(!deadline.interrupted(), "image presence probe interrupted");
        let remaining = time_left(deadline.until).context("image presence probe timed out")?;
        thread::sleep(Duration::from_millis(10).min(remaining));
    }
}

pub(crate) fn run(
    command: Command,
    timeout: Duration,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<ProbeOutput> {
    run_with_streams(command, timeout, Streams::new(Overflow::Stop), accept)
}

/// Close the probe's input after matching and give the server time to clean up.
pub(crate) fn run_with_input_shutdown(
    command: Command,
    timeout: Duration,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<ProbeOutput> {
    let streams = Streams {
        input_shutdown_grace: Some(Duration::from_secs(2)),
        ..Streams::new(Overflow::Stop)
    };
    run_with_streams(command, timeout, streams, accept)
}

fn run_with_streams(
    command: Command,
    timeout: Duration,
    streams: Streams,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<ProbeOutput> {
    Ok(
        match run_binary(
            command,
            ProcessGroup::Isolated,
            streams,
            timeout,
            OUTPUT_LIMIT,
            "diagnostic probe",
            accept,
        )? {
            ProbeOutput::Matched => ProbeOutput::Matched,
            ProbeOutput::Exceeded(bytes) => {
                ProbeOutput::Exceeded(String::from_utf8_lossy(&bytes).into_owned())
            }
            ProbeOutput::TimedOut(bytes, stderr) => {
                ProbeOutput::TimedOut(String::from_utf8_lossy(&bytes).into_owned(), stderr)
            }
            ProbeOutput::Completed(status, bytes, stderr) => {
                ProbeOutput::Completed(status, String::from_utf8_lossy(&bytes).into_owned(), stderr)
            }
        },
    )
}

/// Read a client command with closed stdin and a bounded diagnostic prefix.
pub(crate) fn client_read(
    mut command: Command,
    limit: usize,
    operation: &str,
) -> Result<ProbeOutput<Vec<u8>>> {
    command.stdin(Stdio::null());
    run_binary(
        command,
        ProcessGroup::Isolated,
        Streams::new(Overflow::Stop),
        Duration::from_secs(5),
        limit,
        operation,
        |_| false,
    )
}

pub(super) fn run_binary<'a>(
    mut command: Command,
    group: ProcessGroup,
    streams: Streams,
    timeout: impl Into<Deadline<'a>>,
    limit: usize,
    operation: &str,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<ProbeOutput<Vec<u8>>> {
    // Enter before spawning and outlive Reap, including on a spawn error.
    let guard = signals::Guard::enter(group)?;
    let mut deadline = timeout.into();
    deadline.cancelled = deadline
        .cancelled
        .or_else(|| guard.as_ref().map(signals::Guard::cancelled));
    ensure!(!deadline.interrupted(), "probe interrupted");
    let overflow = streams.overflow;
    let (stdout, stdout_writer) = io::pipe().context("open probe output pipe")?;
    let (stderr, stderr_target) = streams.stderr.open()?;
    if matches!(group, ProcessGroup::Isolated) {
        command.process_group(0);
    }
    let child = command
        .stdout(OwnedFd::from(stdout_writer))
        .stderr(stderr_target)
        .spawn()
        .with_context(|| format!("start {operation}"))?;
    drop(command);
    let mut child = Reap::new(child, group);
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let mut exceeded = false;
    let mut discarded = 0_usize;
    let mut readers = [Some(stdout), stderr];
    let mut buffer = [0; 512];
    while readers.iter().any(Option::is_some) {
        ensure!(!deadline.interrupted(), "probe interrupted");
        let Some(remaining) = time_left(deadline.until) else {
            return timed_out(output, &diagnostics, exceeded, operation);
        };
        let wait = Timespec::try_from(deadline.poll_interval(remaining))
            .context("convert probe timeout")?;
        let mut polls = readers
            .iter()
            .flatten()
            .map(|reader| PollFd::new(reader, PollFlags::IN))
            .collect::<Vec<_>>();
        match poll(&mut polls, Some(&wait)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            Err(error) => return Err(error).context("wait for diagnostic probe output"),
        }
        let mut events = polls.into_iter();
        let ready = readers.each_ref().map(|reader| {
            reader.is_some() && events.next().is_some_and(|poll| !poll.revents().is_empty())
        });
        for ((reader, ready), (bytes, truncate)) in readers
            .iter_mut()
            .zip(ready)
            .zip([(&mut output, false), (&mut diagnostics, true)])
        {
            if !ready {
                continue;
            }
            match reader
                .as_mut()
                .context("missing probe stream")?
                .read(&mut buffer)
            {
                Ok(0) => *reader = None,
                Ok(count) => {
                    let chunk = buffer.get(..count).context("invalid probe output length")?;
                    if truncate && let Stderr::Count(budget) = streams.stderr {
                        discarded = discarded.saturating_add(count);
                        exceeded |= discarded > budget;
                    } else if truncate {
                        // Drain stderr after its retained prefix fills so diagnostics
                        // cannot block an otherwise healthy probe.
                        bytes.extend(chunk.iter().take(OUTPUT_LIMIT - bytes.len()));
                    } else if !exceeded {
                        exceeded = retain(bytes, chunk, limit, overflow);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("read diagnostic probe output"),
            }
        }
        if exceeded && matches!(overflow, Overflow::Stop) {
            return Ok(ProbeOutput::Exceeded(output));
        }
        if !exceeded && accept(&output) {
            child.shutdown_input(streams.input_shutdown_grace, deadline)?;
            return Ok(ProbeOutput::Matched);
        }
    }
    wait_for_completion(child, deadline, output, &diagnostics, exceeded, operation)
}

fn wait_for_completion(
    mut child: Reap,
    deadline: Deadline<'_>,
    output: Vec<u8>,
    diagnostics: &[u8],
    exceeded: bool,
    operation: &str,
) -> Result<ProbeOutput<Vec<u8>>> {
    loop {
        if let Some(status) = child.try_wait()? {
            if exceeded {
                return Err(OutputLimitExceeded {
                    operation: operation.to_owned(),
                    status: Some(status),
                }
                .into());
            }
            return Ok(ProbeOutput::Completed(
                status,
                output,
                String::from_utf8_lossy(diagnostics).into_owned(),
            ));
        }
        ensure!(!deadline.interrupted(), "probe interrupted");
        let Some(remaining) = time_left(deadline.until) else {
            return timed_out(output, diagnostics, exceeded, operation);
        };
        thread::sleep(Duration::from_millis(10).min(remaining));
    }
}

/// Keep stdout up to `limit` and report whether it was passed. Past it, `Stop`
/// keeps the prefix and `Drain` keeps nothing.
fn retain(output: &mut Vec<u8>, chunk: &[u8], limit: usize, overflow: Overflow) -> bool {
    output.extend_from_slice(chunk);
    if output.len() <= limit {
        return false;
    }
    match overflow {
        Overflow::Stop => output.truncate(limit),
        Overflow::Drain => *output = Vec::new(),
    }
    true
}

fn timed_out(
    output: Vec<u8>,
    diagnostics: &[u8],
    exceeded: bool,
    operation: &str,
) -> Result<ProbeOutput<Vec<u8>>> {
    if exceeded {
        return Err(OutputLimitExceeded {
            operation: operation.to_owned(),
            status: None,
        }
        .into());
    }
    Ok(ProbeOutput::TimedOut(
        output,
        String::from_utf8_lossy(diagnostics).into_owned(),
    ))
}

fn time_left(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
}

pub(crate) fn client_command(executable: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new(executable);
    // Hold stdin open while waiting for the SSH identification line.
    command.args(args).stdin(Stdio::piped());
    command
}

#[cfg(test)]
pub(crate) fn fixture_output(command: Command, operation: &str) -> Result<std::process::Output> {
    // Bound the test and stop the whole fixture group on failure.
    match run_binary(
        command,
        ProcessGroup::Isolated,
        Streams::new(Overflow::Stop),
        Duration::from_secs(10),
        4096,
        operation,
        |_| false,
    )? {
        ProbeOutput::Completed(status, stdout, stderr) => Ok(std::process::Output {
            status,
            stdout,
            stderr: stderr.into_bytes(),
        }),
        _ => anyhow::bail!("{operation} did not finish within its bounds"),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, process::Command, time::Duration};

    use anyhow::Context;
    use rustix::process::{Pid, getpgid, getpgrp, test_kill_process};

    use super::{
        OUTPUT_LIMIT, OutputLimitExceeded, Overflow, ProbeOutput, ProcessGroup, Streams, run,
        run_binary,
    };

    /// A shell that prints its process ID and then waits.
    fn reporting_child() -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo $$; exec sleep 30"]);
        command
    }

    fn reported_pid(output: &[u8]) -> Option<Pid> {
        std::str::from_utf8(output)
            .ok()?
            .strip_suffix('\n')?
            .parse()
            .ok()
            .and_then(Pid::from_raw)
    }

    #[test]
    fn only_inherited_probes_join_the_callers_process_group() -> anyhow::Result<()> {
        for (group, isolated) in [
            (ProcessGroup::Isolated, true),
            (ProcessGroup::Inherited, false),
        ] {
            let observed = Cell::new(None);
            let result = run_binary(
                reporting_child(),
                group,
                Streams::new(Overflow::Stop),
                Duration::from_secs(5),
                64,
                "probe",
                |output| {
                    let Some(pid) = reported_pid(output) else {
                        return false;
                    };
                    observed.set(Some((pid, getpgid(Some(pid)).ok())));
                    true
                },
            )?;
            assert!(matches!(result, ProbeOutput::Matched));
            let (pid, child_group) = observed.get().context("child reported its ID")?;
            let expected = if isolated { pid } else { getpgrp() };
            assert_eq!(child_group, Some(expected), "isolated: {isolated}");
        }
        Ok(())
    }

    #[test]
    fn an_inherited_probe_that_times_out_is_killed_and_reaped() -> anyhow::Result<()> {
        let observed = Cell::new(None);
        let result = run_binary(
            reporting_child(),
            ProcessGroup::Inherited,
            Streams::new(Overflow::Stop),
            Duration::from_millis(300),
            64,
            "probe",
            |output| {
                observed.set(reported_pid(output));
                false
            },
        )?;
        assert!(matches!(result, ProbeOutput::TimedOut(..)));
        let pid = observed.get().context("child reported its ID")?;
        // A killed child that was not reaped would remain as a zombie.
        assert_eq!(test_kill_process(pid), Err(rustix::io::Errno::SRCH));
        Ok(())
    }

    #[test]
    fn keeps_completed_probe_output_when_a_descendant_stalls() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'connected\n'; sleep 30 & wait"]);
        let result = run(command, Duration::from_millis(250), |_| false)?;
        assert!(matches!(result, ProbeOutput::TimedOut(ref output, _) if output == "connected\n"));
        Ok(())
    }

    #[test]
    fn captures_diagnostics_without_accepting_a_banner_on_stderr() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 'SSH-2.0-stderr\\n' >&2; exit 1"]);
        let result = run(command, Duration::from_secs(1), |bytes| {
            bytes.starts_with(b"SSH-2.0-")
        })?;
        assert!(matches!(
            result,
            ProbeOutput::Completed(status, stdout, stderr)
                if !status.success() && stdout.is_empty() && stderr == "SSH-2.0-stderr\n"
        ));
        Ok(())
    }

    #[test]
    fn retains_diagnostic_prefix_and_drains_after_stdout_closes() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "exec 1>&-; printf 'Error: first\\n' >&2; printf '%65536s' '' >&2",
        ]);
        let result = run(command, Duration::from_secs(1), |_| false)?;
        let expected = format!("Error: first\n{}", " ".repeat(OUTPUT_LIMIT - 13));
        assert!(matches!(
            result,
            ProbeOutput::Completed(status, stdout, stderr)
                if status.success() && stdout.is_empty() && stderr == expected
        ));
        Ok(())
    }

    #[test]
    fn discarding_and_counting_probes_keep_no_stderr() -> anyhow::Result<()> {
        for (streams, target, kept) in [
            (Streams::new(Overflow::Stop), "pipe", "CANARY\n"),
            (Streams::new(Overflow::Stop).discarding_stderr(), "null", ""),
            (Streams::new(Overflow::Stop).counting_stderr(64), "pipe", ""),
        ] {
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                "if [ /dev/stderr -ef /dev/null ]; then printf null; else printf pipe; fi; echo CANARY >&2",
            ]);
            let result = run_binary(
                command,
                ProcessGroup::Isolated,
                streams,
                Duration::from_secs(5),
                64,
                "probe",
                |_| false,
            )?;
            assert!(
                matches!(
                    result,
                    ProbeOutput::Completed(status, ref stdout, ref stderr)
                        if status.success() && stdout == target.as_bytes() && stderr == kept
                ),
                "{target}"
            );
        }
        Ok(())
    }

    #[test]
    fn counted_stderr_overflow_terminates_without_retaining_secrets() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while :; do printf 'CANARY\\n' >&2; done"]);
        let result = run_binary(
            command,
            ProcessGroup::Isolated,
            Streams::new(Overflow::Stop).counting_stderr(64),
            Duration::from_secs(5),
            1024,
            "private probe",
            |_| false,
        )?;
        assert!(matches!(result, ProbeOutput::Exceeded(bytes) if bytes.is_empty()));
        Ok(())
    }

    #[test]
    fn status_only_probe_discards_streams_and_has_a_deadline() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "test /dev/stdout -ef /dev/null && test /dev/stderr -ef /dev/null",
        ]);
        assert!(
            super::quiet_status(command, ProcessGroup::Isolated, Duration::from_secs(5))?.success()
        );
        let mut stalled = Command::new("/bin/sh");
        stalled.args(["-c", "exec sleep 30"]);
        let start = std::time::Instant::now();
        assert!(
            super::quiet_status(stalled, ProcessGroup::Isolated, Duration::from_millis(50))
                .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(5));
        Ok(())
    }

    #[test]
    fn stops_at_excess_stdout_and_keeps_the_prefix() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while :; do printf 'probe output\\n'; done"]);
        let result = run(command, Duration::from_secs(1), |_| false)?;
        assert!(matches!(
            result,
            ProbeOutput::Exceeded(ref output)
                if output.len() == OUTPUT_LIMIT && output.starts_with("probe output\n")
        ));
        Ok(())
    }

    #[test]
    fn excess_stdout_is_drained_so_the_exit_status_is_kept() -> anyhow::Result<()> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf '%8192s' ''; exit 7"]);
        let error = run_binary(
            command,
            ProcessGroup::Isolated,
            Streams::new(Overflow::Drain),
            Duration::from_secs(5),
            64,
            "probe",
            |_| false,
        )
        .err()
        .context("expected stdout size limit")?;
        let exceeded = error
            .downcast_ref::<OutputLimitExceeded>()
            .context("typed limit error")?;
        assert_eq!(exceeded.status().and_then(|status| status.code()), Some(7));
        assert_eq!(error.to_string(), "probe returned too much output");
        Ok(())
    }

    #[test]
    fn readiness_retains_only_a_bounded_diagnostic_prefix() -> anyhow::Result<()> {
        use anyhow::Context;
        use std::process::Stdio;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf 'start\\033\\n%65536sEND' '' >&2"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let error = super::wait_ready(
            child.stdout.take().context("missing stdout")?,
            &mut child.stderr.take().context("missing stderr")?,
            Duration::from_secs(3),
        )
        .err()
        .context("accepted a helper without a readiness response")?
        .to_string();
        assert!(child.wait()?.success());
        assert!(
            error.starts_with(r"helper stderr: start\u{1b}\n"),
            "{error}"
        );
        assert!(!error.contains("END"));
        assert!(error.len() < OUTPUT_LIMIT + 64);
        Ok(())
    }
}
