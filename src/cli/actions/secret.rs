//! Manage a session's private files.
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

use anyhow::Result;

use crate::{config::Store, podman::secrets::Sweep, workspace};

pub(super) const SKIPPED: &str = "skipped incomplete or unrecognized secret generations";

/// Replace a directory of files or remove the managed link.
#[derive(Debug, Eq, PartialEq)]
pub enum Operation {
    /// Client files to publish together.
    Put(Vec<PathBuf>),
    /// Remove the current and abandoned generations.
    Remove,
}

/// Apply one operation to a running workspace.
///
/// # Errors
/// Returns an error if validation, session resolution or delivery fails.
pub fn execute(
    workspace: &str,
    provider: Option<&str>,
    to: &str,
    operation: &Operation,
) -> Result<()> {
    execute_with_cancellation(workspace, provider, to, operation, &AtomicBool::new(false))
}

/// Apply an operation with caller-controlled cancellation during transfer.
/// Neither entry point installs process signal handlers.
///
/// # Errors
/// Returns an error if the operation fails or cancellation is requested.
pub fn execute_with_cancellation(
    workspace: &str,
    provider: Option<&str>,
    to: &str,
    operation: &Operation,
    cancelled: &AtomicBool,
) -> Result<()> {
    execute_with_transfer_hook(workspace, provider, to, operation, cancelled, || Ok(()))
}

/// Run the CLI's signal setup after provider selection and before provider probes.
///
/// # Errors
/// Returns an error if setup or the secret operation fails.
pub fn execute_with_transfer_hook(
    workspace: &str,
    provider: Option<&str>,
    to: &str,
    operation: &Operation,
    cancelled: &AtomicBool,
    before_start: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let paths = match operation {
        Operation::Put(paths) => Some(paths.as_slice()),
        Operation::Remove => None,
    };
    if workspace::secrets::change(
        &Store::discover()?,
        workspace,
        provider,
        to,
        paths,
        cancelled,
        before_start,
    )? == Sweep::Skipped
    {
        writeln!(io::stderr().lock(), "warning: {SKIPPED}")?;
    }
    Ok(())
}
