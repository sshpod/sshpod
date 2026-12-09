use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::commands::{command_failure, container_exists};
use crate::provider::Executor;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspection {
    id: String,
    state: State,
    config: Config,
}

#[derive(Deserialize)]
struct State {
    #[serde(rename = "Status")]
    status: String,
}

#[derive(Deserialize)]
struct Config {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

pub(crate) struct ManagedContainer {
    pub(crate) id: String,
    pub(crate) status: String,
    pub(crate) fingerprint: Option<String>,
    pub(crate) folder: Option<String>,
    pub(crate) has_devcontainer_metadata: bool,
    pub(crate) rebuild_token: Option<String>,
    pub(crate) compose_project: Option<String>,
}

impl ManagedContainer {
    pub(crate) fn is_stopped(&self) -> bool {
        matches!(
            self.status.as_str(),
            "created" | "configured" | "exited" | "stopped"
        )
    }
}

pub(crate) fn managed_container(
    executor: &Executor,
    name: &str,
    workspace: &str,
) -> Result<Option<ManagedContainer>> {
    inspect(executor, name, workspace, None)
}

/// During an interrupted create, Podman may have allocated the name before
/// sshpod recorded the new ID. Only this transaction's label permits cleanup.
pub(crate) fn staged_container(
    executor: &Executor,
    name: &str,
    workspace: &str,
    token: &str,
) -> Result<Option<ManagedContainer>> {
    inspect(executor, name, workspace, Some(token))
}

fn inspect(
    executor: &Executor,
    name: &str,
    workspace: &str,
    token: Option<&str>,
) -> Result<Option<ManagedContainer>> {
    // Avoid transferring the container environment and unrelated inspect data
    // over SSH for status and ownership checks.
    let format = r#"[{"Id":{{json .ID}},"State":{"Status":{{json .State.Status}}},"Config":{"Labels":{{json .Config.Labels}}}}]"#;
    let output = executor.run_status(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            format.into(),
            name.into(),
        ],
    )?;
    if !output.status.success() {
        // A failed inspect can mean either absence or a broken runtime. Only
        // probe existence on this path; a running workspace needs one request.
        if output.status.code() == Some(125) && !container_exists(executor, name)? {
            return Ok(None);
        }
        return command_failure(executor, "podman container inspect", &output);
    }
    let [inspection]: [Inspection; 1] =
        serde_json::from_str(&output.stdout).context("invalid Podman container inspection")?;
    let mut labels = inspection.config.labels.unwrap_or_default();
    let rebuild_token = labels.remove("sshpod.rebuild");
    if token.is_some_and(|expected| rebuild_token.as_deref() != Some(expected)) {
        return Ok(None);
    }
    for (key, value) in [
        ("sshpod.managed", "true"),
        ("sshpod.workspace", workspace),
        ("sshpod.provider", executor.provider_name()),
    ] {
        ensure!(
            labels.get(key).is_some_and(|label| label == value),
            "container {name:?} is unmanaged or belongs to another workspace/provider"
        );
    }
    ensure!(
        inspection.id.len() == 64 && inspection.id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid Podman container ID"
    );
    Ok(Some(ManagedContainer {
        id: inspection.id,
        status: inspection.state.status,
        fingerprint: labels.remove("sshpod.fingerprint"),
        folder: labels.remove("sshpod.folder"),
        has_devcontainer_metadata: labels.contains_key("devcontainer.metadata"),
        rebuild_token,
        compose_project: labels.remove("com.docker.compose.project"),
    }))
}

pub(crate) fn environment(executor: &Executor, id: &str) -> Result<Vec<String>> {
    let output = executor.run(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            "{{json .Config.Env}}".into(),
            id.into(),
        ],
    )?;
    serde_json::from_str(&output).context("invalid Podman container environment")
}
