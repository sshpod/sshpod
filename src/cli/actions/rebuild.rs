//! Report workspace replacement and interrupted rebuild recovery.

use anyhow::Result;

use crate::{config::Store, progress, workspace};

/// Rebuild a configured workspace target, or recover its interrupted rebuild.
///
/// # Errors
///
/// Returns an error when the replacement or recovery cannot be completed.
pub fn execute(name: &str, provider: Option<&str>) -> Result<()> {
    let result = progress::timed("Rebuilding", name, || {
        workspace::rebuild(&Store::discover()?, name, provider)
    })?;
    super::up::report(&result)
}
