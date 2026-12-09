//! Attach a shell or execute an argument vector inside a running workspace.

use crate::{config::Store, workspace};
use anyhow::Result;

/// Replace the CLI with an attached Podman or OpenSSH client.
///
/// # Errors
///
/// Returns an error if the configured workspace cannot be entered.
pub fn execute(workspace: &str, provider: Option<&str>, command: &[String]) -> Result<()> {
    workspace::enter(&Store::discover()?, workspace, provider, Some(command))
}

/// Run the attach hook and open a shell.
///
/// # Errors
/// Returns an error if setup or the shell fails.
pub fn shell(workspace: &str, provider: Option<&str>) -> Result<()> {
    workspace::enter(&Store::discover()?, workspace, provider, None)
}

use std::{collections::BTreeMap, env, fmt, fs::File, io::Read, path::PathBuf};

use anyhow::{Context, ensure};
use clap::ArgMatches;

const ENV_FILE_LIMIT: u64 = 64 * 1024;

/// Client-side environment options for one process invocation.
#[derive(Default, Eq, PartialEq)]
pub struct Environment {
    assignments: Vec<String>,
    files: Vec<PathBuf>,
}

impl fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Environment")
            .field("assignments", &self.assignments.len())
            .field("files", &self.files.len())
            .finish()
    }
}

impl Environment {
    pub(crate) fn from_matches(args: &ArgMatches) -> Self {
        Self {
            assignments: args
                .get_many::<String>("env")
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
            files: args
                .get_many::<PathBuf>("env-file")
                .into_iter()
                .flatten()
                .cloned()
                .collect(),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, Option<String>>> {
        let mut values = BTreeMap::new();
        for path in &self.files {
            ensure!(
                std::fs::metadata(path)?.is_file(),
                "environment file must be a regular file"
            );
            let file = File::open(path)
                .with_context(|| format!("cannot open environment file {}", path.display()))?;
            ensure!(
                file.metadata()?.is_file(),
                "environment file must be a regular file"
            );
            let mut text = String::new();
            let bytes = file
                .take(ENV_FILE_LIMIT + 1)
                .read_to_string(&mut text)
                .with_context(|| format!("cannot read environment file {}", path.display()))?;
            ensure!(
                u64::try_from(bytes)? <= ENV_FILE_LIMIT,
                "environment file exceeds 64 KiB"
            );
            for (index, line) in text.lines().enumerate() {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                let result = line
                    .split_once('=')
                    .context("expected NAME=VALUE")
                    .and_then(|(name, value)| insert(&mut values, name, value.to_owned()));
                result.with_context(|| {
                    format!(
                        "invalid environment file {} at line {}",
                        path.display(),
                        index + 1
                    )
                })?;
            }
        }
        for assignment in &self.assignments {
            if let Some((name, value)) = assignment.split_once('=') {
                insert(&mut values, name, value.to_owned())?;
            } else {
                validate_env_name(assignment)?;
                let value = env::var(assignment).with_context(|| {
                    format!("client environment variable {assignment} is not available")
                })?;
                insert(&mut values, assignment, value)?;
            }
        }
        Ok(values)
    }
}

fn validate_env_name(name: &str) -> Result<()> {
    let mut bytes = name.bytes();
    ensure!(
        bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
        "invalid session environment variable name"
    );
    Ok(())
}

fn insert(values: &mut BTreeMap<String, Option<String>>, name: &str, value: String) -> Result<()> {
    validate_env_name(name)?;
    ensure!(
        !value.contains('\0'),
        "invalid session environment variable value"
    );
    values.insert(name.to_owned(), Some(value));
    Ok(())
}

/// Enter a workspace with client-side environment overrides for this session.
/// # Errors
///
/// Returns an error if an environment override cannot be read or the workspace
/// session cannot start.
pub fn execute_with_environment(
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    environment: &Environment,
) -> Result<()> {
    workspace::enter_with_environment(
        &Store::discover()?,
        workspace,
        provider,
        command,
        environment.read()?,
    )
}

/// Open an interactive shell, optionally starting its already configured target first.
///
/// # Errors
///
/// Returns an error if the target cannot finish setup or the shell cannot start.
pub fn open_shell(
    name: &str,
    provider: Option<&str>,
    environment: &Environment,
    start: bool,
) -> Result<()> {
    let store = Store::discover()?;
    let overrides = environment.read()?;
    let selected = if start {
        let (selected, result) = workspace::resume_for_attach(&store, name, provider)?;
        if let Some(result) = result.as_ref() {
            super::up::emit_diagnostics(result);
        }
        Some(selected)
    } else {
        None
    };
    workspace::enter_with_environment(
        &store,
        name,
        selected.as_deref().or(provider),
        None,
        overrides,
    )
}
