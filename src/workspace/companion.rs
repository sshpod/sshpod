//! Run the pinned companion as a workspace's container session user.

use std::{collections::BTreeMap, io, thread, time::Duration};

use anyhow::{Context, Result, bail};

use crate::{
    companion::{
        cache,
        container_stage::{self, StagedBinary},
        provider_stage,
        telemetry::{self, HealthSnapshot},
    },
    config::CompanionConfig,
    podman::{self, ManagedContainer, SessionIo},
    provider::{Executor, WithheldOutput},
};

const WORKSPACE_FOLDER: &str = "SSHPOD_WORKSPACE_FOLDER";

pub(super) struct CompanionSession<'a> {
    pub(super) executor: &'a Executor,
    pub(super) container: &'a ManagedContainer,
    pub(super) user: Option<&'a str>,
    pub(super) folder: &'a str,
    pub(super) release: Option<&'a CompanionConfig>,
}

impl CompanionSession<'_> {
    fn stage(&self) -> Result<StagedBinary> {
        let arch = container_stage::detect_arch(
            self.executor,
            &self.container.id,
            self.container.image(),
        )?;
        let default = CompanionConfig::default();
        let client = cache::acquire(self.release.unwrap_or(&default), arch)?;
        let provider = provider_stage::stage(self.executor, &client)?;
        Ok(container_stage::stage(
            &provider,
            &self.container.id,
            self.user,
        )?)
    }

    pub(super) fn execute(
        &self,
        command: Option<&[String]>,
        monitor: Option<&telemetry::monitor::Options>,
        env: BTreeMap<String, Option<String>>,
    ) -> Result<()> {
        match monitor {
            Some(options) => self.monitor(options, env),
            None => self.run(command.context("missing sshpod-agent command")?, env),
        }
    }

    fn run(&self, command: &[String], mut env: BTreeMap<String, Option<String>>) -> Result<()> {
        env.insert(WORKSPACE_FOLDER.into(), Some(self.folder.to_owned()));
        podman::warn_exposed(podman::assigned_environment(&env));
        let staged = self.stage()?;
        let args = staged.execution_args(command);
        let result = podman::session(
            self.executor,
            &self.container.id,
            self.folder,
            self.user,
            &env,
            &args,
            SessionIo::Binary,
        );
        // A successful exec transfers cleanup to the ephemeral wrapper.
        self.cleanup_on_failure(&staged, result)
    }

    fn monitor(
        &self,
        options: &crate::companion::telemetry::monitor::Options,
        mut env: BTreeMap<String, Option<String>>,
    ) -> Result<()> {
        let args = options.arguments()?;
        let host = crate::provider::facts::host_capacity(&self.executor.clone().noninteractive());
        let previous = if options.once {
            let sample = self.snapshot()?;
            thread::sleep(Duration::from_millis(250));
            Some(sample)
        } else {
            None
        };
        let mut monitor = telemetry::monitor::Monitor::new(host, previous);
        env.insert(WORKSPACE_FOLDER.into(), Some(self.folder.to_owned()));
        podman::warn_exposed(podman::assigned_environment(&env));
        let staged = self.stage()?;
        let command = staged.execution_args(&args);
        let result = podman::monitor_lines(
            self.executor,
            &self.container.id,
            (self.folder, self.user),
            &env,
            &command,
            Duration::from_secs(options.interval.unwrap_or(5)),
            |line| monitor.display(line, options, &mut io::stdout().lock()),
        );
        self.cleanup_on_failure(&staged, result)
    }

    pub(super) fn snapshot(&self) -> Result<HealthSnapshot> {
        let staged = self.stage()?;
        let args = staged.execution_args(&["status".into(), "--json".into()]);
        let env = BTreeMap::from([(WORKSPACE_FOLDER.into(), Some(self.folder.to_owned()))]);
        let result = podman::capture_status(
            self.executor,
            &self.container.id,
            self.folder,
            self.user,
            &env,
            &args,
            telemetry::MAX_BYTES,
        )
        .and_then(|output| self.parse_capture(output));
        self.cleanup_on_failure(&staged, result)
    }

    fn parse_capture(&self, output: WithheldOutput) -> Result<HealthSnapshot> {
        match output {
            WithheldOutput::Completed(status, bytes) if status.success() => {
                HealthSnapshot::parse(&bytes)
                    .context("validate the sshpod-agent v1 health snapshot")
            }
            WithheldOutput::Completed(status, _) => {
                bail!(
                    "sshpod-agent status failed ({status}); verify the workspace folder and the session user's access"
                )
            }
            WithheldOutput::TimedOut => {
                bail!("sshpod-agent status timed out; check container and provider responsiveness")
            }
            WithheldOutput::Exceeded => {
                bail!("sshpod-agent status exceeded the 64 KiB health output limit")
            }
            WithheldOutput::Disconnected => Err(self
                .executor
                .read_disconnected("collect workspace health")
                .into()),
        }
    }

    fn cleanup_on_failure<T>(&self, staged: &StagedBinary, result: Result<T>) -> Result<T> {
        if result.is_err()
            && let Some(args) = staged.cleanup_args()
        {
            podman::cleanup_session(self.executor, &self.container.id, self.user, &args);
        }
        result
    }
}
