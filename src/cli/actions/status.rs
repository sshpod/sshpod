use crate::{config::Store, workspace};
use anyhow::Result;
use std::io::{self, Write};

/// Show the selected workspace target and observed runtime state.
///
/// # Errors
///
/// Returns an error when the provider, workspace, or output is unavailable.
pub fn execute(workspace: &str, provider: Option<&str>) -> Result<()> {
    let s = workspace::status(&Store::discover()?, workspace, provider)?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "Workspace: {workspace}\nProvider: {}\nContainer: {}\nState: {}\nSource: {}",
        s.provider, s.container, s.state, s.source
    )?;
    if let Some(path) = s.devcontainer {
        writeln!(out, "Dev Container: {path}")?;
    }
    if s.setup_pending {
        writeln!(out, "Setup: incomplete (run sshpod up to resume)")?;
    }
    Ok(())
}
