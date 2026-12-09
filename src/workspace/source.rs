//! Resolve workspace sources and prepare Git checkouts on SSH providers.
//! Reuse a checkout only when it is the expected repository and location.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::provider::{Executor, Provider};

use super::{ResolvedTarget, new_token, sanitize};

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
        let address = positional.split(['?', '#']).next().unwrap_or(&positional);
        let (_, path) = address
            .split_once(':')
            .context("missing Git repository path")?;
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
            && reference.len() <= 255
            && !reference.starts_with('-')
            && !reference.contains("..")
            && reference
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(&byte))
            && reference.split('/').all(|part| !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !Path::new(part)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))),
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
                    if let Some(reference) = &target.git_ref {
                        check_checkout_ref(executor, &destination, reference)?;
                    }
                }
                Some(1) => {
                    executor.progress(format_args!("Cloning the Git repository"));
                    executor.run("mkdir", &["-p".into(), "--".into(), parent.to_owned()])?;
                    if let Some(reference) = target.git_ref.as_deref() {
                        clone_at_ref(executor, &target.source, reference, parent, &destination)?;
                    } else {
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

fn check_checkout_ref(executor: &Executor, destination: &str, reference: &str) -> Result<()> {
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
    ensure!(
        configured.status.success() && configured.stdout.trim() == reference,
        "existing checkout was prepared for a different Git ref; use a new workspace name"
    );
    Ok(())
}

/// Check out an explicit ref before publishing the checkout at its final path.
/// Failed clones and ref selection leave no checkout to be mistaken for success.
fn clone_at_ref(
    executor: &Executor,
    source: &str,
    reference: &str,
    parent: &str,
    destination: &str,
) -> Result<()> {
    let staging = format!("{parent}/.sshpod-checkout-{}", new_token()?);
    executor.run(
        "mkdir",
        &["-m".into(), "700".into(), "--".into(), staging.clone()],
    )?;
    let result = (|| -> Result<()> {
        let commit = matches!(reference.len(), 40 | 64)
            && reference.bytes().all(|byte| byte.is_ascii_hexdigit());
        let mut args = vec!["clone".into(), "--progress".into()];
        if commit {
            args.push("--no-checkout".into());
        } else {
            args.push(format!("--branch={reference}"));
        }
        args.extend(["--".into(), source.into(), staging.clone()]);
        executor.run_logged(None, "git", &args)?;
        if commit {
            executor.run_logged(
                Some(&staging),
                "git",
                &["checkout".into(), "--detach".into(), reference.into()],
            )?;
        }
        executor.run_in(
            Some(&staging),
            "git",
            &[
                "config".into(),
                "--local".into(),
                "sshpod.ref".into(),
                reference.into(),
            ],
        )?;
        executor.run(
            "mv",
            &[
                "-T".into(),
                "--no-clobber".into(),
                "--".into(),
                staging.clone(),
                destination.into(),
            ],
        )?;
        let remains = executor.run_status("test", &["-e".into(), staging.clone()])?;
        ensure!(
            remains.status.code() == Some(1),
            "remote checkout destination became occupied; retry with a new workspace name"
        );
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = executor.run("rm", &["-r".into(), "--".into(), staging]) {
            return Err(error.context(format!("failed to remove temporary checkout: {cleanup:#}")));
        }
        return Err(error);
    }
    Ok(())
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
