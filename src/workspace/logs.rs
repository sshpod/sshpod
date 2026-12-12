//! Keep the latest bounded provisioning timeline on the client.

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::{
    config::Store,
    progress::{self, Level, MAX_BYTES, Timeline},
    provider::validate_name,
};

use super::{new_token, preferred, resolve_configured_target, selection};

// Use fixed messages because error chains can include repository or subprocess data.
pub(super) fn record_failure(reason: &'static str) {
    progress::record_progress(Level::Error, format_args!("{reason}"));
}

pub(super) fn record_attempt<T>(
    store: &Store,
    workspace: &str,
    provider: &str,
    operation: &str,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let (result, timeline) = progress::capture_attempt(workspace, provider, operation, run);
    save_or_warn(store, workspace, provider, &timeline);
    result
}

pub(super) fn save_or_warn(store: &Store, workspace: &str, provider: &str, timeline: &Timeline) {
    if save_log(store, workspace, provider, timeline).is_err() {
        progress::emit(
            Level::Warn,
            format_args!("Could not save the local workspace log"),
        );
    }
}

fn log_directory(store: &Store, workspace: &str, create: bool) -> Result<PathBuf> {
    let root = store
        .path()
        .parent()
        .context("configuration has no parent directory")?
        .join("logs");
    let directory = root.join(workspace);
    for path in [&root, &directory] {
        if create {
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error).context("create private logs directory"),
            }
        }
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode().trailing_zeros() >= 6,
            "workspace logs require a private directory"
        );
    }
    Ok(directory)
}

fn save_log(store: &Store, workspace: &str, provider: &str, timeline: &Timeline) -> Result<()> {
    let directory = log_directory(store, workspace, true)?;
    let destination = log_path(&directory, provider);
    let temporary = directory.join(format!(".log-{}", new_token()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let written = (|| -> io::Result<()> {
        timeline.write_to(&mut file)?;
        file.sync_all()?;
        fs::rename(&temporary, destination)
    })();
    if written.is_err() {
        let _cleanup = fs::remove_file(&temporary);
    }
    written.context("save latest workspace log")
}

pub(crate) fn read_latest_log(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
) -> Result<String> {
    validate_name(workspace, "workspace")?;
    let directory = log_directory(store, workspace, false)
        .with_context(|| format!("no provisioning log available for workspace {workspace:?}"))?;
    let provider = if let Some(name) = provider {
        validate_name(name, "provider")?;
        name.to_owned()
    } else {
        let config = store.load()?;
        if config.workspaces.contains_key(workspace) {
            resolve_configured_target(&config, workspace, None)?.provider_name
        } else {
            let candidates = config
                .providers
                .keys()
                .filter(|name| log_path(&directory, name).is_file())
                .cloned()
                .collect::<Vec<_>>();
            ensure!(
                !candidates.is_empty(),
                "no registered provider has a provisioning log for {workspace:?}; specify --provider to read an archived log"
            );
            selection::choose_provider(workspace, &candidates, preferred(&config, &candidates))?
        }
    };
    let path = log_path(&directory, &provider);
    let metadata = fs::symlink_metadata(&path).with_context(|| {
        format!("no provisioning log for {workspace:?} on provider {provider:?}")
    })?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode().trailing_zeros() >= 6,
        "workspace log is not a private regular file"
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_BYTES as u64)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn log_path(directory: &Path, provider: &str) -> PathBuf {
    directory.join(format!("{provider}.log"))
}
