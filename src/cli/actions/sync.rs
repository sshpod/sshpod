use std::io::{self, Write};

use anyhow::Result;

use crate::{config::Store, workspace};

/// Send the current project to a dedicated checkout on an SSH provider.
///
/// # Errors
///
/// Returns an error if snapshotting, SSH, the Git update, or persistence fails.
pub fn execute(workspace: &str, provider: Option<&str>) -> Result<()> {
    let source = std::env::current_dir()?.canonicalize()?;
    let destination = workspace::sync(&Store::discover()?, workspace, provider, &source)?;
    writeln!(
        io::stdout().lock(),
        "Synchronized {workspace:?} to {destination:?}"
    )?;
    Ok(())
}
