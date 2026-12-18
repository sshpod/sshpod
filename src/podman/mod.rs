//! Podman CLI integration.

mod account_archive;
mod account_probe;
mod build;
mod commands;
mod compose;
mod compose_features;
pub(crate) use compose_features::{
    ComposeFeatureError, ImageReference, container_image, feature_image_tag,
    image_exists as feature_image_exists, inspect_base_image, pull_base_image, remove_feature_tag,
    tag_feature_image,
};
mod environment_file;
mod image;
mod liveness;
mod mapping_info;
mod openssh;
mod ports;
mod removal;
mod runtime_info;
pub(crate) mod secrets;
mod strict_json;
mod user_env;
pub(crate) use account_probe::with_image_accounts;
pub(crate) use build::{build_image, build_options, validate_cache_sources};
pub(crate) use compose::{
    ComposeModel, ComposeProject, ProjectRemoval, compose_deadline, project_containers,
    remove_project, stop_project,
};
pub(crate) use environment_file::{
    assigned as assigned_environment, fits_private_file, warn_exposed,
};
pub(crate) use image::{
    PreparedImage, container_image_defaults, inspect_compose_image, inspect_image,
    inspect_image_fields, verify_created_image_defaults,
};
pub(crate) use liveness::{Liveness, Logs, Outcome, Sample, StartupError, logs_hint};
pub(crate) use mapping_info::{mapping_facts, version_triple};
pub(crate) use openssh::{
    NoAuthorizedKeys, install_ssh_keys, session_with_ssh_environment, ssh_login_user,
    verify_ssh_keys,
};
pub(crate) use ports::{
    BindScope, EngineLocation, PortBinding, PublishedPort, engine_location, published_ports,
    publishes_ports,
};
pub(crate) use removal::{StoppedRemoval, remove, remove_stopped};
pub(crate) use runtime_info::{FORMAT as RUNTIME_FORMAT, RuntimeInfo};
pub(crate) use user_env::{CaptureFailure, ShellMode, capture as capture_user_environment};
mod checkout_mount;
mod inspect;
pub(crate) use checkout_mount::{PURGE_MOUNTS, checkout_mount};
pub(crate) use commands::{
    InvalidCreatedId, LifecycleCommandFailed, SessionIo, capture_status, cleanup_session,
    exec_environment_fits, git_identity_probe, monitor_lines, rename, session,
    session_uses_private_file,
};
pub(crate) use inspect::{
    ContainerLookup, ManagedContainer, ObservedNetworkMode, RelayNetworkError, RuntimeObservation,
    container_exists, environment, lookup_container, managed_container, network_mode,
    observe_runtime, require_relay_network, runtime_observation, staged_container,
};
pub(crate) use inspect::{recovery_labels_are_owned, valid_id};

use anyhow::{Context, Result, bail, ensure};
use std::{
    process::{Command, Output, Stdio},
    time::Duration,
};

/// The bound for a provider call that may wait for an SSH prompt or a build.
/// The CLI integration fixture runs a separate process; its private switch
/// selects a fixed shorter bound, and no environment value can extend or
/// disable it.
pub(crate) fn time_limit(normal: Duration) -> Duration {
    if std::env::var_os("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT").is_some_and(|value| value == "1") {
        Duration::from_secs(2)
    } else {
        normal
    }
}

pub(crate) use commands::{
    AgentMount, ContainerCommand, ContainerSpec, NetworkMode, UserNamespace, check_available,
    check_available_with_facts, create, exec, start, stop,
};

/// Execute `podman --version` and return Podman's version text.
///
/// # Errors
///
/// Returns an error when Podman cannot be executed, exits unsuccessfully, or
/// returns empty or invalid output.
pub fn version() -> Result<String> {
    version_with(&mut Command::new("podman"))
}

fn version_with(command: &mut Command) -> Result<String> {
    let output = command.arg("--version").stdin(Stdio::null()).output()
        .context("could not execute `podman --version`; install Podman and ensure `podman` is on PATH and executable")?;
    version_output(output)
}

fn version_output(output: Output) -> Result<String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`podman --version` failed ({}): {}. Run `podman --version` directly and repair the local Podman installation",
            output.status,
            if stderr.trim().is_empty() {
                "no diagnostic output"
            } else {
                stderr.trim()
            }
        );
    }
    let stdout =
        String::from_utf8(output.stdout).context("`podman --version` returned invalid UTF-8")?;
    let version = stdout.trim();
    ensure!(
        !version.is_empty(),
        "`podman --version` returned empty output; check the local Podman installation"
    );
    // Preserve Podman's version text, including distribution-specific suffixes.
    Ok(version.to_owned())
}

pub(crate) use inspect::CREATION_DETAILS_LIMIT;

#[cfg(test)]
mod tests {
    use super::version_with;
    use crate::provider::{Executor, Provider};
    use std::process::Command;

    #[test]
    fn ssh_single_quotes_inspect_templates_as_one_argument() {
        let executor = Executor::new(
            "remote",
            &Provider::Ssh {
                host: "fixture".into(),
                podman: "podman".into(),
                ssh_args: Vec::new(),
            },
        );
        for (kind, template) in [
            ("image", super::image::FORMAT),
            ("container", super::inspect::FORMAT.as_str()),
        ] {
            let cmd = executor.probe_command(
                "podman",
                &[
                    kind.into(),
                    "inspect".into(),
                    "--format".into(),
                    template.into(),
                    "ref".into(),
                ],
            );
            let expected = format!("podman {kind} inspect --format '{template}' ref");
            assert_eq!(
                cmd.get_args().last().and_then(|s| s.to_str()),
                Some(expected.as_str())
            );
        }
    }

    #[test]
    fn missing_executable_has_actionable_context() -> anyhow::Result<()> {
        let missing = std::env::current_exe()?.join("nonexistent-podman");
        let error = version_with(&mut Command::new(missing))
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected execution failure"))?;
        let message = format!("{error:#}");
        assert!(message.contains("podman --version"));
        assert!(message.contains("PATH and executable"));
        Ok(())
    }

    #[cfg(unix)]
    mod output {
        use super::super::version_output;
        use std::os::unix::process::ExitStatusExt;
        use std::process::{ExitStatus, Output};

        fn output(code: i32, stdout: &[u8], stderr: &[u8]) -> Output {
            Output {
                status: ExitStatus::from_raw(code << 8),
                stdout: stdout.to_vec(),
                stderr: stderr.to_vec(),
            }
        }

        #[test]
        fn preserves_version_and_distribution_suffix() -> anyhow::Result<()> {
            assert_eq!(
                version_output(output(0, b"podman version 5.6.0-dev\n", b""))?,
                "podman version 5.6.0-dev"
            );
            Ok(())
        }

        #[test]
        fn rejects_empty_and_invalid_output() {
            assert!(version_output(output(0, b" \n", b"")).is_err());
            assert!(version_output(output(0, &[0xff], b"")).is_err());
        }

        #[test]
        fn reports_status_and_diagnostics() -> anyhow::Result<()> {
            for (stderr, diagnostic) in [
                (b"broken installation".as_slice(), "broken installation"),
                (b"".as_slice(), "no diagnostic output"),
            ] {
                let error = version_output(output(42, b"", stderr))
                    .err()
                    .ok_or_else(|| anyhow::anyhow!("expected command failure"))?;
                let message = error.to_string();
                assert!(message.contains("42"));
                assert!(message.contains(diagnostic));
                assert!(message.contains("repair"));
            }
            Ok(())
        }
    }
}
