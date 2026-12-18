use std::{
    fs::File,
    io::{self, PipeReader, Read, Write},
    os::fd::{AsFd, OwnedFd},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

use anyhow::{Context, Result, bail};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::private_file::Inherited;

const LOG_TAIL_BYTES: usize = 4096;
const PRIVATE_TAIL_BYTES: usize = 32 * 1024;
const POST_EXIT_LOG_LIMIT: usize = 1024 * 1024;
const IDLE_TIMEOUT: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 100_000_000,
};

#[derive(Clone, Copy)]
pub(super) enum Stdout {
    Diagnostics,
    /// Capture both streams for private classification without displaying them.
    PrivateDiagnostics,
    Result,
    /// Discard stderr and failure stdout, and attach only a fixed diagnostic.
    RedactedResult(&'static str),
    /// A result of at most this many bytes; more output fails.
    Limited(usize),
}

/// What a provider command receives besides its arguments.
pub(super) enum Input<'a> {
    /// stdin is /dev/null.
    Null,
    /// Bytes written to stdin.
    Bytes(&'a [u8]),
    /// stdin is /dev/null and only this command inherits the private descriptor.
    Inherited(Inherited),
}

pub(super) fn output(
    mut command: Command,
    stdout: Stdout,
    input: Input<'_>,
) -> Result<(Output, String)> {
    if let Stdout::RedactedResult(message) = stdout {
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut output = run(&mut command, input, stdout)?;
        let tail = if output.status.success() {
            String::new()
        } else {
            output.stdout.clear();
            message.to_owned()
        };
        return Ok((output, tail));
    }
    let (reader, writer) = io::pipe().context("open provisioning diagnostics pipe")?;
    if matches!(stdout, Stdout::Diagnostics | Stdout::PrivateDiagnostics) {
        command.stdout(OwnedFd::from(
            writer.try_clone().context("duplicate diagnostics stream")?,
        ));
    } else {
        command.stdout(Stdio::piped());
    }
    command.stderr(OwnedFd::from(writer));
    let finished = AtomicBool::new(false);
    thread::scope(|scope| {
        let finished = &finished;
        let drain = thread::Builder::new()
            .spawn_scoped(scope, move || {
                relay(
                    reader,
                    finished,
                    matches!(stdout, Stdout::PrivateDiagnostics),
                )
            })
            .context("start provisioning diagnostics reader")?;
        let output = run(&mut command, input, stdout);
        drop(command);
        finished.store(true, Ordering::Relaxed);
        let tail = drain
            .join()
            .map_err(|_| anyhow::anyhow!("provisioning diagnostics reader terminated"))?;
        Ok((output?, tail))
    })
}

fn run(command: &mut Command, input: Input<'_>, stdout: Stdout) -> Result<Output> {
    if matches!(input, Input::Bytes(_)) {
        command.stdin(Stdio::piped());
    }
    let (spawned, bytes) = match input {
        Input::Null => (command.spawn(), None),
        Input::Bytes(bytes) => (command.spawn(), Some(bytes)),
        Input::Inherited(file) => {
            file.attach(command);
            (command.spawn(), None)
        }
    };
    let mut child = spawned.context("start provider command")?;
    let written = match bytes {
        Some(bytes) => child
            .stdin
            .take()
            .context("open command input")
            .and_then(|mut stdin| stdin.write_all(bytes).context("send command input")),
        None => Ok(()),
    };
    let output = match stdout {
        Stdout::Limited(limit) => limited(child, limit)?,
        Stdout::Diagnostics
        | Stdout::PrivateDiagnostics
        | Stdout::Result
        | Stdout::RedactedResult(_) => child
            .wait_with_output()
            .context("wait for provider command")?,
    };
    // A failing process can close stdin before reporting its own error.
    if output.status.success() {
        written?;
    }
    Ok(output)
}

fn limited(mut child: Child, limit: usize) -> Result<Output> {
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .context("missing provider command output")?
        .take(limit as u64 + 1)
        .read_to_end(&mut stdout)
        .context("read provider command output")?;
    if stdout.len() > limit {
        // The result is already invalid; stopping the command is best effort.
        let _killed = child.kill();
        let _reaped = child.wait();
        bail!("the command returned too much output (limit {limit} bytes)");
    }
    Ok(Output {
        status: child.wait().context("wait for provider command")?,
        stdout,
        stderr: Vec::new(),
    })
}

fn relay(mut reader: PipeReader, finished: &AtomicBool, private: bool) -> String {
    let mut destination = if private {
        None
    } else {
        io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .ok()
            .map(File::from)
    };
    let limit = if private {
        PRIVATE_TAIL_BYTES
    } else {
        LOG_TAIL_BYTES
    };
    let mut buffer = [0; LOG_TAIL_BYTES];
    let mut tail = Vec::with_capacity(limit);
    let mut drained_after_exit = 0;
    let mut truncated = false;
    loop {
        // A process spawned by a hook may still own the output descriptor.
        // Drain after command exit until idle or until a background writer
        // exceeds the budget, which is larger than a normal pipe buffer.
        match poll(
            &mut [PollFd::new(&reader, PollFlags::IN)],
            Some(&IDLE_TIMEOUT),
        ) {
            Ok(0) if finished.load(Ordering::Relaxed) => break,
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => {}
            // Diagnostics are best effort once the stream can no longer be read.
            Err(_) => break,
        }
        let size = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => size,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            // Diagnostics are best effort once the stream can no longer be read.
            Err(_) => break,
        };
        let Some(chunk) = buffer.get(..size) else {
            break;
        };
        if let Some(stderr) = &mut destination
            && stderr.write_all(chunk).is_err()
        {
            // Drain the child's output even if the terminal or log reader closes.
            destination = None;
        }
        let overflow = (tail.len() + chunk.len()).saturating_sub(limit);
        truncated |= overflow > 0;
        tail.drain(..overflow);
        tail.extend_from_slice(chunk);
        if finished.load(Ordering::Relaxed) {
            drained_after_exit += size;
            if drained_after_exit >= POST_EXIT_LOG_LIMIT {
                break;
            }
        }
    }
    let tail = if truncated {
        tail.iter()
            .position(|byte| *byte == b'\n')
            .and_then(|index| tail.get(index + 1..))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(&tail)
    } else {
        &tail
    };
    String::from_utf8_lossy(tail).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::{PRIVATE_TAIL_BYTES, relay};
    use std::{
        io,
        io::Write,
        sync::{atomic::AtomicBool, mpsc},
        thread,
        time::Duration,
    };

    #[test]
    fn finishes_draining_after_the_command_exits_even_if_a_writer_remains() -> anyhow::Result<()> {
        let (reader, writer) = io::pipe()?;
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let _ = sender.send(relay(reader, &AtomicBool::new(true), false));
            });
            let result = receiver.recv_timeout(Duration::from_secs(2));
            drop(writer);
            assert_eq!(result?, "");
            Ok(())
        })
    }

    #[test]
    fn private_capture_keeps_a_bounded_tail() -> anyhow::Result<()> {
        let (reader, mut writer) = io::pipe()?;
        thread::scope(|scope| {
            let drain = scope.spawn(move || relay(reader, &AtomicBool::new(false), true));
            writer.write_all(&vec![b'x'; 2 * PRIVATE_TAIL_BYTES])?;
            writer.write_all(b"\nlast line\n")?;
            drop(writer);
            let tail = drain
                .join()
                .map_err(|_| anyhow::anyhow!("diagnostic reader terminated"))?;
            assert_eq!(tail, "last line");
            Ok(())
        })
    }
}
