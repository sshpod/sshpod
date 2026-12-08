use std::{
    env,
    io::{self, Write},
};

use anyhow::{Context, Result};

use crate::{config::Store, workspace};

/// Start a workspace on one provider.
///
/// # Errors
///
/// Returns an error when configuration, source preparation, or Podman execution fails.
pub fn execute(
    workspace_name: &str,
    provider: Option<&str>,
    devcontainer: Option<&str>,
    repo: Option<&str>,
) -> Result<()> {
    let store = Store::discover()?;
    let current_directory = env::current_dir().context("failed to read the current directory")?;
    let result = workspace::up(
        &store,
        workspace_name,
        provider,
        devcontainer,
        repo,
        &current_directory,
    )?;
    report(&result)
}

pub(super) fn report(result: &workspace::UpResult) -> Result<()> {
    let mut stderr = io::stderr().lock();
    if result.legacy {
        writeln!(
            stderr,
            "Legacy managed container has no creation fingerprint; compatibility could not be verified."
        )?;
    }
    for diagnostic in &result.diagnostics {
        writeln!(
            stderr,
            "{}[{}] {}: {}",
            diagnostic.severity, diagnostic.code, diagnostic.path, diagnostic.message
        )
        .context("failed to write Dev Container warning")?;
    }
    writeln!(
        io::stdout().lock(),
        "Workspace {:?} {} on provider {:?} ({})",
        result.workspace,
        result.operation,
        result.provider,
        result.container
    )
    .context("failed to write workspace result")
}
