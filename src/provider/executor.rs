use std::{
    io::Write,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use super::Provider;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CommandSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Executor {
    name: String,
    provider: Provider,
}

impl Executor {
    pub(crate) fn new(name: &str, provider: &Provider) -> Self {
        Self {
            name: name.to_owned(),
            provider: provider.clone(),
        }
    }

    pub(crate) fn provider_name(&self) -> &str {
        &self.name
    }

    pub(crate) fn provider(&self) -> &Provider {
        &self.provider
    }

    #[cfg(test)]
    fn command_spec(&self, program: &str, args: &[String]) -> CommandSpec {
        self.transport(program, args, None, false)
    }

    fn transport(
        &self,
        program: &str,
        args: &[String],
        directory: Option<&str>,
        tty: bool,
    ) -> CommandSpec {
        match &self.provider {
            Provider::Local { .. } => CommandSpec {
                program: program.to_owned(),
                args: args.to_vec(),
            },
            Provider::Ssh { host, ssh_args, .. } => {
                let mut remote = shell_join(program, args);
                if let Some(directory) = directory {
                    remote = format!("cd {} && {remote}", shell_quote(directory));
                }
                let mut args = ssh_args.clone();
                args.extend([
                    if tty { "-t" } else { "-T" }.to_owned(),
                    "--".to_owned(),
                    host.clone(),
                    remote,
                ]);
                CommandSpec {
                    program: "ssh".to_owned(),
                    args,
                }
            }
        }
    }

    /// Give an attached container subprocess a binary, full-duplex stream.
    pub(crate) fn stream(
        &self,
        args: &[String],
        socket: &std::net::TcpStream,
    ) -> Result<std::process::Child> {
        use std::os::fd::OwnedFd;
        let spec = self.transport(&self.provider.podman(), args, None, false);
        Command::new(spec.program)
            .args(spec.args)
            .stdin(OwnedFd::from(socket.try_clone()?))
            .stdout(OwnedFd::from(socket.try_clone()?))
            .stderr(Stdio::inherit())
            .spawn()
            .context("could not start port relay")
    }

    /// Git invokes this transport through a shell. Reuse the OpenSSH argv quoting rules.
    pub(crate) fn git_transport(&self) -> Result<String> {
        let Provider::Ssh { ssh_args, .. } = &self.provider else {
            bail!("sync needs an SSH provider")
        };
        Ok(shell_join("ssh", ssh_args))
    }

    /// Replace sshpod with the foreground client so descriptors, signals and
    /// the client's exit status go directly to the caller.
    pub(crate) fn session(&self, args: &[String], tty: bool) -> Result<()> {
        let spec = self.transport(&self.provider.podman(), args, None, tty);
        let error = Command::new(&spec.program).args(spec.args).exec();
        Err(error).with_context(|| format!("could not open session on provider {:?}", self.name))
    }

    pub(crate) fn environment(&self, key: &str) -> Result<Option<String>> {
        if matches!(self.provider, Provider::Local { .. }) {
            return match std::env::var(key) {
                Ok(value) => Ok(Some(value)),
                Err(std::env::VarError::NotPresent) => Ok(None),
                Err(error) => Err(error).context("host variable is not valid UTF-8"),
            };
        }
        let output = self.run_status("printenv", &[key.to_owned()])?;
        match output.status.code() {
            Some(0) => Ok(Some(
                output
                    .stdout
                    .strip_suffix('\n')
                    .unwrap_or(&output.stdout)
                    .to_owned(),
            )),
            Some(1) => Ok(None),
            _ => bail!(
                "cannot read host environment on provider {:?} ({})",
                self.name,
                output.status
            ),
        }
    }

    pub(crate) fn run_status(&self, program: &str, args: &[String]) -> Result<CommandOutput> {
        self.run_status_in(None, program, args)
    }

    pub(crate) fn run_status_in(
        &self,
        directory: Option<&str>,
        program: &str,
        args: &[String],
    ) -> Result<CommandOutput> {
        let spec = self.transport(program, args, directory, false);
        let mut command = Command::new(&spec.program);
        command.args(&spec.args).stdin(Stdio::null());
        if matches!(self.provider, Provider::Local { .. })
            && let Some(directory) = directory
        {
            command.current_dir(Path::new(directory));
        }
        let output = command.output().with_context(|| match self.provider {
            Provider::Local { .. } => {
                format!("could not execute {program:?} on provider {:?}", self.name)
            }
            Provider::Ssh { .. } => {
                format!("could not execute system SSH for provider {:?}", self.name)
            }
        })?;
        Ok(CommandOutput {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Feature installers can emit arbitrary output including secrets and large logs.
    pub(crate) fn run_quiet_status(&self, program: &str, args: &[String]) -> Result<ExitStatus> {
        let spec = self.transport(program, args, None, false);
        Command::new(spec.program)
            .args(spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("could not run {program:?} on provider {:?}", self.name))
    }

    /// Write into a provider-side directory already created with private permissions.
    /// Send the contents on stdin to keep config values out of process arguments.
    pub(crate) fn write_new_file(&self, path: &str, contents: &[u8]) -> Result<()> {
        let spec = self.transport(
            "sh",
            &[
                "-c".into(),
                r#"set -C; umask 077; cat > "$1""#.into(),
                "sh".into(),
                path.into(),
            ],
            None,
            false,
        );
        let mut child = Command::new(spec.program)
            .args(spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("open provider file writer")?;
        let written = child
            .stdin
            .take()
            .context("open file writer input")
            .and_then(|mut stdin| stdin.write_all(contents).context("send file contents"));
        let output = child
            .wait_with_output()
            .context("wait for provider file writer")?;
        ensure!(
            output.status.success(),
            "writing a new file on provider {:?} failed ({})",
            self.name,
            output.status
        );
        written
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
            if matches!(self.provider, Provider::Ssh { .. }) && output.status.code() == Some(255) {
                bail!(
                    "provider {:?} is unreachable: {}",
                    self.name,
                    diagnostic(&output)
                );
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

fn shell_join(program: &str, args: &[String]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(value: &str) -> String {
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
mod tests {
    use super::{Executor, shell_quote};
    use crate::provider::Provider;

    #[test]
    fn constructs_local_command() {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "podman".into(),
            },
        );
        let spec = executor.command_spec("podman", &["--version".to_owned()]);
        assert_eq!(spec.program, "podman");
        assert_eq!(spec.args, ["--version"]);
    }

    #[test]
    fn constructs_quoted_ssh_command() {
        let executor = Executor::new(
            "sandbox",
            &Provider::Ssh {
                host: "sandbox".to_owned(),
                podman: "podman".to_owned(),
                ssh_args: Vec::new(),
            },
        );
        let spec = executor.command_spec(
            "podman",
            &["create".to_owned(), "name with space".to_owned()],
        );
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            ["-T", "--", "sandbox", "podman create 'name with space'"]
        );
        assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
    }
}
