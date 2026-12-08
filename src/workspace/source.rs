//! Resolve workspace sources and prepare Git checkouts on SSH providers.
//! Reuse a checkout only when it is the expected repository and location.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::provider::{Executor, Provider};

use super::{ResolvedTarget, sanitize};

pub(super) fn infer_source(provider: &Provider, current_directory: &Path) -> Result<String> {
    match provider {
        Provider::Local { .. } => Ok(current_directory
            .canonicalize()
            .with_context(|| {
                format!(
                    "failed to resolve current directory {}",
                    current_directory.display()
                )
            })?
            .display()
            .to_string()),
        Provider::Ssh { .. } => {
            let output = Command::new("git")
                .current_dir(current_directory)
                .args(["config", "--get", "remote.origin.url"])
                .stdin(Stdio::null())
                .output()
                .context("could not execute git to discover the workspace origin")?;
            ensure!(
                output.status.success(),
                "cannot infer an SSH workspace source: current directory has no Git origin; use --repo <URL> to clone a repository on the provider"
            );
            let source = String::from_utf8(output.stdout)
                .context("Git origin URL is not valid UTF-8")?
                .trim()
                .to_owned();
            validate_network_git_source(&source)?;
            Ok(source)
        }
    }
}

pub(super) fn validate_network_git_source(source: &str) -> Result<()> {
    let (scheme_or_host, path) = source.split_once(':').unwrap_or_default();
    ensure!(
        is_git_source(source)
            && !source.starts_with('-')
            && !scheme_or_host.eq_ignore_ascii_case("file")
            && (!path.starts_with("//")
                || matches!(scheme_or_host, "http" | "https" | "ssh" | "git"))
            && !source.chars().any(char::is_control),
        "SSH workspace bootstrap requires a network Git URL"
    );
    if let Some(authority) = source
        .strip_prefix("https://")
        .or_else(|| source.strip_prefix("http://"))
        .and_then(|rest| rest.split(['/', '?', '#']).next())
    {
        ensure!(
            !authority.contains('@'),
            "use a Git credential helper on the provider or an SSH repository URL; HTTP Git URLs must omit user information"
        );
    }
    Ok(())
}

/// Resolve the checkout from the SSH session's physical starting directory.
/// The checkout itself is checked separately for symlinks before reuse.
pub(super) fn checkout_path(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<String> {
    if matches!(target.provider, Provider::Ssh { .. }) && is_git_source(&target.source) {
        let home = executor.run("pwd", &["-P".into()])?;
        return Ok(format!(
            "{home}/.local/share/sshpod/workspaces/{}-{}",
            sanitize(workspace),
            sanitize(&target.provider_name)
        ));
    }
    Ok(target.source.clone())
}

pub(super) fn prepare_source(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<String> {
    match target.provider {
        Provider::Local { .. } => Ok(target.source.clone()),
        Provider::Ssh { .. } if is_git_source(&target.source) => {
            let destination = checkout_path(executor, workspace, target)?;
            let parent = Path::new(&destination)
                .parent()
                .and_then(Path::to_str)
                .context("invalid checkout path")?;
            let canonical =
                executor.run("realpath", &["-m".into(), "--".into(), destination.clone()])?;
            ensure!(
                canonical == destination,
                "remote checkout path traverses a symbolic link"
            );
            let probe = executor.run_status("test", &["-e".into(), destination.clone()])?;
            match probe.status.code() {
                Some(0) => {
                    executor.progress(format_args!("Checking the existing Git checkout"));
                    let root = executor.run(
                        "git",
                        &[
                            "-C".into(),
                            destination.clone(),
                            "rev-parse".into(),
                            "--show-toplevel".into(),
                        ],
                    )?;
                    ensure!(
                        root == destination,
                        "existing checkout is not the expected repository root"
                    );
                    let origin = executor.run(
                        "git",
                        &[
                            "-C".into(),
                            destination.clone(),
                            "config".into(),
                            "--get".into(),
                            "remote.origin.url".into(),
                        ],
                    )?;
                    ensure!(
                        origin == target.source,
                        "existing remote checkout has a different Git origin; use a different workspace name"
                    );
                }
                Some(1) => {
                    executor.progress(format_args!("Cloning the Git repository"));
                    executor.run("mkdir", &["-p".into(), "--".into(), parent.to_owned()])?;
                    executor.run_logged(
                        None,
                        "git",
                        &[
                            "clone".into(),
                            "--progress".into(),
                            "--".into(),
                            target.source.clone(),
                            destination.clone(),
                        ],
                    )?;
                }
                _ => bail!(
                    "could not inspect the remote checkout on provider {:?} ({})",
                    target.provider_name,
                    probe.status
                ),
            }
            Ok(destination)
        }
        Provider::Ssh { .. } => {
            ensure!(
                Path::new(&target.source).is_absolute(),
                "SSH workspace source must be a Git URL or an absolute remote path"
            );
            Ok(target.source.clone())
        }
    }
}

fn is_git_source(source: &str) -> bool {
    ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
        || source.split_once(':').is_some_and(|(host, path)| {
            !path.is_empty()
                && !path.starts_with(':')
                && !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
        })
}

#[cfg(test)]
mod tests {
    use super::is_git_source;

    #[test]
    fn recognizes_remote_git_sources() {
        assert!(is_git_source("git@github.com:owner/repository.git"));
        assert!(is_git_source("https://github.com/owner/repository"));
        assert!(!is_git_source(".local/share/project"));
    }
}
