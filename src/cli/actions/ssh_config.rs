//! Print a host entry and relay a standard OpenSSH session to a workspace.

use std::{
    fs,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::Store,
    podman::RelayNetworkError,
    provider::{probe, validate_name},
    workspace,
};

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
    execute_checked(workspace, provider, port, user, forward_agent, false)
}

/// Optionally verify the OpenSSH relay before printing its configuration.
///
/// # Errors
///
/// Returns an error if the workspace or executable is invalid, the requested
/// probe fails, or the configuration cannot be written.
pub fn execute_checked(
    workspace: &str,
    provider: Option<&str>,
    port: u16,
    user: Option<&str>,
    forward_agent: bool,
    check: bool,
) -> Result<()> {
    ensure!(port != 0, "SSH server port must be between 1 and 65535");
    if let Some(user) = user {
        validate_name(user, "SSH user")?;
    }
    let provider = workspace::connection_provider(&Store::discover()?, workspace, provider)?;
    let executable = executable_path()?;
    let path = executable
        .to_str()
        .context("sshpod path must be UTF-8 to generate an OpenSSH entry")?;
    ensure!(
        !path.chars().any(char::is_control),
        "sshpod path contains a control character"
    );
    if check {
        let port = port.to_string();
        let command = probe::client_command(
            &executable,
            &[
                "ssh-proxy",
                workspace,
                "--provider",
                &provider,
                "--port",
                &port,
                "--check",
            ],
        );
        let outcome = probe::run(command, Duration::from_secs(30), |bytes| {
            bytes.split_inclusive(|b| *b == b'\n').any(|line| {
                line.ends_with(b"\n")
                    && (line.starts_with(b"SSH-2.0-") || line.starts_with(b"SSH-1.99-"))
            })
        })
        .context("verify workspace SSH server and relay")?;
        match outcome {
            probe::ProbeOutput::Matched => {}
            probe::ProbeOutput::TimedOut(_, _) => bail!("workspace SSH relay check timed out"),
            probe::ProbeOutput::Exceeded(_) => {
                bail!("workspace SSH relay check returned too much output")
            }
            probe::ProbeOutput::Completed(_, _, diagnostics) => {
                // Preserve typed guard errors, then report one bounded child
                // error. Stderr must never be accepted as an SSH banner.
                for error in [
                    RelayNetworkError::Unavailable,
                    RelayNetworkError::LocalHost,
                    RelayNetworkError::RemoteHost,
                    RelayNetworkError::Shared,
                ] {
                    let expected = format!("Error: {error}");
                    if diagnostics.lines().any(|line| line == expected) {
                        return Err(error.into());
                    }
                }
                if let Some(line) = diagnostics
                    .lines()
                    .find_map(|line| line.strip_prefix("Error: "))
                {
                    let mut error = String::new();
                    for character in line.chars() {
                        let escaped = character.escape_debug();
                        let length: usize = escaped.clone().map(char::len_utf8).sum();
                        if error.len() + length > 512 {
                            break;
                        }
                        error.extend(escaped);
                    }
                    bail!("{error}");
                }
                bail!(
                    "workspace relay did not receive an SSH identification line; check the daemon, port and relay tools"
                );
            }
        }
    }
    let quoted = quote_executable(path);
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
    writeln!(out, "  ServerAliveInterval 15\n  ServerAliveCountMax 3")?;
    writeln!(
        out,
        "  ProxyCommand {quoted} ssh-proxy {workspace} --provider {provider} --port {port}"
    )?;
    Ok(())
}

fn executable_path() -> Result<PathBuf> {
    let running = std::env::current_exe().context("locate sshpod executable")?;
    let original = fs::metadata(&running)
        .context("access the running sshpod executable; restart after upgrading")?;
    if let Some(invoked) = std::env::args_os().next().map(PathBuf::from)
        && invoked.is_absolute()
        && let Ok(candidate) = fs::metadata(&invoked)
        && (candidate.dev(), candidate.ino()) == (original.dev(), original.ino())
    {
        return Ok(invoked);
    }
    Ok(running)
}

fn quote_executable(path: &str) -> String {
    // Protect the shell path and OpenSSH's percent-token expansion independently.
    format!("'{}'", path.replace('%', "%%").replace('\'', "'\\''"))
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
    proxy_checked(workspace, provider, port, false)
}

/// Open the workspace relay, with non-interactive provider SSH for probes.
///
/// # Errors
///
/// Returns an error if the port, workspace or relay is unavailable.
pub fn proxy_checked(
    workspace: &str,
    provider: Option<&str>,
    port: u16,
    check: bool,
) -> Result<()> {
    ensure!(port != 0, "SSH server port must be between 1 and 65535");
    let store = Store::discover()?;
    let command = [
        "/bin/sh".into(),
        "-c".into(),
        CONNECT.into(),
        "sshpod-ssh-proxy".into(),
        port.to_string(),
    ];
    workspace::enter_ssh_relay(&store, workspace, provider, &command, check)
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_shell_characters_and_open_ssh_tokens_in_the_binary_path() {
        assert_eq!(
            super::quote_executable("/path with spaces/sshpod'%.bin"),
            "'/path with spaces/sshpod'\\''%%.bin'"
        );
    }
}
