use std::{
    io::{self, Read},
    process::{Output, Stdio},
    thread,
};

use anyhow::{Context, Result, bail, ensure};

use super::{CommandOutput, Executor, diagnostic};

impl Executor {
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
