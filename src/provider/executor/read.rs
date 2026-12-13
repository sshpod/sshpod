//! Trusted path discovery and bounded output whose contents may hold secrets.

use std::{process::ExitStatus, time::Duration};

use anyhow::{Result, bail};

use super::{Executor, ProbeOutput, Provider, ProviderUnavailable, WithheldOutput, probe};
use crate::provider::Deadline;

/// How long one file read may take, SSH authentication included.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct PathOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
}

// Paths are positional arguments transported by the executor's quoting
// boundary. Resolve utilities only through system directories, never a
// checkout-relative PATH.
// Keep test as a builtin: exec would search for an external program.
const DISCOVER: &str = r#"
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
cd -- "$1" || exit 2
shift
case "$1" in
    test) shift; test "$@";;
    *) exec "$@";;
esac
"#;

impl Executor {
    pub(crate) fn read_disconnected(&self, operation: &str) -> ProviderUnavailable {
        ProviderUnavailable {
            provider: self.name.clone(),
            detail: format!("{operation} (exit status: 255)"),
        }
    }

    /// Discovery never reports provider stderr, including failed test probes.
    pub(crate) fn path_probe(
        &self,
        source: &str,
        program: &str,
        args: &[String],
        limit: usize,
        operation: &str,
    ) -> Result<PathOutput> {
        let mut command_args = vec![
            "-c".into(),
            DISCOVER.into(),
            "sshpod-discovery".into(),
            source.into(),
            program.into(),
        ];
        command_args.extend_from_slice(args);
        match self.withheld_output("/bin/sh", &command_args, operation, limit, READ_TIMEOUT)? {
            WithheldOutput::Completed(status, stdout) => Ok(PathOutput { status, stdout }),
            WithheldOutput::Exceeded => bail!("{operation} exceeds the {} KiB limit", limit / 1024),
            WithheldOutput::TimedOut => bail!("{operation} timed out on provider {:?}", self.name),
            WithheldOutput::Disconnected => Err(self.read_disconnected(operation).into()),
        }
    }
    /// Run a read-only command whose output may hold secrets, bounded by
    /// `limit` bytes of stdout and `timeout`. Errors name the operation only.
    /// SSH stays in the caller's process group so it can still prompt on the
    /// terminal; a killed client may leave the remote command running.
    pub(crate) fn withheld_output<'a>(
        &self,
        program: &str,
        args: &[String],
        operation: &str,
        limit: usize,
        timeout: impl Into<Deadline<'a>>,
    ) -> Result<WithheldOutput> {
        self.capture_command(
            self.command(None, program, args),
            operation,
            limit,
            timeout.into(),
        )
    }

    pub(crate) fn capture_session_probe(
        &self,
        args: &[String],
        file: Option<super::PrivateFile<'_>>,
        limit: usize,
        timeout: Duration,
    ) -> Result<WithheldOutput> {
        let (args, inherited) = self.session_arguments(args, file)?;
        let mut command = self.command(None, &self.provider.podman(), &args);
        if let Some(file) = inherited {
            file.attach(&mut command);
        }
        self.capture_command(command, "Git identity probe", limit, timeout.into())
    }

    fn capture_command(
        &self,
        command: std::process::Command,
        operation: &str,
        limit: usize,
        timeout: Deadline<'_>,
    ) -> Result<WithheldOutput> {
        let group = match self.provider {
            Provider::Local { .. } => probe::ProcessGroup::Isolated,
            Provider::Ssh { .. } => probe::ProcessGroup::Inherited,
        };
        let label = format!("{operation} on provider {:?}", self.name);
        Ok(
            match probe::run_binary(
                command,
                group,
                probe::Streams::new(probe::Overflow::Stop).discarding_stderr(),
                timeout,
                limit,
                &label,
                |_| false,
            )? {
                ProbeOutput::Completed(status, ..) if self.ssh_exited(status) => {
                    WithheldOutput::Disconnected
                }
                ProbeOutput::Completed(status, bytes, _) => {
                    WithheldOutput::Completed(status, bytes)
                }
                ProbeOutput::TimedOut(..) => WithheldOutput::TimedOut,
                ProbeOutput::Exceeded(_) => WithheldOutput::Exceeded,
                ProbeOutput::Matched => bail!("unexpected early completion of {label}"),
            },
        )
    }
}
