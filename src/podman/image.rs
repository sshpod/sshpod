use anyhow::{Result, ensure};

use super::commands::command_failure;
use crate::{
    devcontainer::image_metadata::ImageMetadata,
    provider::{CommandOutput, Executor},
};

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
        let exists = executor.run_status(
            &podman,
            &["image".into(), "exists".into(), reference.into()],
        )?;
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
