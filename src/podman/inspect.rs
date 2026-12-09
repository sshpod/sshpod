use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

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
#[serde(rename_all = "PascalCase")]
struct State {
    status: String,
    started_at: Option<String>,
    health_status: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

pub(crate) struct ManagedContainer {
    pub(crate) id: String,
    pub(crate) status: String,
    pub(crate) started_at: Option<String>,
    pub(crate) health: Option<String>,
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
    let format = concat!(
        r#"[{"Id":{{json .ID}},"State":{"Status":{{json .State.Status}},"#,
        r#""StartedAt":{{json .State.StartedAt}},"#,
        r#""HealthStatus":{{if .State.Health}}{{json .State.Health.Status}}{{else}}null{{end}}},"#,
        r#""Config":{"Labels":{{json .Config.Labels}}}}]"#,
    );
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
        started_at: inspection.state.started_at,
        health: inspection
            .state
            .health_status
            .filter(|status| !status.is_empty()),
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

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    source: String,
    destination: String,
    #[serde(rename = "RW")]
    writable: bool,
}

pub(crate) fn checkout_mount(executor: &Executor, id: &str, source: &str) -> Result<String> {
    let output = executor.run(
        &executor.provider().podman(),
        &[
            "container".into(),
            "inspect".into(),
            "--format".into(),
            "{{json .Mounts}}".into(),
            id.into(),
        ],
    )?;
    let mounts: Option<Vec<Mount>> =
        serde_json::from_str(&output).context("invalid Podman mount inspection")?;
    verified_checkout_mount(mounts.unwrap_or_default(), source)
}

fn verified_checkout_mount(mut mounts: Vec<Mount>, source: &str) -> Result<String> {
    let mut matches = mounts
        .iter()
        .enumerate()
        .filter(|(_, mount)| mount.kind == "bind" && mount.source == source && mount.writable);
    let (index, mount) = matches
        .next()
        .context("container has no writable bind mount for the configured checkout")?;
    ensure!(
        matches.next().is_none(),
        "container has multiple writable mounts for the configured checkout"
    );
    let path = Path::new(&mount.destination);
    ensure!(
        path.is_absolute()
            && path.parent().is_some()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
            && !mount.destination.chars().any(char::is_control),
        "container checkout mount has an invalid destination"
    );
    ensure!(
        !mounts
            .iter()
            .enumerate()
            .any(|(other, m)| other != index && Path::new(&m.destination).starts_with(path)),
        "another container mount overlaps the checkout"
    );
    Ok(mounts.swap_remove(index).destination)
}
