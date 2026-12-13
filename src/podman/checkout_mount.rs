//! Verify the writable checkout mount used by pull.

use crate::provider::Executor;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::{Component, Path};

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

/// Provider-side mount inspection executed while holding the checkout lock.
pub(crate) const PURGE_MOUNTS: &str = include_str!("purge_mounts.py");
