use std::{
    fmt, io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::progress::{self, Level};

use super::{
    Provider,
    diagnostics::{self, Input, Stdout},
    environment::{BoundEnvironment, EnvironmentSnapshot},
    private_file::{Inherited, PrivateFile},
    probe::{self, ProbeOutput},
};

mod bounded;
mod read;
mod variables;

/// The status of an SSH command whose working directory cannot be entered:
/// what dash exits with, never 1, which `test` uses for a false result.
const DIRECTORY_FAILED: u8 = 2;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CommandSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
}

/// How a command whose output may hold secrets ended. Only a completed
/// command's stdout is returned; stderr goes to `/dev/null` and is never read.
pub(crate) enum WithheldOutput {
    Completed(ExitStatus, Vec<u8>),
    TimedOut,
    /// Stdout passed the limit; the command was killed.
    Exceeded,
    /// The SSH connection failed or dropped.
    Disconnected,
}

#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Whether OpenSSH may prompt for a password, passphrase, or host key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Prompts {
    Allowed,
    /// stdin carries a payload that an answer to a prompt would consume.
    Refused,
}

impl Prompts {
    /// OpenSSH prompts on /dev/tty and, without a controlling terminal, reads
    /// the answer from stdin, so a payload there could be sent as a password
    /// or a host-key answer. With a terminal it never reads stdin, which keeps
    /// interactive password authentication working.
    fn for_payload(terminal: impl FnOnce() -> bool) -> Self {
        if terminal() {
            Self::Allowed
        } else {
            Self::Refused
        }
    }
}

/// Probe the same device OpenSSH prompts on, opened the same way.
fn controlling_terminal() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .is_ok()
}

/// The outcome of [`Executor::bounded_probe`].
pub(crate) enum Bounded {
    Completed(CommandOutput),
    TimedOut,
}

#[derive(Clone, Debug)]
pub(crate) struct ProviderUnavailable {
    provider: String,
    detail: String,
}

impl fmt::Display for ProviderUnavailable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "provider {:?} is unreachable: {}",
            self.provider, self.detail
        )
    }
}

impl std::error::Error for ProviderUnavailable {}

#[derive(Clone, Debug)]
pub(crate) struct Executor {
    name: String,
    provider: Provider,
    noninteractive: bool,
    environment: EnvironmentSnapshot,
}

impl Executor {
    pub(crate) fn new(name: &str, provider: &Provider) -> Self {
        progress::emit(
            Level::Debug,
            format_args!("[{name}] Using {} provider", provider.kind()),
        );
        Self {
            name: name.to_owned(),
            provider: provider.clone(),
            noninteractive: false,
            environment: EnvironmentSnapshot::default(),
        }
    }

    /// Continue an operation whose provider variables were already read. They
    /// are discarded, and read again when needed, unless they came from this
    /// exact provider record.
    pub(crate) fn with_environment(mut self, environment: BoundEnvironment) -> Self {
        if let Some(snapshot) = environment.values_for(&self.name, &self.provider) {
            self.environment = snapshot;
        }
        self
    }

    pub(crate) fn bound_environment(&self) -> BoundEnvironment {
        BoundEnvironment::new(
            self.name.clone(),
            self.provider.clone(),
            self.environment.clone(),
        )
    }

    pub(crate) fn disconnected(&self, output: &CommandOutput) -> Option<ProviderUnavailable> {
        self.ssh_exited(output.status).then(|| ProviderUnavailable {
            provider: self.name.clone(),
            detail: diagnostic(output).to_owned(),
        })
    }

    /// A dropped SSH connection during `operation`, with fixed text: remote
    /// stderr can quote repository paths or other provider output.
    pub(crate) fn connection_lost(
        &self,
        status: ExitStatus,
        operation: &str,
    ) -> Option<ProviderUnavailable> {
        self.ssh_exited(status).then(|| ProviderUnavailable {
            provider: self.name.clone(),
            detail: format!("the SSH connection failed during {operation} ({status})"),
        })
    }

    /// OpenSSH exits 255 when the connection fails or drops.
    fn ssh_exited(&self, status: ExitStatus) -> bool {
        matches!(self.provider, Provider::Ssh { .. }) && status.code() == Some(255)
    }

    pub(crate) fn noninteractive(mut self) -> Self {
        self.noninteractive = true;
        self
    }

    pub(crate) fn probe_command(&self, program: &str, args: &[String]) -> Command {
        let mut command = self.command(None, program, args);
        command.stderr(Stdio::null());
        command
    }

    pub(crate) fn provider_name(&self) -> &str {
        &self.name
    }

    pub(crate) fn provider(&self) -> &Provider {
        &self.provider
    }

    pub(crate) fn progress(&self, message: fmt::Arguments<'_>) {
        progress::emit(Level::Info, format_args!("[{}] {message}", self.name));
    }

    pub(crate) fn completed(&self, message: fmt::Arguments<'_>) {
        progress::emit(Level::Done, format_args!("[{}] {message}", self.name));
    }

    #[cfg(test)]
    fn command_spec(&self, program: &str, args: &[String]) -> CommandSpec {
        self.transport(program, args, None, false, Prompts::Allowed)
    }

    /// Prompts for a command whose stdin carries a payload sshpod writes.
    fn payload_prompts(&self) -> Prompts {
        match self.provider {
            Provider::Local { .. } => Prompts::Allowed,
            Provider::Ssh { .. } => Prompts::for_payload(controlling_terminal),
        }
    }

    fn transport(
        &self,
        program: &str,
        args: &[String],
        directory: Option<&str>,
        tty: bool,
        prompts: Prompts,
    ) -> CommandSpec {
        match &self.provider {
            Provider::Local { .. } => CommandSpec {
                program: program.to_owned(),
                args: args.to_vec(),
            },
            Provider::Ssh { host, ssh_args, .. } => {
                let mut remote = shell_join(program, args);
                if let Some(directory) = directory {
                    remote = format!(
                        "cd {} || exit {DIRECTORY_FAILED}; {remote}",
                        shell_quote(directory)
                    );
                }
                let mut args = self.ssh_connection_args(host, ssh_args, tty, prompts);
                args.push(remote);
                CommandSpec {
                    program: "ssh".to_owned(),
                    args,
                }
            }
        }
    }

    /// The regular non-TTY connection prefix, before an operation's remote command.
    pub(crate) fn ssh_connection(&self) -> Option<Vec<String>> {
        let Provider::Ssh { host, ssh_args, .. } = &self.provider else {
            return None;
        };
        Some(self.ssh_connection_args(host, ssh_args, false, Prompts::Allowed))
    }

    fn ssh_connection_args(
        &self,
        host: &str,
        configured: &[String],
        tty: bool,
        prompts: Prompts,
    ) -> Vec<String> {
        let mut args = Vec::new();
        if self.noninteractive {
            args.extend(
                [
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    "UpdateHostKeys=no",
                    "-o",
                    "PermitLocalCommand=no",
                    "-o",
                    "ClearAllForwardings=yes",
                ]
                .map(str::to_owned),
            );
        } else if prompts == Prompts::Refused {
            // Placed before sshArgs: OpenSSH keeps the first value.
            args.extend(["-o", "BatchMode=yes"].map(str::to_owned));
        }
        args.extend_from_slice(configured);
        // Bound dead transports; explicit sshArgs take precedence.
        args.extend(
            [
                "-oConnectTimeout=10",
                "-oServerAliveInterval=15",
                "-oServerAliveCountMax=3",
                if tty { "-t" } else { "-T" },
                "--",
                host,
            ]
            .map(str::to_owned),
        );
        args
    }

    /// Give an attached container subprocess a binary, full-duplex stream.
    pub(crate) fn stream(
        &self,
        args: &[String],
        socket: &std::net::TcpStream,
    ) -> Result<std::process::Child> {
        use std::os::fd::OwnedFd;
        let spec = self.transport(&self.provider.podman(), args, None, false, Prompts::Allowed);
        Command::new(spec.program)
            .args(spec.args)
            .stdin(OwnedFd::from(socket.try_clone()?))
            .stdout(OwnedFd::from(socket.try_clone()?))
            .stderr(Stdio::inherit())
            .spawn()
            .context("could not start port relay")
    }

    /// Run the foreground client with the caller's stdio and exit status.
    /// Private files require child-only descriptor setup and a supervisor;
    /// other sessions can replace sshpod directly.
    pub(crate) fn session(
        &self,
        args: &[String],
        tty: bool,
        file: Option<PrivateFile<'_>>,
    ) -> Result<()> {
        let (args, inherited) = self.session_arguments(args, file)?;
        let spec = self.transport(&self.provider.podman(), &args, None, tty, Prompts::Allowed);
        let mut command = Command::new(&spec.program);
        command.args(spec.args);
        if let Some(file) = inherited {
            return super::session::run(command, file)
                .with_context(|| format!("could not open session on provider {:?}", self.name));
        }
        let error = command.exec();
        Err(error).with_context(|| format!("could not open session on provider {:?}", self.name))
    }

    pub(crate) fn session_lines(
        &self,
        args: &[String],
        file: Option<PrivateFile<'_>>,
        timeout: std::time::Duration,
        limit: usize,
        receive: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let (args, inherited) = self.session_arguments(args, file)?;
        let (group, prompts) = if controlling_terminal() {
            (probe::ProcessGroup::Inherited, Prompts::Allowed)
        } else {
            (probe::ProcessGroup::Isolated, Prompts::Refused)
        };
        let spec = self.transport(&self.provider.podman(), &args, None, false, prompts);
        let mut command = Command::new(spec.program);
        command.args(spec.args);
        if let Some(file) = inherited {
            file.attach(&mut command);
        }
        let status = probe::lines::run(command, group, timeout, limit, receive)?;
        if self.ssh_exited(status) {
            return Err(self.read_disconnected("monitor workspace health").into());
        }
        ensure!(status.success(), "sshpod-agent monitor failed ({status})");
        Ok(())
    }

    /// Keep the client process available to retire a private staging lease.
    pub(crate) fn wait_for_binary_session(&self, args: &[String]) -> Result<ExitStatus> {
        let spec = self.transport(&self.provider.podman(), args, None, false, Prompts::Allowed);
        let mut command = Command::new(spec.program);
        command.args(spec.args);
        super::session::wait(command)
            .with_context(|| format!("could not open session on provider {:?}", self.name))
    }

    /// A local session reads the private file through an inherited descriptor
    /// that is already unlinked, so nothing remains on disk once sshpod execs.
    /// SSH sessions own stdin and cannot receive a file this way.
    fn session_arguments(
        &self,
        args: &[String],
        file: Option<PrivateFile<'_>>,
    ) -> Result<(Vec<String>, Option<Inherited>)> {
        let Some(file) = file else {
            return Ok((args.to_vec(), None));
        };
        ensure!(
            matches!(self.provider, Provider::Local { .. }),
            "internal error: an SSH session cannot receive a private file"
        );
        let (args, inherited) = file.inherited(args)?;
        Ok((args, Some(inherited)))
    }

    pub(crate) fn run_status(&self, program: &str, args: &[String]) -> Result<CommandOutput> {
        self.run_status_in(None, program, args)
    }

    pub(crate) fn timed_output(
        &self,
        program: &str,
        args: &[String],
        operation: &str,
        limit: usize,
        timeout: std::time::Duration,
        accepted: impl FnOnce(ExitStatus) -> bool,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        let label = format!("{operation} on provider {:?}", self.name);
        match probe::run_binary(
            self.command(None, program, args),
            probe::ProcessGroup::Isolated,
            probe::Streams::new(probe::Overflow::Stop),
            timeout,
            limit,
            &label,
            |_| false,
        )? {
            ProbeOutput::Completed(status, bytes, _) if accepted(status) => Ok((status, bytes)),
            ProbeOutput::Completed(status, _, stderr) => {
                let diagnostic = stderr.trim_end_matches('\n').escape_debug();
                if self.ssh_exited(status) {
                    return Err(ProviderUnavailable {
                        provider: self.name.clone(),
                        detail: format!("{operation} ({status}): {diagnostic}"),
                    }
                    .into());
                }
                bail!("{label} failed ({status}): {diagnostic}")
            }
            ProbeOutput::TimedOut(_, stderr) => Err(io::Error::from(io::ErrorKind::TimedOut))
                .with_context(|| {
                    format!(
                        "{label} timed out: {}",
                        stderr.trim_end_matches('\n').escape_debug()
                    )
                }),
            ProbeOutput::Exceeded(_) => bail!("{label} returned too much output"),
            ProbeOutput::Matched => bail!("unexpected early completion reading provider output"),
        }
    }

    /// Whether a private file of `len` bytes can reach a command on this
    /// provider. A local command reads an unlinked file of any size; an SSH
    /// provider receives it on stdin, which sshpod bounds.
    pub(crate) fn private_file_fits(&self, len: usize) -> bool {
        match self.provider {
            Provider::Local { .. } => true,
            Provider::Ssh { .. } => super::private_file::fits_remote(len),
        }
    }

    /// Run a short command within `timeout`. The child stays in the caller's
    /// process group so SSH can still prompt on the terminal. Output beyond
    /// `limit` fails, and a dropped SSH connection is [`ProviderUnavailable`]
    /// even after a flood of output. Its diagnostic names only the operation
    /// and status, never remote output. A command that times out may still
    /// have taken effect.
    pub(crate) fn bounded_probe(
        &self,
        program: &str,
        args: &[String],
        operation: &str,
        limit: usize,
        timeout: std::time::Duration,
    ) -> Result<Bounded> {
        self.bounded_command(self.command(None, program, args), operation, limit, timeout)
    }

    fn bounded_command(
        &self,
        command: Command,
        operation: &str,
        limit: usize,
        timeout: std::time::Duration,
    ) -> Result<Bounded> {
        let label = format!("{operation} on provider {:?}", self.name);
        let outcome = probe::run_binary(
            command,
            probe::ProcessGroup::Inherited,
            probe::Streams::new(probe::Overflow::Drain),
            timeout,
            limit,
            &label,
            |_| false,
        );
        match outcome {
            Ok(ProbeOutput::Completed(status, _, _)) if self.ssh_exited(status) => {
                Err(ProviderUnavailable {
                    provider: self.name.clone(),
                    detail: format!("{operation} ({status})"),
                }
                .into())
            }
            Ok(ProbeOutput::Completed(status, stdout, stderr)) => {
                Ok(Bounded::Completed(CommandOutput {
                    status,
                    stdout: String::from_utf8_lossy(&stdout).into_owned(),
                    stderr,
                }))
            }
            Ok(ProbeOutput::TimedOut(..)) => Ok(Bounded::TimedOut),
            // `Overflow::Drain` reports excess output as an error, never `Exceeded`.
            Ok(ProbeOutput::Matched | ProbeOutput::Exceeded(_)) => {
                bail!("internal error: {label} ended early")
            }
            Err(error) => match error
                .downcast_ref::<probe::OutputLimitExceeded>()
                .and_then(probe::OutputLimitExceeded::status)
            {
                Some(status) if self.ssh_exited(status) => Err(ProviderUnavailable {
                    provider: self.name.clone(),
                    detail: format!("{operation} ({status})"),
                }
                .into()),
                _ => Err(error),
            },
        }
    }

    /// Capture stdout with a size bound and a deadline, leaving the exit
    /// status and diagnostics to the caller. Output that can carry resolved
    /// secrets must not be echoed, so nothing here formats stderr. SSH stays in
    /// the caller's process group so it can still prompt on the terminal.
    pub(crate) fn timed_capture_in(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
        limit: usize,
        timeout: std::time::Duration,
        operation: &str,
    ) -> Result<ProbeOutput<Vec<u8>>> {
        let group = match self.provider {
            Provider::Local { .. } => probe::ProcessGroup::Isolated,
            Provider::Ssh { .. } => probe::ProcessGroup::Inherited,
        };
        probe::run_binary(
            self.command(directory, program, args),
            group,
            probe::Streams::new(probe::Overflow::Stop).discarding_stderr(),
            timeout,
            limit,
            operation,
            |_| false,
        )
    }

    /// Like [`Self::timed_capture_in`], for Compose image identity whose stderr
    /// can carry resolved secrets yet must not run unbounded.
    /// Stderr is read and dropped against its own budget, so an SSH banner or
    /// a backend warning never competes with a small stdout limit.
    pub(crate) fn timed_private_capture(
        &self,
        program: &str,
        args: &[String],
        limit: usize,
        timeout: std::time::Duration,
        operation: &str,
    ) -> Result<ProbeOutput<Vec<u8>>> {
        const STDERR_BUDGET: usize = 1024 * 1024;
        let group = match self.provider {
            Provider::Local { .. } => probe::ProcessGroup::Isolated,
            Provider::Ssh { .. } => probe::ProcessGroup::Inherited,
        };
        probe::run_binary(
            self.command(None, program, args),
            group,
            probe::Streams::new(probe::Overflow::Stop).counting_stderr(STDERR_BUDGET),
            timeout,
            limit,
            operation,
            |_| false,
        )
    }

    pub(crate) fn run_status_in(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
    ) -> Result<CommandOutput> {
        let output = self
            .command(directory, program, args)
            .output()
            .with_context(|| self.execution_context(program))?;
        Ok(CommandOutput {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Stream provisioning output to diagnostics without buffering it.
    pub(crate) fn run_logged(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
    ) -> Result<()> {
        self.run_visible(directory, program, args, Stdout::Diagnostics, Input::Null)?;
        Ok(())
    }

    /// Stream diagnostics while supplying a configuration document on stdin.
    pub(crate) fn run_logged_with_input(
        &self,
        directory: &str,
        program: &str,
        args: &[String],
        input: &[u8],
    ) -> Result<()> {
        self.run_visible(
            Some(directory),
            program,
            args,
            Stdout::Diagnostics,
            Input::Bytes(input),
        )?;
        Ok(())
    }

    /// Keep stdout available as a machine-readable result and stream stderr.
    pub(crate) fn run_with_live_stderr(&self, program: &str, args: &[String]) -> Result<String> {
        self.run_visible(None, program, args, Stdout::Result, Input::Null)
    }

    /// Like [`Self::run_logged`], with private file contents kept out of argv.
    pub(crate) fn run_logged_private(
        &self,
        program: &str,
        args: &[String],
        file: PrivateFile<'_>,
    ) -> Result<()> {
        let output = self.private_status(program, args, file, Stdout::Diagnostics)?;
        self.visible_result(program, output)?;
        Ok(())
    }

    /// Stream stderr with a private file, leaving exit status interpretation to the caller.
    pub(crate) fn run_with_live_stderr_private_status(
        &self,
        program: &str,
        args: &[String],
        file: PrivateFile<'_>,
    ) -> Result<CommandOutput> {
        self.private_status(program, args, file, Stdout::Result)
    }

    /// Keep only the machine-readable result when either diagnostic stream
    /// could include private inputs.
    pub(crate) fn run_with_redacted_diagnostics(
        &self,
        program: &str,
        args: &[String],
        file: Option<PrivateFile<'_>>,
        message: &'static str,
    ) -> Result<CommandOutput> {
        let stdout = Stdout::RedactedResult(message);
        match file {
            Some(file) => self.private_status(program, args, file, stdout),
            None => self.visible_status(None, program, args, stdout, Input::Null),
        }
    }

    /// Locally, Podman reads an already unlinked file through an inherited
    /// descriptor, so nothing named is left behind even if sshpod is killed.
    /// Over SSH, a fixed wrapper receives it on stdin.
    fn private_status(
        &self,
        program: &str,
        args: &[String],
        file: PrivateFile<'_>,
        stdout: Stdout,
    ) -> Result<CommandOutput> {
        match self.provider {
            Provider::Local { .. } => {
                let (args, inherited) = file.inherited(args)?;
                self.visible_status(None, program, &args, stdout, Input::Inherited(inherited))
            }
            Provider::Ssh { .. } => {
                let args = file.remote_arguments(program, args)?;
                self.visible_status(None, "sh", &args, stdout, Input::Bytes(file.contents))
            }
        }
    }

    fn run_visible(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
        stdout: Stdout,
        input: Input<'_>,
    ) -> Result<String> {
        let output = self.visible_status(directory, program, args, stdout, input)?;
        self.visible_result(program, output)
    }

    fn visible_result(&self, program: &str, output: CommandOutput) -> Result<String> {
        if !output.status.success() {
            bail!(
                "{program} failed on provider {:?} ({}): {}",
                self.name,
                output.status,
                diagnostic(&output)
            );
        }
        Ok(output.stdout)
    }

    fn visible_status(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
        stdout: Stdout,
        input: Input<'_>,
    ) -> Result<CommandOutput> {
        let prompts = match input {
            Input::Bytes(_) => self.payload_prompts(),
            Input::Null | Input::Inherited(_) => Prompts::Allowed,
        };
        let command = self.prompting_command(directory, program, args, prompts);
        let (output, tail) = diagnostics::output(command, stdout, input)
            .with_context(|| self.execution_context(program))?;
        Ok(CommandOutput {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            stderr: tail,
        })
    }

    /// Stream stderr but leave exit status interpretation to the caller.
    pub(crate) fn run_with_live_stderr_status(
        &self,
        program: &str,
        args: &[String],
    ) -> Result<CommandOutput> {
        self.visible_status(None, program, args, Stdout::Result, Input::Null)
    }

    fn command(&self, directory: Option<&str>, program: &str, args: &[String]) -> Command {
        self.prompting_command(directory, program, args, Prompts::Allowed)
    }

    fn prompting_command(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
        prompts: Prompts,
    ) -> Command {
        let spec = self.transport(program, args, directory, false, prompts);
        let mut command = Command::new(&spec.program);
        command.args(&spec.args).stdin(Stdio::null());
        if matches!(self.provider, Provider::Local { .. })
            && let Some(directory) = directory
        {
            command.current_dir(Path::new(directory));
        }
        command
    }

    fn execution_context(&self, program: &str) -> String {
        match self.provider {
            Provider::Local { .. } => {
                format!("could not execute {program:?} on provider {:?}", self.name)
            }
            Provider::Ssh { .. } => {
                format!("could not execute system SSH for provider {:?}", self.name)
            }
        }
    }

    pub(crate) fn timed_quiet_status(
        &self,
        program: &str,
        args: &[String],
        timeout: std::time::Duration,
    ) -> Result<ExitStatus> {
        let group = match self.provider {
            Provider::Local { .. } => probe::ProcessGroup::Isolated,
            Provider::Ssh { .. } => probe::ProcessGroup::Inherited,
        };
        probe::quiet_status(self.command(None, program, args), group, timeout)
            .with_context(|| self.execution_context(program))
    }

    /// Feature installers can emit arbitrary output including secrets and large logs.
    pub(crate) fn run_quiet_status(&self, program: &str, args: &[String]) -> Result<ExitStatus> {
        let spec = self.transport(program, args, None, false, Prompts::Allowed);
        Command::new(spec.program)
            .args(spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("could not run {program:?} on provider {:?}", self.name))
    }

    pub(crate) fn private_conversation(
        &self,
        program: &str,
        args: &[String],
    ) -> Result<super::Conversation> {
        let spec = self.transport(program, args, None, false, self.payload_prompts());
        let mut command = Command::new(spec.program);
        command.args(spec.args);
        let group = match self.provider {
            Provider::Local { .. } => probe::ProcessGroup::Isolated,
            Provider::Ssh { .. } => probe::ProcessGroup::Inherited,
        };
        super::Conversation::start(command, group)
    }

    /// Send private configuration on stdin and return a bounded diagnostic
    /// tail for classification. Both child streams can contain secrets.
    pub(crate) fn private_diagnostics(
        &self,
        program: &str,
        args: &[String],
        contents: &[u8],
    ) -> Result<(ExitStatus, String)> {
        let command = self.prompting_command(None, program, args, self.payload_prompts());
        let (output, tail) =
            diagnostics::output(command, Stdout::PrivateDiagnostics, Input::Bytes(contents))
                .with_context(|| self.execution_context(program))?;
        Ok((output.status, tail))
    }

    pub(crate) fn run(&self, program: &str, args: &[String]) -> Result<String> {
        self.run_in(None, program, args)
    }

    pub(crate) fn run_in(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
    ) -> Result<String> {
        let output = self.run_status_in(directory, program, args)?;
        if !output.status.success() {
            if let Some(error) = self.disconnected(&output) {
                return Err(error.into());
            }
            bail!(
                "{program} failed on provider {:?} ({}): {}",
                self.name,
                output.status,
                diagnostic(&output)
            );
        }
        Ok(output.stdout.trim().to_owned())
    }
}

fn diagnostic(output: &CommandOutput) -> &str {
    let stderr = output.stderr.trim();
    if stderr.is_empty() {
        "no diagnostic output"
    } else {
        stderr
    }
}

pub(super) fn shell_join(program: &str, args: &[String]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quote one word for a POSIX shell, locally or on an SSH provider.
pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'/' | b'.' | b'_' | b'-' | b':' | b'@' | b'=' | b',')
        })
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

#[cfg(test)]
#[path = "executor_tests.rs"]
mod tests;
