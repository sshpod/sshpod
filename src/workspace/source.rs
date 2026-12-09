//! Resolve workspace sources and prepare Git checkouts on SSH providers.
//! Reuse a checkout only when it is the expected repository and location.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::provider::{
    Executor, Provider, git_repository_path, is_git_source, validate_network_git_source,
};

use super::{ResolvedTarget, plan::hex_digest, sanitize};
use sha2::{Digest, Sha256};

/// Interpret the positional source without changing existing named targets.
pub(crate) fn source_input(
    positional: String,
    name: Option<&str>,
    repo: Option<String>,
) -> Result<(String, Option<String>)> {
    if !is_git_source(&positional) {
        ensure!(name.is_none(), "--name requires a positional Git URL");
        return Ok((positional, repo));
    }
    ensure!(repo.is_none(), "use either a positional Git URL or --repo");
    validate_network_git_source(&positional)?;
    let workspace = if let Some(name) = name {
        name.to_owned()
    } else {
        let path = git_repository_path(&positional).context("missing Git repository path")?;
        let leaf = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        sanitize(leaf.strip_suffix(".git").unwrap_or(leaf))
    };
    Ok((workspace, Some(positional)))
}

pub(super) fn validate_git_ref(reference: &str) -> Result<()> {
    ensure!(
        !reference.is_empty()
            && !reference.starts_with('-')
            && !reference.chars().any(char::is_control),
        "invalid Git ref; use a branch, tag, or full commit ID"
    );
    Ok(())
}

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

/// Resolve the checkout from the SSH session's physical starting directory.
/// The checkout itself is checked separately for symlinks before reuse.
pub(super) fn checkout_path(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<String> {
    let location = checkout_location(workspace, target);
    if matches!(target.provider, Provider::Ssh { .. }) && is_git_source(&target.source) {
        let home = executor.run("pwd", &["-P".into()])?;
        return Ok(super::join_path(&home, &location));
    }
    Ok(location)
}

/// Managed clones are anchored to the SSH login directory, just like the
/// provisioning path. A reader can resolve this relative path on the host.
pub(super) fn checkout_location(workspace: &str, target: &ResolvedTarget) -> String {
    if matches!(target.provider, Provider::Ssh { .. }) && is_git_source(&target.source) {
        return format!(
            ".local/share/sshpod/workspaces/{}-{}",
            sanitize(workspace),
            sanitize(&target.provider_name)
        );
    }
    target.source.clone()
}

pub(super) fn prepare_source(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<String> {
    match target.provider {
        Provider::Local { .. } => Ok(target.source.clone()),
        Provider::Ssh { .. } if is_git_source(&target.source) => {
            if let Some(reference) = &target.git_ref {
                validate_git_ref(reference)?;
            }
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
                    check_checkout_ref(executor, &destination, target.git_ref.as_deref())?;
                }
                Some(1) => {
                    executor.progress(format_args!("Cloning the Git repository"));
                    executor.run("mkdir", &["-p".into(), "--".into(), parent.to_owned()])?;
                    clone_checkout(
                        executor,
                        &target.source,
                        target.git_ref.as_deref(),
                        parent,
                        &destination,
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

fn check_checkout_ref(
    executor: &Executor,
    destination: &str,
    reference: Option<&str>,
) -> Result<()> {
    let configured = executor.run_status(
        "git",
        &[
            "-C".into(),
            destination.into(),
            "config".into(),
            "--local".into(),
            "--get".into(),
            "sshpod.ref".into(),
        ],
    )?;
    let recorded = match configured.status.code() {
        Some(0) => Some(configured.stdout.trim_end_matches('\n')),
        Some(1) => None,
        _ => bail!(
            "could not read existing checkout's Git ref on provider {:?}",
            executor.provider_name()
        ),
    };
    ensure!(
        recorded == reference,
        "existing checkout was prepared for a different Git ref; repeat the original --ref or use a new workspace name"
    );
    Ok(())
}

fn clone_checkout(
    executor: &Executor,
    source: &str,
    reference: Option<&str>,
    parent: &str,
    destination: &str,
) -> Result<()> {
    let key = hex_digest("", &Sha256::digest(destination))?;
    executor.run_logged(
        Some(parent),
        "/bin/sh",
        &[
            "-c".into(),
            include_str!("source_clone.sh").into(),
            "sshpod-clone".into(),
            key,
            source.into(),
            destination.into(),
            reference.unwrap_or_default().into(),
        ],
    )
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
