//! Execute a resolved Compose project through the configured Podman command.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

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

    /// Resolve Compose interpolation and `env_file` inputs without exposing values in diagnostics.
    pub(crate) fn model_digest(&self, executor: &Executor) -> Result<[u8; 32]> {
        let mut args = self.arguments();
        args.extend(["--profile", "*", "config", "--format", "json"].map(str::to_owned));
        let model = executor.run_status_in(
            Some(self.directory()?),
            &executor.provider().podman(),
            &args,
        )?;
        ensure!(
            model.status.success(),
            "could not resolve the Compose model on provider {:?}; check the file, its environment, and whether the Compose backend supports config --format json",
            executor.provider_name()
        );
        Ok(Sha256::digest(model.stdout).into())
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

/// Query project resources independently of the checkout, including orphaned services.
pub(crate) fn project_containers(
    executor: &Executor,
    project: &str,
    running_only: bool,
) -> Result<Vec<String>> {
    let mut args = vec![
        "ps".into(),
        "--all".into(),
        "--no-trunc".into(),
        "--filter".into(),
        project_filter(project),
        "--format".into(),
        "{{.ID}}".into(),
    ];
    if running_only {
        args.extend(["--filter".into(), "status=running".into()]);
    }
    let result = executor.run(&executor.provider().podman(), &args)?;
    result
        .lines()
        .map(|id| {
            ensure!(
                id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid Compose container ID"
            );
            Ok(id.to_owned())
        })
        .collect()
}

pub(crate) fn stop_project(executor: &Executor, project: &str) -> Result<()> {
    let ids = project_containers(executor, project, true)?;
    update_resources(executor, &["stop", "--ignore"], ids)
}

pub(crate) fn remove_project(executor: &Executor, project: &str) -> Result<()> {
    let ids = project_containers(executor, project, false)?;
    update_resources(executor, &["rm", "--force", "--ignore"], ids)?;
    let args = [
        "network".into(),
        "ls".into(),
        "--filter".into(),
        project_filter(project),
        "--format".into(),
        "{{.Name}}".into(),
    ];
    let output = executor.run(&executor.provider().podman(), &args)?;
    let names = output.lines().map(str::to_owned).collect::<Vec<_>>();
    update_resources(executor, &["network", "rm"], names)
}

fn update_resources(executor: &Executor, action: &[&str], resources: Vec<String>) -> Result<()> {
    if resources.is_empty() {
        return Ok(());
    }
    let mut args = action
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect::<Vec<_>>();
    args.push("--".into());
    args.extend(resources);
    executor.run_logged(None, &executor.provider().podman(), &args)
}

fn project_filter(project: &str) -> String {
    format!("label=com.docker.compose.project={project}")
}
