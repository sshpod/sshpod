//! Classify only container create/start failures for publishing advice.

use anyhow::{Context, Result, bail};

use super::{ContainerSpec, create_args, diagnostic, environment_file};
use crate::provider::{CommandOutput, Executor, Provider};

pub(crate) fn create(
    executor: &Executor,
    spec: &ContainerSpec<'_>,
    private_mount: Option<&str>,
) -> Result<String> {
    executor.progress(format_args!("Creating container {}", spec.name));
    environment_file::warn_exposed(
        spec.environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    let invocation = create_args(spec)?;
    let podman = executor.provider().podman();
    let file = invocation.private_file();
    let result = match (private_mount, file) {
        // Podman and the transport may quote, split or escape mount values.
        // Forwarding fragments of their unstructured diagnostics is unsafe.
        (Some(_), file) => executor.run_with_redacted_diagnostics(&podman, &invocation.args, file),
        (None, Some(file)) => {
            executor.run_with_live_stderr_private_status(&podman, &invocation.args, file)
        }
        (None, None) => executor.run_with_live_stderr_status(&podman, &invocation.args),
    }
    .and_then(|output| command_result(executor, file.is_some(), private_mount, output));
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
    command_result(executor, false, None, output)?;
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
    private_mount: Option<&str>,
    output: CommandOutput,
) -> Result<String> {
    let connection_failure = if private_mount.is_some() {
        executor.connection_lost(output.status, "container creation")
    } else {
        executor.disconnected(&output)
    };
    if let Some(error) = connection_failure {
        return Err(error.into());
    }
    if private_file
        && matches!(executor.provider(), Provider::Ssh { .. })
        && matches!(output.status.code(), Some(124 | 129 | 130 | 143))
    {
        let detail = if private_mount.is_some() {
            "Check temporary storage and the SSH connection to the provider."
        } else {
            diagnostic(&output)
        };
        bail!(
            "private environment setup or delivery failed on provider {:?} ({}): {detail}",
            executor.provider_name(),
            output.status,
        );
    }
    if !output.status.success() {
        let explanation = match private_mount {
            Some(setting) => format!(
                "Podman create diagnostics withheld to protect a variable value in {setting}. The failure may be unrelated to the mount, so use literal mount options in devcontainer.json to see Podman's message."
            ),
            None => diagnostic(&output).to_owned(),
        };
        let detail = format!(
            "{} failed on provider {:?} ({}): {explanation}",
            executor.provider().podman(),
            executor.provider_name(),
            output.status,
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
