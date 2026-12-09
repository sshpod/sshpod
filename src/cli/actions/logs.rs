//! Print the latest private client-side workspace provisioning log.

use std::io::{self, Write};

use anyhow::Result;

/// Print the latest startup or rebuild progress for a workspace target.
///
/// # Errors
///
/// Returns an error if the target log cannot be located, read, or written.
pub fn execute(workspace: &str, provider: Option<&str>) -> Result<()> {
    let log =
        crate::workspace::read_latest_log(&crate::config::Store::discover()?, workspace, provider)?;
    io::stdout().lock().write_all(log.as_bytes())?;
    Ok(())
}
