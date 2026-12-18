//! Display only the fields explicitly selected for provider inspection.

use std::{
    io::{self, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    config::{ProviderConfig, Store},
    provider::{EffectiveSsh, Executor, shell_quote, validate_name},
    workspace,
};

use super::super::{json::write_value, list::state_label, provider_doctor};

#[derive(Serialize)]
struct WorkspaceView<'a> {
    workspace: &'a str,
    state: &'static str,
    setup_pending: bool,
}

struct ProviderView<'a> {
    name: &'a str,
    record: &'a ProviderConfig,
    default: bool,
    config: &'a Path,
    command: Option<String>,
    effective: Option<EffectiveSsh>,
    effective_error: Option<String>,
    workspaces: Vec<WorkspaceView<'a>>,
}

/// Show one provider's configuration, connection settings and workspace states.
///
/// # Errors
///
/// Returns an error for a missing provider, an output failure, or failed requested readiness checks.
pub fn execute(name: &str, json_output: bool, check: bool) -> Result<()> {
    validate_name(name, "provider")?;
    let store = Store::discover()?;
    let config = store.load()?;
    let record = config
        .providers
        .get(name)
        .with_context(|| format!("provider {name:?} does not exist"))?;
    let provider = &record.transport;
    let executor = Executor::new(name, provider);
    let command = executor
        .ssh_connection()
        .map(|args| format!("ssh {}", shell_words(&args)));
    let (effective, effective_error) = match executor.effective_ssh() {
        Ok(fields) => (fields, None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    let targets = workspace::list_configured(&config, Some(name));
    let workspaces = targets
        .iter()
        .flat_map(|workspace| {
            workspace.targets.iter().map(|target| WorkspaceView {
                workspace: &workspace.workspace,
                state: state_label(target.state),
                setup_pending: target.setup_pending,
            })
        })
        .collect();
    let report = ProviderView {
        name,
        record,
        default: config.default_provider.as_deref() == Some(name),
        config: store.path(),
        command,
        effective,
        effective_error,
        workspaces,
    };
    if json_output {
        let checks =
            check.then(|| provider_doctor::inspection_json(name, provider, record.restart));
        write_value(&report.json(checks.as_ref().map(|(report, _)| report)))?;
        ensure!(
            checks.is_none_or(|(_, passed)| passed),
            "provider readiness checks failed"
        );
    } else {
        report.write_text(&mut io::stdout().lock())?;
        if check {
            provider_doctor::execute(name, false)?;
        }
    }
    Ok(())
}

impl ProviderView<'_> {
    fn json(&self, doctor: Option<&Value>) -> Value {
        let transport = &self.record.transport;
        json!({
            "name": self.name,
            "type": transport.kind(),
            "host": transport.host(),
            "podman": transport.podman(),
            "allow": self.record.allow,
            "default": self.default,
            "forward_agent": self.record.forward_agent,
            "restart": self.record.restart.as_str(),
            "ssh_args": transport.ssh_args(),
            "command": self.command,
            "effective": self.effective,
            "effective_error": self.effective_error,
            "config": self.config.to_string_lossy(),
            "workspaces": self.workspaces,
            "doctor": doctor,
        })
    }

    fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        let provider = &self.record.transport;
        writeln!(
            out,
            "Provider: {} ({}, default: {})",
            self.name,
            provider.kind(),
            yes(self.default)
        )?;
        if let Some(host) = provider.host() {
            writeln!(out, "Host: {host}")?;
            let arguments = shell_words(provider.ssh_args());
            writeln!(out, "SSH args: {}", or_none(&arguments))?;
        }
        if let Some(command) = &self.command {
            writeln!(out, "Command: {command}")?;
        }
        if let Some(effective) = &self.effective {
            writeln!(
                out,
                "Effective: hostname {}, port {}, user {}, proxyjump {}",
                effective.hostname.as_deref().unwrap_or("unavailable"),
                effective
                    .port
                    .map_or_else(|| "unavailable".to_owned(), |port| port.to_string()),
                effective.user.as_deref().unwrap_or("unavailable"),
                effective.proxy_jump.as_deref().unwrap_or("none"),
            )?;
        } else if let Some(error) = &self.effective_error {
            writeln!(out, "Effective: unavailable ({error})")?;
        }
        writeln!(out, "Podman: {}", provider.podman().escape_debug())?;
        writeln!(out, "Forward agent: {}", yes(self.record.forward_agent))?;
        writeln!(out, "Restart: {}", self.record.restart.as_str())?;
        let allow = self
            .record
            .allow
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "Allow: {}", or_none(&allow))?;
        writeln!(
            out,
            "Config: {}",
            self.config.to_string_lossy().escape_debug()
        )?;
        let workspaces = self
            .workspaces
            .iter()
            .map(|target| {
                let state = if target.setup_pending && target.state == "running" {
                    "setup pending"
                } else {
                    target.state
                };
                format!("{} ({state})", target.workspace)
            })
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "Workspaces: {}", or_none(&workspaces))
    }
}

fn shell_words(args: &[String]) -> String {
    args.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

const fn or_none(value: &str) -> &str {
    if value.is_empty() { "none" } else { value }
}

const fn yes(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

    use serde_json::json;

    use super::ProviderView;
    use crate::{
        config::{AllowList, ProviderConfig},
        provider::Provider,
    };

    #[test]
    fn json_renders_non_utf8_paths_without_using_the_filesystem() {
        let record = ProviderConfig {
            transport: Provider::Local {
                podman: "podman".into(),
            },
            allow: AllowList::new(),
            forward_agent: false,
            restart: crate::config::RestartPolicy::No,
        };
        let view = ProviderView {
            name: "local",
            record: &record,
            default: false,
            config: Path::new(OsStr::from_bytes(b"/config-\xff/sshpod/config.yaml")),
            command: None,
            effective: None,
            effective_error: None,
            workspaces: Vec::new(),
        };

        assert_eq!(
            view.json(None).get("config"),
            Some(&json!("/config-\u{fffd}/sshpod/config.yaml"))
        );
    }
}
