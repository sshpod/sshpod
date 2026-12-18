//! List, register, and remove provider definitions in the local configuration.

mod show;
pub use show::execute as show;

use std::{
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};

use crate::{
    config::{Config, Store},
    provider::{Provider, default_local_podman, default_ssh_podman},
};

use super::table::{self, Cell, Presentation};

const HEADINGS: [&str; 6] = ["NAME", "TYPE", "HOST", "PODMAN", "DEFAULT", "ALLOW"];

/// Print configured providers.
///
/// # Errors
///
/// Returns an error when configuration cannot be read or output cannot be written.
pub fn list() -> Result<()> {
    let config = Config::load()?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let default_provider = config.default_provider.as_deref();
    let mut rows = Vec::with_capacity(config.providers.len());
    for (name, provider) in config.providers {
        let allow = provider
            .allow
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let provider = provider.transport;
        let default = if default_provider == Some(name.as_str()) {
            "yes"
        } else {
            "-"
        };
        rows.push([
            name,
            provider.kind().into(),
            provider.host().unwrap_or("-").into(),
            provider.podman().into_owned(),
            default.into(),
            allow,
        ]);
    }
    if let Some(presentation) = Presentation::for_stdout(&stdout) {
        if rows.is_empty() {
            writeln!(
                out,
                "No providers configured. Run sshpod provider add to register one."
            )
        } else {
            let cells: Vec<_> = rows
                .iter()
                .map(|[name, kind, host, podman, default, allow]| {
                    [
                        Cell::new(name.as_str()),
                        Cell::new(kind.as_str()),
                        Cell::new(host.as_str()),
                        Cell::new(podman.as_str()).keep_end(),
                        Cell::new(default.as_str()),
                        Cell::new(allow.as_str()),
                    ]
                })
                .collect();
            table::write(&mut out, HEADINGS, &cells, presentation)
        }
    } else {
        write_plain(&mut out, &rows)
    }
    .and_then(|()| out.flush())
    .context("failed to write provider list")
}

fn write_plain(out: &mut impl Write, rows: &[[String; 6]]) -> io::Result<()> {
    let mut widths = [0; 5];
    let rows =
        std::iter::once(HEADINGS).chain(rows.iter().map(|row| row.each_ref().map(String::as_str)));
    for row in rows.clone() {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in rows {
        for (width, cell) in widths.into_iter().zip(row) {
            write!(out, "{cell:width$}  ")?;
        }
        let [_, _, _, _, _, allow] = row;
        writeln!(out, "{allow}")?;
    }
    Ok(())
}

/// Add a provider to persistent configuration.
///
/// # Errors
///
/// Returns an error for invalid provider options or when configuration cannot be saved.
pub fn add(
    name: &str,
    provider_type: &str,
    host: Option<&str>,
    podman: Option<&str>,
    ssh_args: &[String],
) -> Result<()> {
    let provider = match (provider_type, host) {
        ("local", None) if ssh_args.is_empty() => Provider::Local {
            podman: podman.map_or_else(default_local_podman, PathBuf::from),
        },
        ("local", None) => bail!("local provider {name:?} does not accept --ssh-arg"),
        ("local", Some(_)) => bail!("local provider {name:?} does not accept --host"),
        ("ssh", Some(host)) => Provider::Ssh {
            host: host.to_owned(),
            podman: podman.map_or_else(default_ssh_podman, ToOwned::to_owned),
            ssh_args: ssh_args.to_vec(),
        },
        ("ssh", None) => bail!("SSH provider {name:?} requires --host <SSH_CONFIG_HOST>"),
        (kind, _) => bail!("unsupported provider type {kind:?}; expected local or ssh"),
    };
    let store = Store::discover()?;
    store.commit(|config| config.add_provider(name, provider))?;
    writeln!(
        io::stdout().lock(),
        "Added provider {name:?} to {}",
        store.path().display()
    )
    .context("failed to write provider result")
}

/// Delete a provider and its workspace target bindings from persistent configuration.
///
/// # Errors
///
/// Returns an error when the provider is missing or configuration cannot be saved.
pub fn delete(name: &str) -> Result<()> {
    let store = Store::discover()?;
    // Held from before the first read through the commit, and fails fast while
    // any operation holds one of the provider's targets. No other delete, and
    // so no re-add with new targets, can slip between the read and the commit.
    // A mistyped name leaves an empty lock file with a hashed name behind.
    let _provider = store.lock_provider_exclusive(name)?;
    let observed = store
        .load()?
        .providers
        .remove(name)
        .with_context(|| format!("provider {name:?} does not exist"))?;
    // A backstop for releases that predate the provider lock and bypass it:
    // the commit deletes only the provider observed above.
    store.commit(|config| config.delete_provider(name, &observed))?;
    writeln!(
        io::stdout().lock(),
        "Deleted provider {name:?}; existing containers and source directories were not deleted"
    )
    .context("failed to write provider result")
}
