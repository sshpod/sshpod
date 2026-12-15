//! Read a saved Git session with the same bounded descriptor reader as startup.

use super::{Project, RuntimeState, WorkspaceRoot};
use crate::provider::Executor;
use crate::workspace::{ResolvedTarget, root::CheckoutRoot};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

/// This returns the same classified errors as recovery's ordinary loader.
/// Only a recorded SSH checkout with no subdirectory can skip discovery.
/// Local sessions read directly from the resolved absolute workspace root.
pub(in crate::workspace) fn load_session_project(
    executor: &Executor,
    target: &ResolvedTarget,
    workspace: &str,
) -> Result<Project> {
    if let (Some(location), Some(relative)) = (
        crate::workspace::source::session_checkout(target),
        target.devcontainer.as_deref(),
    ) {
        return super::resolve_project(
            executor,
            read_saved(executor, &location, relative),
            workspace,
        );
    }
    let checkout = crate::workspace::checkout_path(executor, workspace, target)?;
    let root = target.workspace_root(executor, checkout)?;
    super::load_recoverable(
        executor,
        root,
        None,
        target.devcontainer.as_deref(),
        workspace,
    )
}

fn read_saved(executor: &Executor, location: &str, relative: &str) -> Result<Project> {
    ensure!(
        matches!(
            relative,
            crate::devcontainer::PRIMARY_CONFIG | crate::devcontainer::ROOT_CONFIG
        ) || super::is_nested_config_path(relative),
        "selected Dev Container configuration must be a workspace-relative discovery path"
    );
    let output = executor.withheld_output(
        "/bin/sh",
        &[
            "-c".into(),
            super::READ_SCRIPT.into(),
            "sshpod-config".into(),
            String::new(),
            relative.into(),
            (super::CONFIG_LIMIT + 1).to_string(),
            location.into(),
        ],
        "reading Dev Container configuration",
        super::CONFIG_LIMIT + super::READ_HEADER_BYTES,
        std::time::Duration::from_secs(15),
    )?;
    let output = super::remote_read_output(executor, relative, relative, output)?;
    let (tag, rest) = super::split_record(&output).context("missing configuration root record")?;
    ensure!(tag == b"root", "invalid configuration root record");
    let (root, contents) = super::split_record(rest).context("missing configuration root")?;
    let root = std::str::from_utf8(root).context("configuration root is not UTF-8")?;
    crate::workspace::root::canonical_absolute(root)?;
    ensure!(
        root.strip_suffix(location)
            .is_some_and(|prefix| prefix.ends_with('/')),
        "configuration root does not match the recorded checkout"
    );
    let root = WorkspaceRoot::checkout(CheckoutRoot::new(root.to_owned()));
    let contents = super::checked_contents(executor, &root, relative, contents)?;
    let path = super::join_path(root.path(), relative);
    let origin = crate::devcontainer::ConfigOrigin::from_path(
        PathBuf::from(&path),
        Some(PathBuf::from(root.path())),
    );
    let config = super::load_config(origin, relative, &contents)?;
    let config_directory = Path::new(&path)
        .parent()
        .context("remote devcontainer path has no parent")?
        .display()
        .to_string();
    Ok(Project::Remote {
        root,
        config_directory,
        config_path: relative.to_owned(),
        runtime: RuntimeState::normalize(&config),
        config,
    })
}
