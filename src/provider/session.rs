//! Sessions with a private descriptor must spawn: `Command::exec` would run
//! pre-exec callbacks in the multithreaded parent and expose that descriptor
//! to unrelated forks. Keep terminal I/O and the foreground process group,
//! forward signals addressed only to sshpod, and preserve the client's status.

use std::{
    os::unix::process::ExitStatusExt,
    process::{Command, ExitStatus},
};

use anyhow::{Context, Result};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::{Pid, Signal, kill_process},
};
use signal_hook::consts::signal::{SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};

use super::{private_file::Inherited, probe::signals};

// Recover even if the SIGCHLD wakeup is lost while the child exits.
const STATUS_INTERVAL: Timespec = Timespec {
    tv_sec: 1,
    tv_nsec: 0,
};

pub(super) fn run(command: Command, file: Inherited) -> Result<()> {
    exit(supervise(
        command,
        Some(file),
        &[SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH],
    )?)
}

pub(super) fn wait(command: Command) -> Result<ExitStatus> {
    supervise(
        command,
        None,
        &[SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH],
    )
}

fn supervise(mut command: Command, file: Option<Inherited>, watched: &[i32]) -> Result<ExitStatus> {
    // Install before spawning so even an immediately exiting child wakes us.
    let mut signals = signals::session_forwarding(watched)?;
    if let Some(file) = file {
        file.attach(&mut command);
    }
    let mut child = command.spawn().context("start session client")?;
    drop(command);
    let result = (|| {
        let pid = i32::try_from(child.id())
            .ok()
            .and_then(Pid::from_raw)
            .context("invalid session process ID")?;
        loop {
            if let Some(status) = child.try_wait().context("wait for session client")? {
                return Ok(status);
            }
            let mut fds = [PollFd::new(signals.get_read(), PollFlags::IN)];
            match poll(&mut fds, Some(&STATUS_INTERVAL)) {
                Ok(0) | Err(Errno::INTR) => continue,
                Err(error) => return Err(error).context("wait for session signal"),
                Ok(_) => {}
            }
            for signal in signals.pending() {
                if let Some(status) = child.try_wait().context("wait for session client")? {
                    return Ok(status);
                }
                let forwarded = match signal {
                    SIGHUP => Signal::HUP,
                    SIGINT => Signal::INT,
                    SIGQUIT => Signal::QUIT,
                    SIGTERM => Signal::TERM,
                    SIGWINCH => Signal::WINCH,
                    _ => continue,
                };
                match kill_process(pid, forwarded) {
                    Ok(()) | Err(rustix::io::Errno::SRCH) => {}
                    Err(error) => return Err(error).context("forward session signal"),
                }
            }
        }
    })();
    match result {
        Ok(status) => Ok(status),
        Err(error) => {
            let _killed = child.kill();
            let _reaped = child.wait();
            Err(error)
        }
    }
}

pub(crate) fn exit(status: ExitStatus) -> Result<()> {
    if let Some(signal) = status.signal() {
        signal_hook::low_level::emulate_default_handler(signal)?;
    }
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        os::{fd::OwnedFd, unix::process::ExitStatusExt},
        process::{Command, Output, Stdio},
    };

    use anyhow::Result;
    use rustix::process::Signal;

    use super::{exit, run, supervise};
    use crate::provider::{PrivateFile, probe};

    const SCRIPT: &str = "SSHPOD_PRIVATE_SESSION_TEST";
    const MISSED_WAKEUP: &str = "SSHPOD_PRIVATE_SESSION_TEST_MISSED_WAKEUP";
    const CONTENTS: &[u8] = b"TOKEN=session-test\n";

    #[test]
    fn session_process() -> Result<()> {
        let Ok(script) = std::env::var(SCRIPT) else {
            return Ok(());
        };
        let (args, file) = PrivateFile {
            option: "--env-file",
            at: 0,
            contents: CONTENTS,
        }
        .inherited(&[])?;
        let mut command = Command::new("sh");
        command.args(["-c", &script, "sh"]).args(args);
        if std::env::var_os(MISSED_WAKEUP).is_some() {
            exit(supervise(command, Some(file), &[])?)
        } else {
            run(command, file)
        }
    }

    fn session(script: &str, stdin: Stdio, missed_wakeup: bool) -> Result<Output> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "provider::session::tests::session_process",
                "--nocapture",
            ])
            .env(SCRIPT, script)
            .env_remove(MISSED_WAKEUP)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("TMPDIR")
            .stdin(stdin);
        if missed_wakeup {
            command.env(MISSED_WAKEUP, "1");
        }
        probe::fixture_output(command, "private session fixture")
    }

    #[test]
    fn private_session_preserves_binary_stdio_and_exit_status() -> Result<()> {
        let (reader, mut writer) = io::pipe()?;
        let payload = [0, 255, b'\n'];
        writer.write_all(&payload)?;
        drop(writer);
        let output = session(
            "cat \"$2\"; cat; exit 7",
            OwnedFd::from(reader).into(),
            false,
        )?;
        assert_eq!(output.status.code(), Some(7));
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
        // The test harness prints its header before the helper replaces itself
        // with the session supervisor; the client bytes must be an exact suffix.
        let mut expected = CONTENTS.to_vec();
        expected.extend(payload);
        assert!(output.stdout.ends_with(&expected), "{:?}", output.stdout);
        Ok(())
    }

    #[test]
    fn private_session_preserves_signal_status() -> Result<()> {
        let output = session("kill -TERM \"$$\"", Stdio::null(), false)?;
        assert_eq!(output.status.signal(), Some(Signal::TERM.as_raw()));
        Ok(())
    }

    #[test]
    fn private_session_forwards_signals_sent_only_to_the_supervisor() -> Result<()> {
        let (reader, writer) = io::pipe()?;
        // The client targets only its parent, after installing its own trap.
        // Keep stdin open so read cannot finish before the forwarded signal.
        let output = session(
            "trap 'exit 23' TERM; kill -TERM \"$PPID\"; read line",
            OwnedFd::from(reader).into(),
            false,
        )?;
        drop(writer);
        assert_eq!(output.status.code(), Some(23));
        Ok(())
    }

    #[test]
    fn private_session_reaps_an_exit_without_a_child_signal() -> Result<()> {
        let output = session("sleep 0.1; exit 17", Stdio::null(), true)?;
        assert_eq!(output.status.code(), Some(17));
        Ok(())
    }
}
