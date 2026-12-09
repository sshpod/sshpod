//! Machine-readable output for inspection commands.

use std::io::{self, Write};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::{
    config::{Config, Store},
    podman,
    workspace::{self, SetupState},
};

use super::list::{display_source, state_label};

/// An inspection request with JSON output.
#[derive(Debug, Eq, PartialEq)]
pub enum Inspection {
    /// All configured workspaces and provider targets.
    Workspaces,
    /// Details for one workspace target.
    Workspace {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when needed.
        provider: Option<String>,
    },
    /// Configured providers with connection details.
    Providers,
    /// Availability and version of the local Podman executable.
    Doctor,
}

/// Write a single JSON value to stdout.
/// # Errors
///
/// Returns an error if inspection or writing the result fails.
pub fn execute(inspection: &Inspection) -> Result<()> {
    let result = match inspection {
        Inspection::Workspaces => workspaces()?,
        Inspection::Workspace {
            workspace,
            provider,
        } => status(workspace, provider.as_deref())?,
        Inspection::Providers => providers()?,
        Inspection::Doctor => json!({ "podman_version": podman::version()? }),
    };
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &result).context("write inspection JSON")?;
    writeln!(out).context("finish inspection JSON")
}

fn workspaces() -> Result<Value> {
    let rows = workspace::list(&Store::discover()?)?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| {
                let targets: Vec<_> = row
                    .targets
                    .iter()
                    .map(|target| {
                        json!({
                            "provider": target.provider,
                            "state": state_label(&target.state),
                            "source": display_source(&target.source),
                            "setup_pending": target.setup_pending,
                        })
                    })
                    .collect();
                json!({ "workspace": row.workspace, "targets": targets })
            })
            .collect(),
    ))
}

fn status(name: &str, provider: Option<&str>) -> Result<Value> {
    let state = workspace::status(&Store::discover()?, name, provider)?;
    let setup = match state.setup {
        SetupState::Complete => "complete",
        SetupState::PendingHooks => "pending-hooks",
        SetupState::InterruptedRebuild => "interrupted-rebuild",
    };
    Ok(json!({
        "workspace": name,
        "provider": state.provider,
        "container": state.container,
        "state": state_label(&state.observed),
        "source": display_source(&state.source),
        "devcontainer": state.devcontainer,
        "git_ref": state.git_ref,
        "pending_hook": state.pending_hook.map(crate::config::Hook::name),
        "setup": setup,
        "started_at": state.started_at.map(|time| time.to_string()),
        "uptime_seconds": state.uptime_seconds,
        "health": state.health,
    }))
}

fn providers() -> Result<Value> {
    let config = Config::load()?;
    Ok(Value::Array(
        config
            .providers
            .iter()
            .map(|(name, provider)| {
                json!({
                    "name": name,
                    "type": provider.kind(),
                    "host": provider.host(),
                    "podman": provider.podman(),
                    "default": config.default_provider.as_deref() == Some(name),
                })
            })
            .collect(),
    ))
}
