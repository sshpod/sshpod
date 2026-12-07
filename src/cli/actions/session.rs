use crate::{config::Store, workspace};
use anyhow::Result;

/// Replace the CLI with an attached Podman or OpenSSH client.
///
/// # Errors
///
/// Returns an error if the configured workspace cannot be entered.
pub fn execute(workspace: &str, provider: Option<&str>, command: &[String]) -> Result<()> {
    workspace::enter(&Store::discover()?, workspace, provider, command)
}
