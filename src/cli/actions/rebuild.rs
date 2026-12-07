use anyhow::Result;

use crate::{config::Store, workspace};

/// Rebuild a configured workspace target, or recover its interrupted rebuild.
///
/// # Errors
///
/// Returns an error when the replacement or recovery cannot be completed.
pub fn execute(name: &str, provider: Option<&str>) -> Result<()> {
    super::up::report(&workspace::rebuild(&Store::discover()?, name, provider)?)
}
