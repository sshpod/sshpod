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
    execute_with_provider(config, None)
}

/// Inspect the current checkout and optionally report provider readiness.
///
/// # Errors
///
/// Returns an error if the config is invalid, an unsupported property or a
/// provider problem is found, or the report cannot be written.
pub fn execute_with_provider(config: Option<&str>, provider: Option<&str>) -> Result<()> {
    let report = crate::workspace::check_compatibility(&std::env::current_dir()?, config);
    let requirements = report.as_ref().map_or_else(
        |_| super::provider_doctor::Requirements::default(),
        |report| super::provider_doctor::Requirements {
            compose: report.needs_compose,
            features: report.needs_features,
        },
    );
    let compatibility = report.and_then(|report| report_compatibility(&report));
    let readiness = provider.map_or(Ok(()), |name| {
        super::provider_doctor::execute_for_requirements(name, false, requirements)
    });
    compatibility.and(readiness)
}

fn report_compatibility(report: &crate::workspace::Compatibility) -> Result<()> {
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
