use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use super::{
    AuthorizationOptions, Transport, alias_component, check_banner, executable, host_alias,
    managed::{Destination, Entry},
    prepare_entry, render_entry, validate_sshd_config,
};
use crate::{
    config::{Config, Store},
    provider::validate_name,
    workspace::{self, OpenSshSetup},
};

pub(super) fn destination(
    config: &Config,
    alias: &str,
    file: Option<&Path>,
) -> Result<Destination> {
    Destination::resolve(
        file.or_else(|| config.ssh_config_files.get(alias).map(PathBuf::as_path)),
        config.ssh_config_path.as_deref(),
    )
}

fn select_provider(
    config: &Config,
    workspace: &str,
    provider: Option<&str>,
    file: Option<&Path>,
) -> Result<String> {
    validate_name(workspace, "workspace")?;
    if let Some(provider) = provider {
        validate_name(provider, "provider")?;
        return Ok(provider.to_owned());
    }
    let prefix = format!("{}.", alias_component(workspace));
    let base = Destination::resolve(file, config.ssh_config_path.as_deref())?;
    let mut aliases = base.aliases(&prefix)?;
    if file.is_none() {
        aliases.extend(
            config
                .ssh_config_files
                .keys()
                .filter(|alias| alias.starts_with(&prefix))
                .cloned(),
        );
    }
    aliases.sort_unstable();
    aliases.dedup();
    match aliases.as_slice() {
        [] => workspace::configured_connection_provider(config, workspace, None),
        [alias] => {
            let encoded = alias
                .strip_prefix(&prefix)
                .and_then(|name| name.strip_suffix(".sshpod"))
                .context("invalid managed workspace alias")?;
            // Decode in this order so an escaped literal "_d" stays literal.
            let provider = encoded.replace("_d", ".").replace("_u", "_");
            validate_name(&provider, "provider")?;
            ensure!(
                host_alias(workspace, &provider) == *alias,
                "invalid managed workspace alias {alias:?}"
            );
            Ok(provider)
        }
        _ => anyhow::bail!(
            "multiple managed OpenSSH targets for workspace {workspace:?}; specify --provider"
        ),
    }
}

/// Update the selected managed Host, inheriting options omitted by the caller.
///
/// # Errors
///
/// Returns an error if settings conflict, a recorded entry is malformed, or the update fails.
pub fn execute_managed_update(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    file: Option<&Path>,
    stdio: bool,
    companion: bool,
    forward_agent: Option<bool>,
) -> Result<()> {
    let transport = match (options.port, options.sshd_config, stdio, companion) {
        (None, None, false, false) => None,
        (None, None, false, true) => Some(Transport::Companion),
        (Some(port), None, false, false) if port != 0 => Some(Transport::Loopback(port)),
        (None, path, _, false) => {
            if let Some(path) = path {
                validate_sshd_config(path)?;
            }
            Some(Transport::Stdio(path.map(str::to_owned)))
        }
        _ => anyhow::bail!("conflicting or invalid OpenSSH transport options"),
    };
    write(workspace, provider, options, file, transport, forward_agent)
}

pub(super) fn write(
    workspace: &str,
    provider: Option<&str>,
    options: &AuthorizationOptions<'_>,
    file: Option<&Path>,
    transport: Option<Transport>,
    forward_agent: Option<bool>,
) -> Result<()> {
    if let Some(user) = options.user {
        validate_name(user, "SSH user")?;
    }
    let store = Store::discover()?;
    let config = store.load()?;
    let selected = select_provider(&config, workspace, provider, file)?;
    workspace::configured_connection_provider(&config, workspace, Some(&selected))?;
    let alias = host_alias(workspace, &selected);
    let target_file = destination(&config, &alias, file)?;
    let original = target_file.entry(&alias)?;
    let existing = original
        .as_deref()
        .map(|text| Entry::parse(&alias, text))
        .transpose()?;
    let effective_transport = transport
        .as_ref()
        .or_else(|| existing.as_ref().map(|entry| &entry.transport))
        .unwrap_or(&Transport::Stdio(None));
    let executable = executable::path()?;
    let executable = executable::text(&executable)?;
    let user = options
        .user
        .or_else(|| existing.as_ref().and_then(|entry| entry.user.as_deref()));
    let detected = prepare_entry(
        &store,
        workspace,
        &selected,
        &AuthorizationOptions { user, ..*options },
        effective_transport,
        user.is_none(),
    )?;
    let (entry, option_updates) = if let Some(existing) = &existing {
        existing.update(
            executable,
            transport,
            options.user.or(detected.as_deref()),
            forward_agent,
        )?
    } else {
        let rendered = render_entry(
            &alias,
            executable,
            workspace,
            &selected,
            effective_transport,
            user.or(detected.as_deref()),
            forward_agent.unwrap_or(false),
        )?;
        (String::from_utf8(rendered)?, Vec::new())
    };
    if file.is_some()
        && config
            .ssh_config_files
            .get(&alias)
            .is_none_or(|path| path != target_file.path())
    {
        // Record the operator's chosen route before changing the separate SSH
        // file. A failed or interrupted write can then retry in that file.
        store
            .commit(|current| {
                workspace::configured_connection_provider(current, workspace, Some(&selected))?;
                current
                    .ssh_config_files
                    .insert(alias.clone(), target_file.path().to_owned());
                Ok(())
            })
            .context("remember managed SSH file destination")?;
    }
    let changed = store
        .commit(|current| {
            workspace::configured_connection_provider(current, workspace, Some(&selected))?;
            ensure!(
                destination(current, &alias, None)?.path() == target_file.path(),
                "managed OpenSSH file selection changed during the update; retry"
            );
            if provider.is_none() {
                ensure!(
                    select_provider(current, workspace, None, file)? == selected,
                    "managed OpenSSH target selection changed during the update; retry"
                );
            }
            target_file.write(&alias, original.as_deref(), &entry)
        })
        .context("save managed SSH entry")?;
    let mut out = io::stdout().lock();
    let report = if changed { "Wrote" } else { "Kept" };
    writeln!(
        out,
        "{report} OpenSSH host {alias:?} to {}",
        target_file.path().display()
    )?;
    for change in option_updates {
        writeln!(out, "  {change}")?;
    }
    target_file.hint(&alias);
    Ok(())
}

/// Repair executable paths in the selected managed file.
///
/// # Errors
///
/// Returns an error if a marked entry cannot be interpreted or the file cannot be safely updated.
pub fn refresh_managed(file: Option<&Path>) -> Result<()> {
    let config = Store::discover()?.load()?;
    let target = Destination::resolve(file, config.ssh_config_path.as_deref())?;
    let executable = executable::path()?;
    let changed = target.refresh(executable::text(&executable)?)?;
    let mut out = io::stdout().lock();
    if changed.is_empty() {
        writeln!(
            out,
            "No ProxyCommand executables to refresh in {}",
            target.path().display()
        )?;
    }
    for alias in changed {
        writeln!(
            out,
            "Updated ProxyCommand executable for {alias:?} in {}",
            target.path().display()
        )?;
    }
    Ok(())
}

/// Inspect an existing entry and probe its running workspace without provisioning.
///
/// # Errors
///
/// Returns an error for a missing or invalid entry, executable, or applicable workspace probe.
pub fn verify_managed(workspace: &str, provider: Option<&str>, file: Option<&Path>) -> Result<()> {
    let store = Store::discover()?;
    let config = store.load()?;
    let provider = select_provider(&config, workspace, provider, file)?;
    let alias = host_alias(workspace, &provider);
    let target = destination(&config, &alias, file)?;
    let original = target.entry(&alias)?.with_context(|| {
        format!(
            "no managed OpenSSH host {alias:?} in {}",
            target.path().display()
        )
    })?;
    let entry = Entry::parse(&alias, &original)?;
    ensure!(
        executable::locate(Path::new(&entry.executable))
            .is_some_and(|path| executable::usable(&path)),
        "ProxyCommand executable {:?} for {alias:?} is missing or not executable; run sshpod ssh-config --refresh --file {}",
        entry.executable,
        crate::provider::shell_quote(
            target
                .path()
                .to_str()
                .context("managed SSH config path must be UTF-8")?
        )
    );

    let keys = if matches!(
        entry.transport,
        Transport::Stdio(None) | Transport::Companion
    ) {
        let login = workspace::setup_openssh(
            &store,
            workspace,
            &provider,
            OpenSshSetup {
                check: true,
                detect_user: entry.user.is_some(),
                verify_keys: true,
                expected_user: entry.user.as_deref(),
                authorization: None,
            },
        )
        .context("check workspace public-key authorization")?;
        if entry.user.is_some() && entry.user != login {
            "authorization unchecked for the selected login user"
        } else {
            "workspace authorized keys present"
        }
    } else {
        "authorization managed by the selected SSH server"
    };
    let outcome = if matches!(entry.transport, Transport::Companion) {
        "skipped SSH banner probe (sshpod-agent requires staging)"
    } else {
        // Probe with this binary and validated arguments. A config file can
        // name any executable, which verification must never run.
        check_banner(
            &executable::path()?,
            workspace,
            &provider,
            &entry.transport,
            true,
        )?;
        "received SSH banner"
    };
    writeln!(
        io::stdout().lock(),
        "Verified managed OpenSSH host {alias:?} in {} ({outcome}, {keys})",
        target.path().display()
    )?;
    Ok(())
}

pub(super) fn remove(workspace: &str, provider: Option<&str>, file: Option<&Path>) -> Result<()> {
    let (alias, target, changed) = remove_entry(&Store::discover()?, workspace, provider, file)?;
    let report = if changed {
        "Removed"
    } else {
        "No entry to remove for"
    };
    writeln!(
        io::stdout().lock(),
        "{report} OpenSSH host {alias:?} in {}",
        target.path().display()
    )?;
    Ok(())
}

pub(super) fn remove_entry(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    file: Option<&Path>,
) -> Result<(String, Destination, bool)> {
    store.commit(|config| {
        let provider = select_provider(config, workspace, provider, file)?;
        let alias = host_alias(workspace, &provider);
        let target = destination(config, &alias, file)?;
        let changed = target.update(&alias, None)?;
        if config
            .ssh_config_files
            .get(&alias)
            .is_some_and(|path| path == target.path())
        {
            config.ssh_config_files.remove(&alias);
        }
        Ok((alias, target, changed))
    })
}
