//! Render a read-only Dev Container compatibility report.

use std::io::{self, Write};

use anyhow::{Result, ensure};

/// Inspect a Dev Container in the current checkout.
///
/// # Errors
///
/// Returns an error if the config is invalid, uses unsupported settings,
/// or the report cannot be written.
pub fn execute(config: Option<&str>) -> Result<()> {
    let report = crate::workspace::check_compatibility(&std::env::current_dir()?, config)?;
    let mut out = io::stdout().lock();
    writeln!(out, "Dev Container: {}", report.config_path)?;
    for issue in &report.unsupported {
        writeln!(out, "Unsupported: {issue}")?;
    }
    for pending in &report.provider_checks {
        writeln!(out, "Needs provider: {pending}")?;
    }
    for diagnostic in &report.diagnostics {
        writeln!(
            out,
            "{}[{}] {}: {}",
            diagnostic.severity, diagnostic.code, diagnostic.path, diagnostic.message
        )?;
    }
    ensure!(
        report.unsupported.is_empty(),
        "unsupported Dev Container settings"
    );
    writeln!(out, "Static compatibility checks passed.")?;
    Ok(())
}
