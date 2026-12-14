use anyhow::{Result, bail, ensure};

use super::commands::command_failure;
use crate::{
    devcontainer::image_metadata::{DefaultsRecord, ImageDefaults, ImageMetadata},
    provider::{Bounded, CommandOutput, Executor, probe::ProbeOutput},
};

/// Read inherited defaults from the owned container for hooks and sessions
/// after the image has left the build inventory.
pub(crate) fn container_image_defaults(
    executor: &Executor,
    container: &super::ManagedContainer,
) -> Result<ImageDefaults> {
    if container.compose_project.is_some() {
        return Ok(ImageDefaults::default());
    }
    let Some(record) = &container.image_defaults else {
        return Ok(ImageDefaults::default());
    };
    let output = executor.timed_capture_in(
        None,
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            r#"{{index .Config.Labels "devcontainer.metadata"}}"#.into(),
            container.id.clone(),
        ],
        crate::devcontainer::image_metadata::LABEL_LIMIT + 2,
        super::time_limit(std::time::Duration::from_secs(60)),
        "container image metadata",
    )?;
    match output {
        ProbeOutput::Completed(status, bytes, _) if status.success() => {
            record.read(bytes.strip_suffix(b"\n").unwrap_or(&bytes))
        }
        _ => bail!("cannot read recorded image metadata defaults from the workspace container"),
    }
}

pub(crate) fn verify_created_image_defaults(
    executor: &Executor,
    container: &super::ManagedContainer,
    expected: Option<&DefaultsRecord>,
) -> Result<()> {
    ensure!(
        container.image_defaults.as_ref() == expected,
        "created container has an invalid image defaults record"
    );
    if expected.is_some_and(DefaultsRecord::has_feature_environment) {
        container_image_defaults(executor, container)?;
    }
    Ok(())
}

pub(crate) struct PreparedImage {
    pub(crate) id: String,
    pub(crate) metadata: ImageMetadata,
    pub(crate) process_user: String,
}

/// Distinguish a missing map key from a present (invalid) empty string.
pub(super) const FORMAT: &str = r#"{{ $found := false }}{{ range $k, $v := .Config.Labels }}{{ if eq $k "devcontainer.metadata" }}{{ $found = true }}{{ end }}{{ end }}[{{json .ID}},{{if $found}}{{json (index .Config.Labels "devcontainer.metadata")}}{{else}}null{{end}},{{json .Config.User}}]"#;

pub(crate) fn inspect_image(
    executor: &Executor,
    reference: &str,
    registry: bool,
) -> Result<PreparedImage> {
    let (id, label, process_user) = inspect_image_fields(executor, reference, registry)?;
    let hex = id.strip_prefix("sha256:").unwrap_or(&id);
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid image ID in devcontainer.metadata inspection"
    );
    Ok(PreparedImage {
        id,
        process_user,
        metadata: ImageMetadata::parse(label.as_deref().map(str::as_bytes))?,
    })
}

pub(crate) fn inspect_image_fields(
    executor: &Executor,
    reference: &str,
    registry: bool,
) -> Result<(String, Option<String>, String)> {
    let podman = executor.provider().podman();
    let inspect = || {
        executor.bounded_output(
            &podman,
            &[
                "image".into(),
                "inspect".into(),
                "--format".into(),
                FORMAT.into(),
                reference.into(),
            ],
            256 * 1024,
        )
    };
    let (mut output, mut exceeded) = inspect()?;
    if registry && output.status.code() == Some(125) {
        let timeout = super::time_limit(std::time::Duration::from_secs(60));
        let exists = match executor.bounded_probe(
            &podman,
            &["image".into(), "exists".into(), reference.into()],
            "podman image exists",
            64 * 1024,
            timeout,
        )? {
            Bounded::Completed(output) => output,
            Bounded::TimedOut => bail!(
                "podman image exists on provider {:?} did not finish within {} seconds; check the provider and retry",
                executor.provider_name(),
                timeout.as_secs()
            ),
        };
        match exists.status.code() {
            Some(0) => (),
            Some(1) => {
                let pull = executor
                    .run_with_live_stderr_status(&podman, &["pull".into(), reference.into()])?;
                if !pull.status.success() {
                    return command_failure(executor, "podman pull", &pull);
                }
                (output, exceeded) = inspect()?;
            }
            _ => return command_failure(executor, "podman image exists", &exists),
        }
    }
    if !output.status.success() {
        return command_failure(
            executor,
            "devcontainer.metadata image inspection",
            &CommandOutput {
                status: output.status,
                stdout: String::new(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
        );
    }
    ensure!(
        !exceeded,
        "devcontainer.metadata inspection exceeds 256 KiB"
    );
    serde_json::from_slice(&output.stdout)
        .map_err(|_| anyhow::anyhow!("invalid devcontainer.metadata image inspection"))
}

/// Compose image references are validated by the planner and always follow `--`.
/// Backend diagnostics can include resolved secrets and are never displayed.
pub(crate) fn inspect_compose_image(
    executor: &Executor,
    reference: &str,
) -> Result<(String, Option<String>, String)> {
    try_compose_image(executor, reference)?
        .ok_or_else(|| anyhow::anyhow!("image is absent from provider storage"))
}

pub(super) fn try_compose_image(
    executor: &Executor,
    reference: &str,
) -> Result<Option<(String, Option<String>, String)>> {
    use crate::provider::probe::ProbeOutput;
    let output = executor.timed_private_capture(
        &executor.provider().podman(),
        &[
            "image".into(),
            "inspect".into(),
            "--format".into(),
            FORMAT.into(),
            "--".into(),
            reference.into(),
        ],
        256 * 1024,
        super::time_limit(std::time::Duration::from_secs(60)),
        "Compose image inspection",
    )?;
    if let ProbeOutput::Completed(status, ..) = &output
        && let Some(error) = executor.connection_lost(*status, "Compose image inspection")
    {
        return Err(error.into());
    }
    match output {
        ProbeOutput::Completed(status, _, _) if status.code() == Some(125) => Ok(None),
        ProbeOutput::Completed(status, bytes, _) if status.success() => {
            let (id, metadata, user): (String, Option<String>, String) =
                serde_json::from_slice(&bytes)
                    .map_err(|_| anyhow::anyhow!("invalid Compose image inspection JSON"))?;
            let id = super::compose_features::image_id(&id)?.to_owned();
            Ok(Some((id, metadata, user)))
        }
        _ => anyhow::bail!(
            "Compose image inspection failed, exceeded 256 KiB, or timed out; backend output withheld"
        ),
    }
}
