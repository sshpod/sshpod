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
    execute_with_allow(workspace, provider, None, None, &[])
}

/// Fast-forward a workspace with explicit grants for this invocation.
///
/// # Errors
///
/// Returns an error for invalid or insufficient grants or a failed pull.
pub fn execute_with_allow(
    workspace: &str,
    provider: Option<&str>,
    forward_agent: Option<bool>,
    git_ref: Option<&str>,
    allow: &[String],
) -> Result<()> {
    anyhow::ensure!(
        allow.is_empty() || provider.is_some(),
        "--allow requires --provider"
    );
    let allow = crate::config::parse_allow(allow)?;
    workspace::pull(
        &Store::discover()?,
        workspace,
        provider,
        forward_agent,
        git_ref,
        &allow,
    )
}
