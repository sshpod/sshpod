//! Update a running SSH workspace's checkout.

use anyhow::Result;

use crate::{config::Store, workspace};

/// Fetch the current branch's upstream and fast-forward a clean checkout.
///
/// # Errors
///
/// Returns an error when the target, mount, or Git checkout is ineligible, or
/// when fetching or fast-forwarding fails.
pub fn execute(workspace: &str, provider: Option<&str>) -> Result<()> {
    workspace::pull(&Store::discover()?, workspace, provider)
}
