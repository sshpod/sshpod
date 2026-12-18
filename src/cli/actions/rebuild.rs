//! Report workspace replacement and interrupted rebuild recovery.

use anyhow::{Result, ensure};

use crate::{config::Store, progress, workspace};

/// Rebuild a configured workspace target, or recover its interrupted rebuild.
///
/// # Errors
///
/// Returns an error when the replacement or recovery cannot be completed.
pub fn execute(name: &str, provider: Option<&str>) -> Result<()> {
    execute_with_allow(name, provider, &[])
}

/// Replace a workspace using temporary grants for an explicit provider.
///
/// # Errors
///
/// Returns an error for invalid grants or when replacement or recovery fails.
pub fn execute_with_allow(name: &str, provider: Option<&str>, allow: &[String]) -> Result<()> {
    execute_with_options(name, provider, allow, None)
}

/// Replace a workspace with invocation-scoped permissions.
/// # Errors
/// Returns an error if authorization or workspace replacement fails.
pub fn execute_with_options(
    name: &str,
    provider: Option<&str>,
    allow: &[String],
    forward_agent: Option<bool>,
) -> Result<()> {
    ensure!(
        allow.is_empty() || provider.is_some(),
        "--allow requires --provider"
    );
    let allow = crate::config::parse_allow(allow)?;
    let result = progress::timed("Rebuilding", name, || {
        workspace::rebuild(&Store::discover()?, name, provider, &allow, forward_agent)
    })?;
    super::ssh_config::warn_missing_authorization(&result.workspace, &result.provider);
    super::up::report(&result)
}
