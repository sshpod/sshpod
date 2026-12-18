use std::{
    io::{self, Read, Write},
    os::fd::OwnedFd,
    process::{Output, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use super::{Bounded, CommandOutput, Executor, diagnostic};
use crate::provider::diagnostics::{Input, Stdout};

impl Executor {
    /// Stream stderr live and return at most `limit` bytes of stdout; more
    /// output fails. `input` goes to stdin and never to an argument vector.
    pub(crate) fn run_limited(
        &self,
        program: &str,
        args: &[String],
        input: Option<&[u8]>,
        limit: usize,
    ) -> Result<String> {
        let output = self.run_limited_status(program, args, input, limit)?;
        self.visible_result(program, output)
    }

    /// Stream stderr and retain a bounded result even when the command fails.
    pub(crate) fn run_limited_status(
        &self,
        program: &str,
        args: &[String],
        input: Option<&[u8]>,
        limit: usize,
    ) -> Result<CommandOutput> {
        let input = input.map_or(Input::Null, Input::Bytes);
        self.visible_status(None, program, args, Stdout::Limited(limit), input)
    }

    /// Like [`Executor::bounded_probe`], with `input` on stdin so private
    /// values never appear in a local or remote argument vector.
    pub(crate) fn bounded_probe_with_input(
        &self,
        program: &str,
        args: &[String],
        input: &[u8],
        operation: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Bounded> {
        let mut command = self.prompting_command(None, program, args, self.payload_prompts());
        let (reader, mut writer) = io::pipe().context("open provider input pipe")?;
        command.stdin(OwnedFd::from(reader));
        thread::scope(|scope| {
            // The probe kills the child at its deadline, which unblocks a
            // writer whose reader never consumed the input.
            let feeder = thread::Builder::new()
                .name("sshpod-provider-input".into())
                .spawn_scoped(scope, move || writer.write_all(input))
                .context("start the provider input writer")?;
            let outcome = self.bounded_command(command, operation, limit, timeout);
            let written = feeder
                .join()
                .map_err(|_| anyhow::anyhow!("provider input writer terminated"))?;
            let outcome = outcome?;
            // A failing process can close stdin before reporting its own error.
            if matches!(&outcome, Bounded::Completed(output) if output.status.success()) {
                written.context("send provider input")?;
            }
            Ok(outcome)
        })
    }

    /// Path protocols must retain whitespace and reject invalid UTF-8 themselves.
    pub(crate) fn run_bytes(&self, program: &str, args: &[String]) -> Result<Vec<u8>> {
        self.run_bytes_with_limit(
            program,
            args,
            64 * 1024,
            &format!(
                "invalid path-resolution output from provider {:?}: exceeds 64 KiB",
                self.name
            ),
        )
    }

    /// Read bytes without decoding, with a caller-specific bound and diagnostic.
    pub(crate) fn run_bytes_with_limit(
        &self,
        program: &str,
        args: &[String],
        limit: usize,
        limit_message: &str,
    ) -> Result<Vec<u8>> {
        let (stdout, exceeded) = self.run_bounded(program, args, limit)?;
        ensure!(!exceeded, "{limit_message}");
        Ok(stdout)
    }

    /// The stdout of a successful command, up to `limit` bytes, and whether
    /// it wrote more. A dropped connection is [`ProviderUnavailable`](super::ProviderUnavailable).
    pub(crate) fn run_bounded(
        &self,
        program: &str,
        args: &[String],
        limit: usize,
    ) -> Result<(Vec<u8>, bool)> {
        let (output, exceeded) = self.bounded_output(program, args, limit)?;
        if !output.status.success() {
            let failure = CommandOutput {
                status: output.status,
                stdout: String::new(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            };
            if let Some(error) = self.disconnected(&failure) {
                return Err(error.into());
            }
            bail!(
                "{program} failed on provider {:?} ({}): {}",
                self.name,
                failure.status,
                diagnostic(&failure)
            );
        }
        Ok((output.stdout, exceeded))
    }

    pub(crate) fn bounded_output(
        &self,
        program: &str,
        args: &[String],
        limit: usize,
    ) -> Result<(Output, bool)> {
        let mut child = self
            .command(None, program, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| self.execution_context(program))?;
        let stdout = child.stdout.take().context("missing provider stdout")?;
        let stderr = child.stderr.take().context("missing provider stderr")?;
        let (status, stdout, stderr) = thread::scope(|scope| -> Result<_> {
            let reader = scope.spawn(|| bounded_bytes(stderr, limit));
            let stdout = bounded_bytes(stdout, limit);
            let status = child.wait().context("wait for provider process")?;
            let stderr = reader
                .join()
                .map_err(|_| anyhow::anyhow!("provider output reader terminated"))?;
            Ok((status, stdout?, stderr?))
        })?;
        Ok((
            Output {
                status,
                stdout: stdout.0,
                stderr: stderr.0,
            },
            stdout.1 || stderr.1,
        ))
    }
}

fn bounded_bytes(mut stream: impl Read, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    stream
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    let exceeded = bytes.len() > limit;
    if exceeded {
        bytes.pop();
        // Drain without retaining excess bytes so both pipes can finish and an
        // SSH disconnect (255) still takes precedence over invalid framing.
        io::copy(&mut stream, &mut io::sink())?;
    }
    Ok((bytes, exceeded))
}
