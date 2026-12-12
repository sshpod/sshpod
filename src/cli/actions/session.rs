//! Attach a shell or execute an argument vector inside a running workspace.

use crate::{config::Store, workspace};
use anyhow::Result;

/// Run an attached Podman or OpenSSH client with the caller's standard streams.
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
use rustix::fs::{Mode, OFlags, open};

const ENV_FILE_LIMIT: u64 = 64 * 1024;

/// Client-side environment options for one process invocation.
#[derive(Default, Eq, PartialEq)]
pub struct Environment {
    git_identity: bool,
    forward_agent: Option<bool>,
    assignments: Vec<String>,
    files: Vec<PathBuf>,
}

impl fmt::Debug for Environment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Environment")
            .field("git_identity", &self.git_identity)
            .field("forward_agent", &self.forward_agent)
            .field("assignments", &self.assignments.len())
            .field("files", &self.files.len())
            .finish()
    }
}

impl Environment {
    pub(crate) fn from_matches(args: &ArgMatches) -> Self {
        Self {
            git_identity: args.get_flag("git-identity"),
            forward_agent: crate::cli::dispatch::agent_override(args),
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
            // A replaced FIFO must not block before descriptor validation.
            let fd = open(
                path,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .with_context(|| format!("cannot open environment file {}", path.display()))?;
            let file = File::from(fd);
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
                let value = env::var(assignment).map_err(|error| {
                    let kind = match error {
                        env::VarError::NotPresent => "is not available",
                        env::VarError::NotUnicode(_) => "is not valid UTF-8",
                    };
                    anyhow::anyhow!("client environment variable {assignment} {kind}")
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
    enter(
        workspace,
        provider,
        command,
        environment,
        SessionEntry::Ordinary,
    )
}

/// How a session enters its workspace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionEntry {
    /// Enter the running container with its loaded configuration.
    Ordinary,
    /// Start or resume the configured target first (`ssh --start`).
    Start,
    /// Like `Ordinary`, except that a configuration that was read but does
    /// not parse or validate opens a recovery session (`--recover`): the
    /// container's recorded session user and workspace folder, the
    /// environment overrides, and nothing else from the configuration.
    Recover,
}

/// Enter a workspace as `entry` describes and run `command`, or without one
/// the attach hook (except in a recovery session) and the preferred shell.
///
/// # Errors
///
/// Returns an error if an environment override cannot be read, the target
/// cannot finish setup, the configuration fails to load (for `Recover`, in
/// any way other than an invalid document, or when the container has no
/// recorded session user or workspace folder), or the session cannot start.
pub fn enter(
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    environment: &Environment,
    entry: SessionEntry,
) -> Result<()> {
    // HOME and XDG also select sshpod's settings. Diagnose ambiguous Git paths
    // before looking up an implicit provider in a different settings file.
    let client_paths = environment
        .git_identity
        .then(workspace::ClientConfigPaths::from_environment)
        .transpose()
        .with_context(|| format!("Git identity configuration for workspace {workspace:?}"))?;
    let store = Store::discover()?;
    let overrides = environment.read()?;
    // Resolve an implicit target locally once, so errors name the same provider
    // the session will enter, including when --start precedes it.
    let selected = if environment.git_identity && provider.is_none() {
        Some(workspace::connection_provider(&store, workspace, None)?)
    } else {
        None
    };
    let provider = provider.or(selected.as_deref());
    let identity = if let (Some(paths), Some(name)) = (client_paths, provider) {
        paths.read_identity().with_context(|| {
            format!("Git identity client read for workspace {workspace:?} on provider {name:?}")
        })?
    } else {
        None
    };
    let explicit_agent_env = overrides.contains_key("SSH_AUTH_SOCK");
    let options = workspace::SessionOptions {
        overrides,
        forward_agent: environment.forward_agent,
        git_identity: identity.as_ref(),
    };
    match entry {
        SessionEntry::Ordinary => {
            workspace::enter_with_environment(&store, workspace, provider, command, options, None)
        }
        SessionEntry::Start => {
            let (selected, result, started) = workspace::resume_for_attach(
                &store,
                workspace,
                provider,
                environment.forward_agent,
                explicit_agent_env,
            )?;
            if let Some(result) = result.as_ref() {
                super::up::emit_diagnostics(result);
            }
            workspace::enter_with_environment(
                &store,
                workspace,
                Some(&selected),
                command,
                options,
                Some(started),
            )
        }
        SessionEntry::Recover => {
            workspace::enter_recoverable(&store, workspace, provider, command, options)
        }
    }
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
    let entry = if start {
        SessionEntry::Start
    } else {
        SessionEntry::Ordinary
    };
    enter(name, provider, None, environment, entry)
}

/// Run the internal socket relay until the session's lifetime pipe closes.
/// # Errors
/// Returns an error if the agent or listener is unavailable.
#[doc(hidden)]
pub fn relay(path: &std::path::Path, private: bool) -> Result<()> {
    crate::provider::agent::relay(path, private)
}

/// Wait for a foreground session to end.
#[doc(hidden)]
pub fn hold_session(parent: u32) {
    crate::provider::agent::hold_session(parent);
}
