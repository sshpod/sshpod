use super::{Generation, TARGET, paths};
use crate::provider::{Executor, Provider, executor::shell_join, probe::wait_ready};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    io::{self, PipeReader, PipeWriter},
    os::{fd::OwnedFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Lease {
    pub(crate) socket: String,
    writer: Option<PipeWriter>,
    helpers: Vec<Child>,
    holder: Option<Child>,
}

impl Lease {
    pub(crate) fn start(executor: &Executor, generation: &Generation) -> Result<Self> {
        generation
            .prepare(executor)
            .context("prepare provider agent lease")?;
        let name = format!("{}.sock", paths::nonce()?);
        let endpoint = generation.path().join(&name);
        paths::socket_path(&endpoint)?;
        let (reader, writer) = io::pipe()?;
        let mut lease = Self {
            socket: format!("{TARGET}/{name}"),
            writer: Some(writer),
            helpers: Vec::new(),
            holder: None,
        };
        let mut relay = Command::new(env::current_exe()?);
        relay.arg("agent-relay");
        match executor.provider() {
            Provider::Local { .. } => {
                relay.arg(&endpoint);
                lease.launch(relay, &reader).context("cannot start local relay; verify SSH_AUTH_SOCK points to a responsive SSH agent")?;
            }
            Provider::Ssh { host, ssh_args, .. } => {
                let runtime = paths::runtime()?;
                super::relay::clean_stale(&runtime, "sshpod-")?;
                let local = runtime.join(format!("sshpod-{}.sock", paths::nonce()?));
                paths::socket_path(&local)?;
                let ssh = lease_command(host, ssh_args, &endpoint, &local)?;
                relay.arg("--private").arg(local);
                lease.launch(relay, &reader).context("cannot start client relay; verify SSH_AUTH_SOCK points to a responsive SSH agent")?;
                lease.launch(ssh, &reader).context("cannot establish provider lease; check provider prerequisites and remote socket forwarding permissions")?;
            }
        }
        Ok(lease)
    }

    fn launch(&mut self, mut command: Command, reader: &PipeReader) -> Result<()> {
        let mut child = command
            .process_group(0)
            .stdin(OwnedFd::from(reader.try_clone()?))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let ready = child
            .stdout
            .take()
            .context("missing agent handshake pipe")?;
        let mut stderr = child
            .stderr
            .take()
            .context("missing agent diagnostic pipe")?;
        self.helpers.push(child);
        wait_ready(ready, &mut stderr, Duration::from_secs(10))?;
        // A thread would disappear on session exec. Drain in a child until
        // the helper closes stderr, without retaining any more diagnostics.
        self.helpers.push(
            Command::new("/bin/cat")
                .process_group(0)
                .stdin(stderr)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?,
        );
        Ok(())
    }

    pub(crate) fn inherit(&mut self) -> Result<()> {
        let writer = self
            .writer
            .as_ref()
            .context("missing agent lifetime pipe")?;
        // OpenSSH closes descriptors above stderr at startup. Keep a second
        // writer in a direct child for clients that close the inherited end.
        self.holder = Some(
            Command::new(env::current_exe()?)
                .arg("agent-lifetime")
                .arg(std::process::id().to_string())
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(OwnedFd::from(writer.try_clone()?))
                .stderr(Stdio::null())
                .spawn()?,
        );
        rustix::io::fcntl_setfd(writer, rustix::io::FdFlags::empty())?;
        Ok(())
    }
}

/// The foreground client retains sshpod's PID across exec. Reparenting is
/// kernel state, not a PID file, and never authorizes signalling another PID.
pub(crate) fn hold_session(parent: u32) {
    while rustix::process::getppid()
        .is_some_and(|pid| u32::try_from(pid.as_raw_pid()) == Ok(parent))
    {
        thread::sleep(Duration::from_millis(50));
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(holder) = &mut self.holder {
            let _ = holder.kill();
            let _ = holder.wait();
        }
        drop(self.writer.take());
        // Give both helpers time to unlink. Even failed or stalled launches
        // must not leave a child behind when the invocation unwinds.
        let deadline = Instant::now() + Duration::from_secs(2);
        for child in &mut self.helpers {
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn lease_command(host: &str, args: &[String], remote: &Path, local: &Path) -> Result<Command> {
    let text = |path: &Path| -> Result<String> {
        let value = path
            .to_str()
            .context("agent forward requires UTF-8 socket paths")?;
        ensure!(
            !value.contains('%'),
            "agent forwarding paths cannot contain '%' tokens"
        );
        ensure!(
            !value.contains([':', '\\', '[', ']']) && !value.chars().any(char::is_control),
            "unsupported character in agent forwarding path"
        );
        Ok(value.to_owned())
    };
    let remote = text(remote)?;
    let local = text(local)?;
    let mut cmd = Command::new("ssh");
    for option in [
        "ControlMaster=no",
        "ControlPath=none",
        "ControlPersist=no",
        "ExitOnForwardFailure=yes",
        "ForwardAgent=no",
        "StreamLocalBindUnlink=yes",
        "StreamLocalBindMask=0111",
        "PermitLocalCommand=no",
        "RequestTTY=no",
        "BatchMode=yes",
    ] {
        cmd.args(["-o", option]);
    }
    // OpenSSH keeps the first value of an option, so the pins above precede
    // the operator's arguments, and the default timeout follows them. Options
    // that need OpenSSH 8.7 or later are never pinned: validated arguments
    // cannot fork or skip the session, and a configuration that does so never
    // prints the readiness line, so the lease fails closed.
    // Unlike -o, the -A shorthand overwrites a previous ForwardAgent setting.
    cmd.args(["-T", "-R"])
        .arg(format!("{remote}:{local}"))
        .args(args)
        .args(["-o", "ConnectTimeout=5", "-a", "--", host])
        .arg(shell_join(
            "/bin/sh",
            &[
                "-c".into(),
                include_str!("lease.sh").into(),
                "sshpod-agent-lease".into(),
                remote,
            ],
        ));
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_percent_tokens_on_either_side_of_the_forward() -> Result<()> {
        for (remote, local) in [("/r/%h", "/l/s"), ("/r/s", "/l/%h")] {
            let error = lease_command("provider", &[], Path::new(remote), Path::new(local))
                .err()
                .context("accepted a forwarding path with percent tokens")?;
            assert!(error.to_string().contains("'%'"));
        }
        Ok(())
    }

    #[test]
    fn lease_pins_transport_before_operator_args_and_disables_agent_shorthand() -> Result<()> {
        let user = [
            "-A",
            "-o",
            "ForwardAgent=yes",
            "-o",
            "ForwardAgent yes",
            "-oControlPath=/other",
            "-oIdentityAgent=/another",
            "-i",
            "some identity",
        ]
        .map(str::to_owned);
        crate::provider::validate_ssh_args(&user)?;
        let cmd = lease_command(
            "provider",
            &user,
            Path::new("/remote/socket"),
            Path::new("/local/socket"),
        )?;
        let argv: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
        let (pinned, rest) = argv.split_at(
            argv.iter()
                .position(|s| s == "-A")
                .context("missing operator args")?,
        );
        for option in [
            "ControlPath=none",
            "ControlMaster=no",
            "ControlPersist=no",
            "ExitOnForwardFailure=yes",
            "ForwardAgent=no",
            "PermitLocalCommand=no",
            "StreamLocalBindMask=0111",
            "RequestTTY=no",
            "-T",
            "-R",
            "/remote/socket:/local/socket",
        ] {
            assert!(pinned.iter().any(|s| s == option), "{option}");
        }
        assert!(rest.iter().take(user.len()).eq(user.iter()));
        assert!(rest.windows(3).any(|w| w == ["-a", "--", "provider"]));
        assert!(!argv.iter().any(|s| s.starts_with("ClearAllForwardings")));
        Ok(())
    }

    #[test]
    fn lease_argv_runs_on_openssh_before_8_7_and_lets_the_operator_timeout_win() -> Result<()> {
        let user = ["-o", "ConnectTimeout=30", "-i", "key"].map(str::to_owned);
        let cmd = lease_command("host", &user, Path::new("/r.sock"), Path::new("/l.sock"))?;
        let argv: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
        let (script, argv) = argv.split_last().context("missing remote command")?;
        assert!(script.starts_with("/bin/sh -c "), "{script}");
        assert_eq!(
            argv,
            [
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "ControlPersist=no",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "StreamLocalBindUnlink=yes",
                "-o",
                "StreamLocalBindMask=0111",
                "-o",
                "PermitLocalCommand=no",
                "-o",
                "RequestTTY=no",
                "-o",
                "BatchMode=yes",
                "-T",
                "-R",
                "/r.sock:/l.sock",
                "-o",
                "ConnectTimeout=30",
                "-i",
                "key",
                "-o",
                "ConnectTimeout=5",
                "-a",
                "--",
                "host",
            ]
        );
        Ok(())
    }
}
