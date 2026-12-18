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
        /// Include session file metadata in this observation.
        secrets: bool,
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
            secrets,
            workspace,
            provider,
        } => workspace_status(
            workspace,
            workspace::status(
                &Store::discover()?,
                workspace,
                provider.as_deref(),
                *secrets,
            )?,
            *secrets,
            false,
        )?,
        Inspection::Providers => providers()?,
        Inspection::Doctor => json!({ "podman_version": podman::version()? }),
    };
    write_value(&result)
}

pub(super) fn write_value(value: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value).context("write inspection JSON")?;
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
                            "state": state_label(target.state),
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

pub(super) fn workspace_status(
    name: &str,
    state: workspace::Status,
    secrets: bool,
    health: bool,
) -> Result<Value> {
    let setup = match state.setup {
        SetupState::Complete => "complete",
        SetupState::PendingHooks => "pending-hooks",
        SetupState::InterruptedRebuild => "interrupted-rebuild",
        SetupState::PendingPurge => "pending-purge",
    };
    let mut value = json!({
        "workspace": name,
        "provider": state.provider,
        "container": state.container,
        "state": state_label(state.observed),
        "source": display_source(&state.source),
        "devcontainer": state.devcontainer,
        "git_ref": state.git_ref,
        "git_checkout_ref": state.git_checkout_ref,
        "git_branch": state.git_branch,
        "git_remote_ref": state.git_remote_ref,
        "git_warnings": state.git_warnings,
        "subdir": state.subdir,
        "subdir_error": state.subdir_error,
        "pending_hook": state.pending_hook.map(crate::config::Hook::name),
        "setup": setup,
        "recovery": state.setup.recovery(name, &state.provider),
        "started_at": state.started_at.map(|time| time.to_string()),
        "uptime_seconds": state.uptime_seconds,
        "health": state.health,
        "security_options": state.security_options,
        "observed_capability_additions": state.observed_capability_additions,
        "network_mode": state.network_mode,
        "recorded_raw_run_args": state.recorded_raw_run_args,
        "requested_ports": state.ports.requested,
        "published_ports": state.ports.published,
        "remote_user": state.identity.user,
        "user_mapping": state.identity.mapping,
        "remote_user_source": state.identity.source,
        "image_metadata": state.identity.metadata.unwrap_or("unavailable"),
        "agent_mount": state.agent_mount,
    });
    if !state.secret_mappings.is_empty() {
        value.as_object_mut().context("status object")?.insert(
            "secret_mappings".into(),
            serde_json::to_value(&state.secret_mappings)?,
        );
    }
    if secrets {
        let object = value.as_object_mut().context("status object")?;
        let observations = state.secrets.and_then(|inventory| {
            if inventory.skipped {
                object.insert("secrets_skipped".into(), Value::Bool(true));
            }
            if inventory.incomplete {
                object.insert("secrets_incomplete".into(), Value::Bool(true));
                if inventory.observations.is_empty() {
                    return None;
                }
            }
            Some(inventory.observations)
        });
        object.insert("secrets".into(), serde_json::to_value(observations)?);
    }
    if health {
        value.as_object_mut().context("status object")?.insert(
            "workspace_health".into(),
            serde_json::to_value(state.workspace_health)?,
        );
    }
    Ok(value)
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
                    "type": provider.transport.kind(),
                    "host": provider.transport.host(),
                    "podman": provider.transport.podman(),
                    "ssh_args": provider.transport.ssh_args(),
                    "allow": provider.allow,
                    "restart": provider.restart.as_str(),
                    "default": config.default_provider.as_deref() == Some(name),
                })
            })
            .collect(),
    ))
}
