//! Classify only container create/start failures for publishing advice.

use anyhow::{Context, Result, bail};

use super::{ContainerSpec, create_args, diagnostic, environment_file};
use crate::provider::{CommandOutput, Executor, Provider};

pub(crate) fn create(
    executor: &Executor,
    spec: &ContainerSpec<'_>,
    private_mount: bool,
) -> Result<String> {
    executor.progress(format_args!("Creating container {}", spec.name));
    environment_file::warn_exposed(
        spec.environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    let invocation = create_args(spec)?;
    let podman = executor.provider().podman();
    let result = match (private_mount, invocation.private_file()) {
        // Podman and the transport may quote, split or escape mount values.
        // Forwarding fragments of their unstructured diagnostics is unsafe.
        (true, file) => executor.run_with_redacted_diagnostics(
            &podman,
            &invocation.args,
            file,
            "Podman create diagnostics withheld because a mount may contain private values; check workspaceMount and mounts",
        ),
        (false, Some(file)) => {
            executor.run_with_live_stderr_private_status(&podman, &invocation.args, file)
        }
        (false, None) => executor.run_with_live_stderr_status(&podman, &invocation.args),
    }
    .and_then(|output| command_result(executor, invocation.private_file().is_some(), output));
    let id = if spec.init {
        result.with_context(|| {
            format!(
                "could not create container with init enabled on provider {:?}; if Podman reports a missing init binary, install catatonit on the Podman host or fix init_path in containers.conf",
                executor.provider_name()
            )
        })?
    } else {
        result?
    };
    if !(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(InvalidCreatedId.into());
    }
    Ok(id)
}

pub(crate) fn start(executor: &Executor, name: &str) -> Result<()> {
    executor.progress(format_args!("Starting the container"));
    let output = executor.run_status(
        &executor.provider().podman(),
        &["start".to_owned(), name.to_owned()],
    )?;
    command_result(executor, false, output)?;
    Ok(())
}

/// `podman create` succeeded but printed something other than a container
/// ID, so this is sshpod's check of Podman's answer, not Podman's failure.
#[derive(Debug)]
pub(crate) struct InvalidCreatedId;

impl std::fmt::Display for InvalidCreatedId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Podman create returned an invalid container ID")
    }
}

impl std::error::Error for InvalidCreatedId {}

/// Unlike hooks, create/start cannot return a container command's exit code.
/// SSH and private-file wrapper failures do not confirm a Podman refusal.
fn command_result(
    executor: &Executor,
    private_file: bool,
    output: CommandOutput,
) -> Result<String> {
    if let Some(error) = executor.disconnected(&output) {
        return Err(error.into());
    }
    if private_file
        && matches!(executor.provider(), Provider::Ssh { .. })
        && matches!(output.status.code(), Some(124 | 129 | 130 | 143))
    {
        bail!(
            "private environment setup or delivery failed on provider {:?} ({}): {}",
            executor.provider_name(),
            output.status,
            diagnostic(&output)
        );
    }
    if !output.status.success() {
        let detail = format!(
            "{} failed on provider {:?} ({}): {}",
            executor.provider().podman(),
            executor.provider_name(),
            output.status,
            diagnostic(&output)
        );
        // A signal does not confirm that Podman refused creation.
        if output.status.code().is_none() {
            bail!("{detail}");
        }
        return Err(LifecycleCommandFailed(detail).into());
    }
    Ok(output.stdout)
}

/// Podman create/start failed, excluding transport and setup failures.
#[derive(Debug)]
pub(crate) struct LifecycleCommandFailed(String);

impl std::fmt::Display for LifecycleCommandFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LifecycleCommandFailed {}
