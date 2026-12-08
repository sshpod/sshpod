//! Attach a shell or execute an argument vector inside a running workspace.

use crate::{config::Store, workspace};
use anyhow::Result;

/// Replace the CLI with an attached Podman or OpenSSH client.
///
/// # Errors
///
/// Returns an error if the configured workspace cannot be entered.
pub fn execute(workspace: &str, provider: Option<&str>, command: &[String]) -> Result<()> {
    workspace::enter(&Store::discover()?, workspace, provider, Some(command))
}

/// Run the attach hook and open a shell.
///
/// # Errors
/// Returns an error if setup or the shell fails.
pub fn shell(workspace: &str, provider: Option<&str>) -> Result<()> {
    workspace::enter(&Store::discover()?, workspace, provider, None)
}
