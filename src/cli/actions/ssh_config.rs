//! Manage a host entry and relay a standard OpenSSH session to a workspace.

mod managed;

use std::{
    fs,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::Store,
    podman::RelayNetworkError,
    provider::{probe, validate_name},
    workspace::{self, OpenSshSetup, OpenSshTransport},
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

// Only the optional config path is passed to this fixed script.
const CONNECT_STDIO: &str = include_str!("ssh_stdio.sh");
const AUTHORIZE: &str = include_str!("ssh_authorize.sh");

#[derive(Clone, Copy)]
enum Transport<'a> {
    Loopback(u16),
    Stdio(Option<&'a str>),
}

pub(crate) fn validate_sshd_config(path: &str) -> Result<()> {
    ensure!(
        path.starts_with('/') && path.len() <= 1024 && !path.chars().any(char::is_control),
        "--sshd-config must be an absolute container path of at most 1024 bytes with no control characters"
    );
    Ok(())
}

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
    execute_entry(
        workspace,
        provider,
        &AuthorizationOptions {
            port: Some(port),
            sshd_config: None,
            user,
            forward_agent,
            check,
            agent: false,
            files: &[],
        },
        EntryDestination::Stdout,
    )
}

/// Print an OpenSSH entry for an inetd-mode server, optionally checking its banner.
///
/// # Errors
///
/// Returns an error if the config path, workspace, or executable is invalid,
/// the requested probe fails, or the entry cannot be written.
pub fn execute_stdio_checked(
    workspace: &str,
    provider: Option<&str>,
    sshd_config: Option<&str>,
    user: Option<&str>,
    forward_agent: bool,
    check: bool,
) -> Result<()> {
    execute_entry(
        workspace,
        provider,
        &AuthorizationOptions {
            port: None,
            sshd_config,
            user,
            forward_agent,
            check,
            agent: false,
            files: &[],
        },
        EntryDestination::Stdout,
    )
}

/// Options for generating an OpenSSH entry with optional client key authorization.
pub struct AuthorizationOptions<'a> {
    /// Loopback port, or stdio when omitted.
    pub port: Option<u16>,
    /// Optional absolute container path to `sshd_config` in stdio mode.
    pub sshd_config: Option<&'a str>,
    /// OpenSSH login user to print in the entry.
    pub user: Option<&'a str>,
    /// Allow agent forwarding in the generated entry.
    pub forward_agent: bool,
    /// Verify the banner, detect an omitted login user, and use `BatchMode`.
    pub check: bool,
    /// Read public keys from the local SSH agent.
    pub agent: bool,
    /// Read public keys from these local files.
    pub files: &'a [PathBuf],
}

/// Install validated public keys for the workspace session user and print its Host entry.
///
/// # Errors
///
/// Returns an error if the options or public keys are invalid, the requested
/// check or installation fails, or the configuration cannot be written.
pub fn execute_authorized(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
) -> Result<()> {
    ensure!(
        options.port.is_none() || options.sshd_config.is_none(),
        "--sshd-config conflicts with --port"
    );
    ensure!(
        options.agent || !options.files.is_empty(),
        "no public keys found; load a key into the local SSH agent or pass a populated --authorize-key file"
    );
    execute_entry(workspace, provider, options, EntryDestination::Stdout)
}

/// Upsert an OpenSSH entry in the selected managed file.
///
/// # Errors
///
/// Returns an error if the entry cannot be generated or the managed file cannot be updated safely.
pub fn execute_managed(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    file: Option<&Path>,
) -> Result<()> {
    execute_entry(
        workspace,
        provider,
        options,
        EntryDestination::Managed(file),
    )
}

/// Remove the selected target's entry from the managed file, if present.
///
/// An explicit provider also permits cleanup after the workspace binding was deleted.
///
/// # Errors
///
/// Returns an error if the target cannot be selected or the managed file cannot be updated safely.
pub fn remove_managed(workspace: &str, provider: Option<&str>, file: Option<&Path>) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let config = Store::discover()?.load()?;
    let provider = if let Some(provider) = provider {
        validate_name(provider, "provider")?;
        provider.to_owned()
    } else {
        workspace::configured_connection_provider(&config, workspace, None)?
    };
    let alias = host_alias(workspace, &provider);
    let destination = managed::Destination::resolve(file, config.ssh_config_path.as_deref())?;
    let report = if destination.update(&alias, None)? {
        "Removed"
    } else {
        "No entry to remove for"
    };
    writeln!(
        io::stdout().lock(),
        "{report} OpenSSH host {alias:?} in {}",
        destination.path().display()
    )?;
    Ok(())
}

pub(super) fn cleanup_managed(store: &Store, workspace: &str, provider: &str) {
    let alias = host_alias(workspace, provider);
    let cleanup = || -> Result<()> {
        let config = store.load()?;
        managed::Destination::resolve(None, config.ssh_config_path.as_deref())?
            .update(&alias, None)?;
        Ok(())
    };
    if let Err(error) = cleanup() {
        // After a successful delete, even delivering the warning is best effort.
        let _warning = writeln!(
            io::stderr().lock(),
            "Warning: could not remove OpenSSH host {alias:?}: {error:#}"
        );
    }
}

#[derive(Clone, Copy)]
enum EntryDestination<'a> {
    Stdout,
    Managed(Option<&'a Path>),
}

fn execute_entry(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    destination: EntryDestination<'_>,
) -> Result<()> {
    ensure!(
        options.port.is_none() || options.sshd_config.is_none(),
        "--sshd-config conflicts with --port"
    );
    let transport = options
        .port
        .map_or(Transport::Stdio(options.sshd_config), Transport::Loopback);
    match transport {
        Transport::Loopback(port) => {
            ensure!(port != 0, "SSH server port must be between 1 and 65535");
        }
        Transport::Stdio(Some(path)) => validate_sshd_config(path)?,
        Transport::Stdio(None) => {}
    }
    let AuthorizationOptions {
        user,
        forward_agent,
        check,
        ..
    } = *options;
    if let Some(user) = user {
        validate_name(user, "SSH user")?;
    }
    let store = Store::discover()?;
    let config = store.load()?;
    let provider = workspace::configured_connection_provider(&config, workspace, provider)?;
    let destination = match destination {
        EntryDestination::Stdout => None,
        EntryDestination::Managed(file) => Some(managed::Destination::resolve(
            file,
            config.ssh_config_path.as_deref(),
        )?),
    };
    let keys = if options.agent || !options.files.is_empty() {
        Some(super::ssh_authorize::collect(options.agent, options.files)?)
    } else {
        None
    };
    let executable = executable_path()?;
    let path = executable
        .to_str()
        .context("sshpod path must be UTF-8 to generate an OpenSSH entry")?;
    ensure!(
        !path.chars().any(char::is_control),
        "sshpod path contains a control character"
    );
    if check {
        check_banner(&executable, workspace, &provider, transport)?;
    }
    let detect_user = check && user.is_none();
    let detected = if detect_user || keys.is_some() {
        let setup = workspace::setup_openssh(
            &store,
            workspace,
            &provider,
            OpenSshSetup {
                check,
                detect_user,
                authorization: keys.as_ref().map(|keys| (AUTHORIZE, keys.as_bytes())),
            },
        );
        if keys.is_some() {
            setup.with_context(|| {
                format!(
                    "authorize SSH public keys for workspace {workspace:?} on provider {provider:?}"
                )
            })?
        } else {
            // Login discovery is best effort after a successful banner check.
            setup.ok().flatten()
        }
    } else {
        None
    };
    let alias = host_alias(workspace, &provider);
    let entry = render_entry(
        &alias,
        path,
        workspace,
        &provider,
        transport,
        user.or(detected.as_deref()),
        forward_agent,
    )?;
    if let Some(destination) = destination {
        destination.update(&alias, Some(&entry))?;
        writeln!(
            io::stdout().lock(),
            "Wrote OpenSSH host {alias:?} to {}",
            destination.path().display()
        )?;
        destination.hint(&alias);
    } else {
        io::stdout().lock().write_all(&entry)?;
    }
    Ok(())
}

fn render_entry(
    alias: &str,
    executable: &str,
    workspace: &str,
    provider: &str,
    transport: Transport<'_>,
    user: Option<&str>,
    forward_agent: bool,
) -> io::Result<Vec<u8>> {
    let quoted = quote_proxy_argument(executable);
    let mut out = Vec::new();
    writeln!(out, "Host {alias}")?;
    writeln!(
        out,
        "  ForwardAgent {}",
        if forward_agent { "yes" } else { "no" }
    )?;
    if let Some(user) = user {
        writeln!(out, "  User {user}")?;
    }
    writeln!(out, "  ServerAliveInterval 15\n  ServerAliveCountMax 3")?;
    write!(
        out,
        "  ProxyCommand {quoted} ssh-proxy {workspace} --provider {provider}"
    )?;
    match transport {
        Transport::Loopback(port) => write!(out, " --port {port}")?,
        Transport::Stdio(config) => {
            write!(out, " --stdio")?;
            if let Some(path) = config {
                write!(out, " --sshd-config {}", quote_proxy_argument(path))?;
            }
        }
    }
    writeln!(out)?;
    Ok(out)
}

fn check_banner(
    executable: &Path,
    workspace: &str,
    provider: &str,
    transport: Transport<'_>,
) -> Result<()> {
    let port;
    let mut args = vec!["ssh-proxy", workspace, "--provider", provider];
    match transport {
        Transport::Loopback(value) => {
            port = value.to_string();
            args.extend(["--port", &port]);
        }
        Transport::Stdio(config) => {
            args.push("--stdio");
            if let Some(path) = config {
                args.extend(["--sshd-config", path]);
            }
        }
    }
    args.push("--check");
    let command = probe::client_command(executable, &args);
    let outcome = probe::run(command, Duration::from_secs(30), |bytes| {
        bytes.split_inclusive(|b| *b == b'\n').any(|line| {
            line.ends_with(b"\n")
                && (line.starts_with(b"SSH-2.0-") || line.starts_with(b"SSH-1.99-"))
        })
    })
    .context("verify workspace SSH server and relay")?;
    let missing_banner = match transport {
        Transport::Loopback(_) => {
            "workspace relay did not receive an SSH identification line; check the daemon, port and relay tools"
        }
        Transport::Stdio(_) => {
            "workspace did not receive an SSH identification line; verify openssh-server is installed and sshd -i starts with the selected configuration"
        }
    };
    match outcome {
        probe::ProbeOutput::Matched => Ok(()),
        probe::ProbeOutput::TimedOut(_, _) => match transport {
            Transport::Loopback(_) => bail!("workspace SSH relay check timed out"),
            Transport::Stdio(_) => bail!("workspace SSH stdio check timed out: {missing_banner}"),
        },
        probe::ProbeOutput::Exceeded(_) => {
            bail!("workspace SSH relay check returned too much output")
        }
        probe::ProbeOutput::Completed(_, _, diagnostics) => {
            report_probe_failure(&diagnostics, transport, missing_banner)
        }
    }
}

fn report_probe_failure(
    diagnostics: &str,
    transport: Transport<'_>,
    missing_banner: &str,
) -> Result<()> {
    // Preserve typed guard errors from the loopback child. Stderr is diagnostic only.
    if matches!(transport, Transport::Loopback(_)) {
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
    bail!("{missing_banner}");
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

fn quote_proxy_argument(path: &str) -> String {
    // Protect the shell argument and OpenSSH's percent-token expansion independently.
    format!("'{}'", path.replace('%', "%%").replace('\'', "'\\''"))
}

fn host_alias(workspace: &str, provider: &str) -> String {
    format!(
        "{}.{}.sshpod",
        alias_component(workspace),
        alias_component(provider)
    )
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
    workspace::enter_openssh(
        &store,
        workspace,
        provider,
        &command,
        OpenSshTransport::Loopback,
        check,
    )
}

/// Run an inetd-mode OpenSSH server over the workspace's input and output.
///
/// # Errors
///
/// Returns an error if the config path is invalid or the workspace session
/// cannot be opened.
pub fn proxy_stdio_checked(
    workspace: &str,
    provider: Option<&str>,
    sshd_config: Option<&str>,
    check: bool,
) -> Result<()> {
    if let Some(path) = sshd_config {
        validate_sshd_config(path)?;
    }
    let store = Store::discover()?;
    let command = [
        "/bin/sh",
        "-c",
        CONNECT_STDIO,
        "sshpod-ssh-stdio",
        sshd_config.unwrap_or_default(),
    ]
    .map(str::to_owned);
    workspace::enter_openssh(
        &store,
        workspace,
        provider,
        &command,
        OpenSshTransport::Stdio,
        check,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_shell_characters_and_open_ssh_tokens_in_the_binary_path() {
        assert_eq!(
            super::quote_proxy_argument("/path with spaces/sshpod'%.bin"),
            "'/path with spaces/sshpod'\\''%%.bin'"
        );
    }
}
