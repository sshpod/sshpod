//! Execute a resolved Compose project through the configured Podman command.

use std::path::Path;

use anyhow::{Context, Result};

use crate::provider::Executor;

pub(crate) struct ComposeProject<'a> {
    pub(crate) name: &'a str,
    pub(crate) file: &'a str,
}

impl ComposeProject<'_> {
    pub(crate) fn start(
        &self,
        executor: &Executor,
        services: &[String],
        override_file: &[u8],
    ) -> Result<()> {
        let mut args = self.arguments();
        args.extend([
            "--file".into(),
            "-".into(),
            "up".into(),
            "--detach".into(),
            "--no-recreate".into(),
        ]);
        if !services.is_empty() {
            args.push("--".into());
            args.extend(services.iter().cloned());
        }
        executor
            .run_logged_with_input(
                self.directory()?,
                &executor.provider().podman(),
                &args,
                override_file,
            )
            .context("start services with a podman compose backend that supports stdin overrides")
    }

    pub(crate) fn stop(&self, executor: &Executor) -> Result<()> {
        self.update(executor, &["stop"])
    }

    pub(crate) fn remove(&self, executor: &Executor) -> Result<()> {
        self.update(executor, &["down", "--remove-orphans"])
    }

    fn update(&self, executor: &Executor, operation: &[&str]) -> Result<()> {
        let mut args = self.arguments();
        // Explicitly started profiled services belong to the workspace too.
        args.extend(["--profile".into(), "*".into()]);
        args.extend(operation.iter().map(|arg| (*arg).to_owned()));
        executor.run_logged(
            Some(self.directory()?),
            &executor.provider().podman(),
            &args,
        )
    }

    fn arguments(&self) -> Vec<String> {
        vec![
            "compose".into(),
            "--project-name".into(),
            self.name.into(),
            "--file".into(),
            self.file.into(),
        ]
    }

    fn directory(&self) -> Result<&str> {
        Path::new(self.file)
            .parent()
            .and_then(Path::to_str)
            .context("Compose file has no parent directory")
    }
}
