//! Sessions with a private descriptor must spawn: `Command::exec` would run
//! pre-exec callbacks in the multithreaded parent and expose that descriptor
//! to unrelated forks. Keep terminal I/O and the foreground process group,
//! forward signals addressed only to sshpod, and preserve the client's status.

use std::{os::unix::process::ExitStatusExt, process::Command};

use anyhow::{Context, Result};
use rustix::process::{Pid, Signal, kill_process};
use signal_hook::{
    consts::signal::{SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH},
    iterator::Signals,
};

use super::private_file::Inherited;

pub(super) fn run(mut command: Command, file: Inherited) -> Result<()> {
    // Install before spawning so even an immediately exiting child wakes us.
    let mut signals = Signals::new([SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH])?;
    file.attach(&mut command);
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
            for signal in signals.wait() {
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
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let _killed = child.kill();
            let _reaped = child.wait();
            return Err(error);
        }
    };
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
        time::Duration,
    };

    use anyhow::Result;
    use rustix::process::Signal;

    use super::run;
    use crate::provider::{
        PrivateFile,
        probe::{self, Overflow, ProbeOutput, ProcessGroup, Streams},
    };

    const SCRIPT: &str = "SSHPOD_PRIVATE_SESSION_TEST";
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
        run(command, file)
    }

    fn session(script: &str, stdin: Stdio) -> Result<Output> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "provider::session::tests::session_process",
                "--nocapture",
            ])
            .env(SCRIPT, script)
            .stdin(stdin);
        // Kill and reap the entire fixture group on failure, including a
        // client whose supervisor is stuck. Nothing can outlive this test.
        match probe::run_binary(
            command,
            ProcessGroup::Isolated,
            Streams::new(Overflow::Stop),
            Duration::from_secs(10),
            4096,
            "private session fixture",
            |_| false,
        )? {
            ProbeOutput::Completed(status, stdout, stderr) => Ok(Output {
                status,
                stdout,
                stderr: stderr.into_bytes(),
            }),
            _ => anyhow::bail!("private session fixture did not finish within its bounds"),
        }
    }

    #[test]
    fn private_session_preserves_binary_stdio_and_exit_status() -> Result<()> {
        let (reader, mut writer) = io::pipe()?;
        let payload = [0, 255, b'\n'];
        writer.write_all(&payload)?;
        drop(writer);
        let output = session("cat \"$2\"; cat; exit 7", OwnedFd::from(reader).into())?;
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
        let output = session("kill -TERM \"$$\"", Stdio::null())?;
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
        )?;
        drop(writer);
        assert_eq!(output.status.code(), Some(23));
        Ok(())
    }
}
