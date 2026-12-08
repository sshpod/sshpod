//! Print a project’s resolved tool settings as JSON.

use crate::{config::Store, workspace};
use anyhow::Result;
use std::io::{self, Write};

/// Print the project's tool metadata without invoking the tool.
///
/// # Errors
/// Returns an error if the workspace or tool is missing or JSON cannot be written.
pub fn execute(workspace: &str, provider: Option<&str>, tool: Option<&str>) -> Result<()> {
    let value = workspace::customizations(&Store::discover()?, workspace, provider, tool)?;
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, &value)?;
    writeln!(out)?;
    Ok(())
}
