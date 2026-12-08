//! Run a foreground relay from local loopback to workspace TCP ports.

use anyhow::Result;

use crate::{config::Store, workspace};

/// Bind loopback listeners and serve container TCP streams in the foreground.
///
/// # Errors
///
/// Returns an error on unsupported configuration, binding or transport failure.
pub fn execute(
    workspace: &str,
    provider: Option<&str>,
    mapping: Option<&str>,
    close_wait: Option<u8>,
) -> Result<()> {
    workspace::forward(
        &Store::discover()?,
        workspace,
        provider,
        mapping,
        close_wait,
        &mut std::io::stderr().lock(),
    )
}
