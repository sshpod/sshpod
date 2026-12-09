//! Remove a managed workspace container and forget its provider binding.

use std::io::{self, Write};

use anyhow::Result;

use crate::{config::Store, progress, workspace};

/// Delete a configured workspace target.
///
/// # Errors
///
/// Returns an error if the target cannot be inspected, removed, or forgotten.
pub fn execute(name: &str, provider: Option<&str>) -> Result<()> {
    let selected = progress::timed("Deleting", name, || {
        workspace::delete(&Store::discover()?, name, provider)
    })?;
    writeln!(
        io::stdout().lock(),
        "Deleted workspace {name:?} on provider {selected:?}"
    )?;
    Ok(())
}
