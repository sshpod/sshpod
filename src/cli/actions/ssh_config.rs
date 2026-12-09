//! Print a host entry and relay a standard OpenSSH session to a workspace.

use std::io::{self, Write};

use anyhow::{Result, ensure};

use crate::{config::Store, provider::validate_name, workspace};

// The client speaks SSH through this connection. The project supplies the
// daemon and host keys. Only the numeric port is passed into this fixed script.
const CONNECT: &str = r#"
if command -v socat >/dev/null 2>&1; then
    exec socat STDIO "TCP:127.0.0.1:$1,connect-timeout=5"
fi
if command -v busybox >/dev/null 2>&1 && busybox --list | grep -qx nc; then
    exec busybox nc 127.0.0.1 "$1"
fi
printf '%s\n' 'Install socat or BusyBox nc in the workspace image to use OpenSSH' >&2
exit 1
"#;

/// Print a host entry without writing to the user's SSH configuration.
/// # Errors
///
/// Returns an error for an invalid name, unavailable target, or write failure.
pub fn execute(
    workspace: &str,
    provider: Option<&str>,
    port: u16,
    user: Option<&str>,
) -> Result<()> {
    execute_with_agent(workspace, provider, port, user, false)
}

/// Print a host entry with explicitly controlled SSH agent forwarding.
/// # Errors
///
/// Returns an error if the target, options, or output cannot be resolved.
pub fn execute_with_agent(
    workspace: &str,
    provider: Option<&str>,
    port: u16,
    user: Option<&str>,
    forward_agent: bool,
) -> Result<()> {
    ensure!(port != 0, "SSH server port must be between 1 and 65535");
    if let Some(user) = user {
        validate_name(user, "SSH user")?;
    }
    let provider = workspace::connection_provider(&Store::discover()?, workspace, provider)?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "Host {}.{}.sshpod",
        alias_component(workspace),
        alias_component(&provider)
    )?;
    writeln!(
        out,
        "  ForwardAgent {}",
        if forward_agent { "yes" } else { "no" }
    )?;
    if let Some(user) = user {
        writeln!(out, "  User {user}")?;
    }
    writeln!(
        out,
        "  ProxyCommand sshpod ssh-proxy {workspace} --provider {provider} --port {port}"
    )?;
    Ok(())
}

fn alias_component(name: &str) -> String {
    // Escape the separator and the escape character to keep target names distinct.
    name.replace('_', "_u").replace('.', "_d")
}

/// Relay standard input and output to the container's loopback SSH port.
/// # Errors
///
/// Returns an error if the target cannot be entered or the relay cannot run.
pub fn proxy(workspace: &str, provider: Option<&str>, port: u16) -> Result<()> {
    ensure!(port != 0, "SSH server port must be between 1 and 65535");
    workspace::enter(
        &Store::discover()?,
        workspace,
        provider,
        Some(&[
            "/bin/sh".into(),
            "-c".into(),
            CONNECT.into(),
            "sshpod-ssh-proxy".into(),
            port.to_string(),
        ]),
    )
}
