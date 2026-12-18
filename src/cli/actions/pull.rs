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
    execute_with_agent(workspace, provider, None)
}

/// Fetch the current branch's upstream and fast-forward a clean checkout with
/// an explicit SSH agent forwarding override.
///
/// # Errors
///
/// Returns an error when the target, mount, agent policy, or Git checkout is
/// ineligible, or when fetching or fast-forwarding fails.
pub fn execute_with_agent(
    workspace: &str,
    provider: Option<&str>,
    forward_agent: Option<bool>,
) -> Result<()> {
    execute_with_options(workspace, provider, forward_agent, None)
}

/// Fast-forward a managed workspace's current branch, optionally recording it as the workspace ref.
///
/// # Errors
///
/// Returns an error if the checkout cannot fast-forward or save its ref.
pub fn execute_with_options(
    workspace: &str,
    provider: Option<&str>,
    forward_agent: Option<bool>,
    git_ref: Option<&str>,
) -> Result<()> {
    execute_with_allow(workspace, provider, forward_agent, git_ref, &[])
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
