//! Provider-variable reads: shell-identifier names are fetched in one batched
//! round trip per operation, each name that starts with a digit in a call of
//! its own, and a failed read withholds both output streams.

use std::{io, process::ExitStatus};

use anyhow::{Context, Result, bail};

use super::{Executor, ProviderUnavailable};
use crate::provider::{
    Provider, environment,
    probe::{self, OutputLimitExceeded, ProbeOutput},
};

impl Executor {
    pub(crate) fn environment(&self, key: &str) -> Result<Option<String>> {
        if matches!(self.provider, Provider::Local { .. }) {
            return match std::env::var(key) {
                Ok(value) => Ok(Some(value)),
                Err(std::env::VarError::NotPresent) => Ok(None),
                Err(std::env::VarError::NotUnicode(_)) => {
                    bail!("host variable is not valid UTF-8")
                }
            };
        }
        if !self.environment.contains(key)? {
            // Every load prefetches the names it resolves, so a miss here means
            // the collector missed a reference. Read it now as a backstop so it
            // never reads as unset.
            self.fetch_environment(&[key])?;
        }
        self.environment.value(key)
    }

    /// Read every name not yet read in this operation: one round trip for the
    /// batch and one per name that starts with a digit.
    pub(crate) fn prefetch_environment<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        if matches!(self.provider, Provider::Local { .. }) {
            return Ok(());
        }
        let missing = self.environment.missing(names)?;
        if missing.is_empty() {
            return Ok(());
        }
        self.fetch_environment(&missing)
    }

    /// Batched names take one round trip; each name the batch cannot carry
    /// takes its own. Nothing is published unless every read succeeded.
    fn fetch_environment(&self, names: &[&str]) -> Result<()> {
        let request = environment::Request::new(names)?;
        let mut fetched = environment::Fetched::new(&self.name);
        if let Some(args) = request.script_arguments() {
            let (status, output) = self.read_environment("sh", &args)?;
            fetched.records(request.batched(), status, &output)?;
        }
        for name in request.direct() {
            let (status, output) = self.read_environment("printenv", &[(*name).to_owned()])?;
            fetched.direct(name, status, &output)?;
        }
        self.environment.publish(fetched.into_values())
    }

    fn read_environment(&self, program: &str, args: &[String]) -> Result<(ExitStatus, Vec<u8>)> {
        // SSH may prompt on the terminal for a password or key passphrase.
        self.environment_output(probe::run_binary(
            self.command(None, program, args),
            probe::ProcessGroup::Inherited,
            // A disconnect after a flood of output must still read as one.
            probe::Streams::new(probe::Overflow::Drain),
            environment::TIMEOUT,
            environment::MAX_OUTPUT_BYTES,
            &format!("{} on provider {:?}", environment::OPERATION, self.name),
            |_| false,
        ))
    }

    /// The status and output of a read that completed without a disconnect.
    /// Errors name the provider and the deadline or limit with a fixed
    /// explanation; neither output stream is included. An SSH disconnect
    /// (255) wins even after the output exceeded its limit.
    fn environment_output(
        &self,
        outcome: Result<ProbeOutput<Vec<u8>>>,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        let provider = &self.name;
        let withheld = environment::WITHHELD;
        let status = match outcome {
            Ok(ProbeOutput::Completed(status, output, _)) if !self.ssh_exited(status) => {
                return Ok((status, output));
            }
            Ok(ProbeOutput::Completed(status, ..)) => status,
            Ok(ProbeOutput::TimedOut(..)) => {
                return Err(io::Error::from(io::ErrorKind::TimedOut)).with_context(|| {
                    format!(
                        "reading variables on provider {provider:?} did not finish within {} seconds; {withheld}",
                        environment::TIMEOUT.as_secs()
                    )
                });
            }
            // `Overflow::Drain` reports excess output as an error, never `Exceeded`.
            Ok(ProbeOutput::Matched | ProbeOutput::Exceeded(_)) => {
                bail!("internal error: reading variables on provider {provider:?} ended early")
            }
            Err(error) => {
                return match error
                    .downcast_ref::<OutputLimitExceeded>()
                    .and_then(OutputLimitExceeded::status)
                {
                    Some(status) if self.ssh_exited(status) => {
                        Err(self.unreachable_reading(status).into())
                    }
                    _ => Err(error),
                };
            }
        };
        Err(self.unreachable_reading(status).into())
    }

    fn unreachable_reading(&self, status: ExitStatus) -> ProviderUnavailable {
        ProviderUnavailable {
            provider: self.name.clone(),
            detail: format!(
                "reading provider variables failed ({status}); {}",
                environment::WITHHELD
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Executor;
    use crate::provider::{Provider, ProviderUnavailable, environment::Fetched, probe};

    #[test]
    fn environment_read_failures_withhold_both_output_streams() -> anyhow::Result<()> {
        use std::{process::Command, time::Duration};

        use anyhow::Context;

        let executor = Executor::new(
            "sandbox",
            &Provider::Ssh {
                host: "sandbox".to_owned(),
                podman: "podman".to_owned(),
                ssh_args: Vec::new(),
            },
        );
        let sentinel = "printf SENTINEL_VALUE; printf SENTINEL_VALUE >&2";
        for (script, expected, unreachable) in [
            (
                format!("{sentinel}; exit 42"),
                "reading variables on provider \"sandbox\" failed (exit status: 42); its output is withheld",
                false,
            ),
            (
                format!("{sentinel}; exec sleep 30"),
                "reading variables on provider \"sandbox\" did not finish within 30 seconds",
                false,
            ),
            (
                format!("{sentinel}; exit 255"),
                "reading provider variables failed (exit status: 255); its output is withheld",
                true,
            ),
            (
                format!("{sentinel}; printf '%8192s' ''; exit 255"),
                "reading provider variables failed (exit status: 255)",
                true,
            ),
            (
                format!("{sentinel}; printf '%8192s' ''"),
                "read returned too much output",
                false,
            ),
        ] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", &script]);
            // Shorter limits than the real read's 1 MiB and 30 seconds.
            let outcome = probe::run_binary(
                command,
                probe::ProcessGroup::Inherited,
                probe::Streams::new(probe::Overflow::Drain),
                Duration::from_millis(300),
                64,
                "read",
                |_| false,
            );
            let error = executor
                .environment_output(outcome)
                .and_then(|(status, output)| Fetched::new("sandbox").records(&[], status, &output))
                .err()
                .context("the read must fail")?;
            let text = format!("{error:#}");
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains("SENTINEL_VALUE"), "{text}");
            assert_eq!(
                error.downcast_ref::<ProviderUnavailable>().is_some(),
                unreachable,
                "{text}"
            );
        }
        Ok(())
    }
}
