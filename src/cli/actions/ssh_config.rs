//! Manage a host entry and relay a standard OpenSSH session to a workspace.

mod executable;
mod managed;
mod operations;
pub use operations::{execute_managed_update, refresh_managed, verify_managed};

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use super::ssh_authorize::{self, KeyPolicy};
use crate::{
    config::Store,
    podman::{NoAuthorizedKeys, RelayNetworkError},
    progress::{self, Level},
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

#[derive(Clone, PartialEq, Eq)]
enum Transport {
    Loopback(u16),
    Stdio(Option<String>),
    Companion,
}

impl Transport {
    fn label(&self) -> String {
        match self {
            Self::Loopback(port) => format!("loopback port {port}"),
            Self::Stdio(None) => "stdio".to_owned(),
            Self::Stdio(Some(_)) => "stdio with custom sshd_config".to_owned(),
            Self::Companion => "sshpod-agent".to_owned(),
        }
    }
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
    execute_native(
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
    execute_native(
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
    execute_native(workspace, provider, options, EntryDestination::Stdout)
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
    execute_native(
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
    operations::remove(workspace, provider, file)
}

pub(super) fn cleanup_managed(store: &Store, workspace: &str, provider: &str) {
    if let Err(error) = operations::remove_entry(store, workspace, Some(provider), None) {
        let alias = host_alias(workspace, provider);
        // After a successful delete, even delivering the warning is best effort.
        let _warning = writeln!(
            io::stderr().lock(),
            "Warning: could not remove OpenSSH host {alias:?}: {error:#}"
        );
    }
}

pub(super) fn warn_missing_authorization(workspace: &str, provider: &str) {
    let check = || -> Result<_> {
        let store = Store::discover()?;
        let config = store.load()?;
        let alias = host_alias(workspace, provider);
        let destination = operations::destination(&config, &alias, None)?;
        let Some(entry) = destination.entry(&alias)? else {
            return Ok(None);
        };
        let options = managed::Entry::parse(&alias, &entry)?;
        if !matches!(
            options.transport,
            Transport::Stdio(None) | Transport::Companion
        ) {
            return Ok(None);
        }
        let result = workspace::setup_openssh(
            &store,
            workspace,
            provider,
            OpenSshSetup {
                check: true,
                detect_user: false,
                verify_keys: true,
                expected_user: options.user.as_deref(),
                authorization: None,
            },
        );
        match result {
            Ok(_) => Ok(None),
            Err(error) if error.is::<NoAuthorizedKeys>() => Ok(Some(options.recovery_command())),
            Err(error) => Err(error),
        }
    };
    match check() {
        Ok(Some(command)) => progress::emit(
            Level::Warn,
            format_args!(
                "no authorized keys for workspace {workspace:?} on provider {provider:?}; run `{command}`"
            ),
        ),
        Ok(None) => (),
        Err(error) => progress::emit(
            Level::Warn,
            format_args!(
                "could not verify SSH authorization for workspace {workspace:?} on provider {provider:?}: {error:#}"
            ),
        ),
    }
}

/// Destination for the generated OpenSSH entry.
#[derive(Clone, Copy)]
pub enum EntryDestination<'a> {
    /// Print a raw Host entry.
    Stdout,
    /// Update the configured managed file, with an optional path override.
    Managed(Option<&'a Path>),
}

/// Generate an OpenSSH entry for the embedded sshpod-agent server.
///
/// # Errors
///
/// Returns an error if the configuration or authorized keys are invalid,
/// the requested check fails, or the entry cannot be written.
pub fn execute_companion(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    destination: EntryDestination<'_>,
) -> Result<()> {
    ensure!(
        options.port.is_none() && options.sshd_config.is_none(),
        "--sshpod-agent conflicts with --port and --sshd-config"
    );
    execute_entry(
        workspace,
        provider,
        options,
        destination,
        Transport::Companion,
    )
}

fn execute_native(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    destination: EntryDestination<'_>,
) -> Result<()> {
    ensure!(
        options.port.is_none() || options.sshd_config.is_none(),
        "--sshd-config conflicts with --port"
    );
    let transport = options.port.map_or(
        Transport::Stdio(options.sshd_config.map(str::to_owned)),
        Transport::Loopback,
    );
    match &transport {
        Transport::Loopback(port) => {
            ensure!(*port != 0, "SSH server port must be between 1 and 65535");
        }
        Transport::Stdio(Some(path)) => validate_sshd_config(path)?,
        Transport::Stdio(None) | Transport::Companion => {}
    }
    execute_entry(workspace, provider, options, destination, transport)
}

fn entry_keys(
    options: &AuthorizationOptions<'_>,
    transport: &Transport,
) -> Result<Option<ssh_authorize::Collected>> {
    if !options.agent && options.files.is_empty() {
        return Ok(None);
    }
    let policy = if matches!(transport, Transport::Companion) {
        KeyPolicy::Companion
    } else {
        KeyPolicy::OpenSsh
    };
    ssh_authorize::collect(options.agent, options.files, policy).map(Some)
}

fn execute_entry(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    destination: EntryDestination<'_>,
    transport: Transport,
) -> Result<()> {
    if let EntryDestination::Managed(file) = destination {
        return operations::write(
            workspace,
            provider,
            options,
            file,
            Some(transport),
            Some(options.forward_agent),
        );
    }
    if let Some(user) = options.user {
        validate_name(user, "SSH user")?;
    }
    let store = Store::discover()?;
    let config = store.load()?;
    let provider = workspace::configured_connection_provider(&config, workspace, provider)?;
    let executable = executable::path()?;
    let path = executable::text(&executable)?;
    let prepared = prepare_entry(
        &store,
        workspace,
        &provider,
        options,
        &transport,
        options.user.is_none(),
    )?;
    // Standard output carries only the entry.
    if let Some(authorized) = &prepared.authorized {
        progress::emit(Level::Info, format_args!("{authorized}"));
    }
    let detected = prepared.user;
    let alias = host_alias(workspace, &provider);
    let entry = render_entry(
        &alias,
        path,
        workspace,
        &provider,
        &transport,
        options.user.or(detected.as_deref()),
        options.forward_agent,
    )?;
    io::stdout().lock().write_all(&entry)?;
    Ok(())
}

/// What preparing an entry established in the workspace.
struct Prepared {
    /// The detected login user, when detection was requested.
    user: Option<String>,
    /// A confirmation of the public keys installed, without key material.
    authorized: Option<String>,
}

fn prepare_entry(
    store: &Store,
    workspace: &str,
    provider: &str,
    options: &AuthorizationOptions<'_>,
    transport: &Transport,
    detect_user: bool,
) -> Result<Prepared> {
    let user = options.user;
    let check = options.check;
    let keys = entry_keys(options, transport)?;
    let executable = check.then(executable::path).transpose()?;
    // The embedded server reads authorized_keys before writing its banner.
    if let Some(executable) = executable
        .as_ref()
        .filter(|_| !matches!(transport, Transport::Companion))
    {
        check_banner(executable, workspace, provider, transport, false)?;
    }
    let detect_user = check && detect_user;
    let verify_keys = check
        && keys.is_none()
        && matches!(transport, Transport::Stdio(None) | Transport::Companion);
    let detected = if detect_user || verify_keys || keys.is_some() {
        let setup = workspace::setup_openssh(
            store,
            workspace,
            provider,
            OpenSshSetup {
                check,
                detect_user,
                verify_keys,
                expected_user: user,
                authorization: keys
                    .as_ref()
                    .map(|keys| (AUTHORIZE, keys.payload.as_bytes())),
            },
        );
        if keys.is_some() {
            setup.with_context(|| {
                format!(
                    "authorize SSH public keys for workspace {workspace:?} on provider {provider:?}"
                )
            })?
        } else if verify_keys {
            setup.with_context(|| format!(
                "check public-key authorization for workspace {workspace:?} on provider {provider:?}; rerun with --authorize-agent or --authorize-key"
            ))?
        } else {
            // Login discovery is best effort after a successful banner check.
            setup.ok().flatten()
        }
    } else {
        None
    };
    if let Some(executable) = executable
        .as_ref()
        .filter(|_| matches!(transport, Transport::Companion))
    {
        check_banner(executable, workspace, provider, transport, false)?;
    }
    Ok(Prepared {
        user: detected,
        authorized: keys.map(|keys| {
            format!(
                "Authorized {} for workspace {workspace:?} on provider {provider:?}",
                keys.summary()
            )
        }),
    })
}

fn render_entry(
    alias: &str,
    executable: &str,
    workspace: &str,
    provider: &str,
    transport: &Transport,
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
    write_transport(&mut out, transport)?;
    writeln!(out)?;
    Ok(out)
}

fn write_transport(out: &mut impl Write, transport: &Transport) -> io::Result<()> {
    match transport {
        Transport::Loopback(port) => write!(out, " --port {port}")?,
        Transport::Stdio(config) => {
            write!(out, " --stdio")?;
            if let Some(path) = config {
                write!(out, " --sshd-config {}", quote_proxy_argument(path))?;
            }
        }
        Transport::Companion => write!(out, " --sshpod-agent")?,
    }
    Ok(())
}

fn check_banner(
    executable: &Path,
    workspace: &str,
    provider: &str,
    transport: &Transport,
    read_only: bool,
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
        Transport::Companion => args.push("--sshpod-agent"),
    }
    args.push("--check");
    if read_only {
        args.push("--verify-only");
    }
    let command = probe::client_command(executable, &args);
    let is_banner = |bytes: &[u8]| {
        bytes.split_inclusive(|b| *b == b'\n').any(|line| {
            line.ends_with(b"\n")
                && (line.starts_with(b"SSH-2.0-")
                    || (!matches!(transport, Transport::Companion)
                        && line.starts_with(b"SSH-1.99-")))
        })
    };
    let outcome = if matches!(transport, Transport::Companion) {
        probe::run_with_input_shutdown(command, Duration::from_secs(120), is_banner)
    } else {
        probe::run(command, Duration::from_secs(30), is_banner)
    }
    .context("verify workspace SSH server and relay")?;
    let missing_banner = match transport {
        Transport::Loopback(_) => {
            "workspace relay did not receive an SSH identification line; check the daemon, port and relay tools"
        }
        Transport::Stdio(_) => {
            "workspace did not receive an SSH identification line; verify openssh-server is installed and sshd -i starts with the selected configuration"
        }
        Transport::Companion => {
            "sshpod-agent did not send an SSH-2.0 identification line; check ~/.ssh/authorized_keys (use --authorize-agent or --authorize-key) and a writable, executable staging directory"
        }
    };
    match outcome {
        probe::ProbeOutput::Matched => Ok(()),
        probe::ProbeOutput::TimedOut(_, _) => match transport {
            Transport::Loopback(_) => bail!("workspace SSH relay check timed out"),
            Transport::Stdio(_) | Transport::Companion => {
                bail!("workspace SSH stdio check timed out: {missing_banner}")
            }
        },
        probe::ProbeOutput::Exceeded(_) if matches!(transport, Transport::Companion) => {
            bail!("workspace SSH relay check returned too much output: {missing_banner}")
        }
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
    transport: &Transport,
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
        if matches!(transport, Transport::Companion) {
            bail!("{missing_banner}\n{error}");
        }
        bail!("{error}");
    }
    bail!("{missing_banner}");
}

// Let the test harness reenter the proxy action from the banner subprocess.
#[cfg(test)]
pub(crate) static SESSION_TEST_EXECUTABLE: std::sync::OnceLock<PathBuf> =
    std::sync::OnceLock::new();

fn quote_proxy_argument(path: &str) -> String {
    // OpenSSH validates quotes before the shell sees the command. Its lexer
    // can reject the shell's single-quote splice or a backslash before a quote.
    if !path.contains(['\'', '\\']) {
        return format!("'{}'", path.replace('%', "%%"));
    }
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for ch in path.chars() {
        match ch {
            '%' => quoted.push('%'),
            '"' | '\\' | '$' | '`' => quoted.push('\\'),
            _ => (),
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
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
    proxy_loopback(workspace, provider, port, check, OpenSshTransport::Loopback)
}

fn proxy_loopback(
    workspace: &str,
    provider: Option<&str>,
    port: u16,
    check: bool,
    transport: OpenSshTransport,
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
        Some(&command),
        transport,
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
        Some(&command),
        OpenSshTransport::Stdio {
            managed_config: sshd_config.is_none(),
        },
        check,
    )
}

/// Probe an OpenSSH transport without creating host keys or staging files.
///
/// # Errors
///
/// Returns an error if the workspace is unavailable or the SSH probe cannot run.
pub fn proxy_verify(
    workspace: &str,
    provider: Option<&str>,
    port: Option<u16>,
    sshd_config: Option<&str>,
) -> Result<()> {
    if let Some(port) = port {
        return proxy_loopback(
            workspace,
            provider,
            port,
            true,
            OpenSshTransport::VerifyLoopback,
        );
    }
    if let Some(path) = sshd_config {
        validate_sshd_config(path)?;
    }
    let command = [
        "/bin/sh",
        "-c",
        CONNECT_STDIO,
        "sshpod-ssh-stdio",
        sshd_config.unwrap_or_default(),
        "",
        "verify",
    ]
    .map(str::to_owned);
    workspace::enter_openssh(
        &Store::discover()?,
        workspace,
        provider,
        Some(&command),
        OpenSshTransport::VerifyStdio,
        true,
    )
}

/// Run the embedded SSH server over the workspace's input and output.
///
/// # Errors
///
/// Returns an error if the workspace, verified release, or session is unavailable.
pub fn proxy_companion_checked(workspace: &str, provider: Option<&str>, check: bool) -> Result<()> {
    workspace::enter_openssh(
        &Store::discover()?,
        workspace,
        provider,
        Some(&["ssh-stdio".into()]),
        OpenSshTransport::Agent,
        check,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn quotes_shell_characters_and_open_ssh_tokens_in_the_binary_path() {
        assert_eq!(
            super::quote_proxy_argument("/path with spaces/sshpod'%.bin"),
            r#""/path with spaces/sshpod'%%.bin""#
        );
    }
}
