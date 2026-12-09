//! Discover and load the selected Dev Container configuration on the provider.
//! The Dev Container library validates the file before workspace policy
//! expands variables against the provider environment.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    devcontainer::{self, ConfigOrigin, DevContainerError, NormalizedDevContainer},
    provider::{Executor, Provider},
};

use super::{
    ResolvedTarget, checkout_path, join_path, logs, selection, source::checkout_location,
    substitution,
};

#[derive(Debug)]
pub(super) enum Project {
    Local {
        root: PathBuf,
        config_directory: PathBuf,
        config_path: String,
        config: NormalizedDevContainer,
    },
    Remote {
        root: String,
        config_directory: String,
        config_path: String,
        config: NormalizedDevContainer,
    },
}

impl Project {
    pub(super) fn root(&self) -> String {
        match self {
            Self::Local { root, .. } => root.display().to_string(),
            Self::Remote { root, .. } => root.clone(),
        }
    }

    pub(super) fn config_directory(&self) -> String {
        match self {
            Self::Local {
                config_directory, ..
            } => config_directory.display().to_string(),
            Self::Remote {
                config_directory, ..
            } => config_directory.clone(),
        }
    }

    pub(super) fn config_path(&self) -> &str {
        match self {
            Self::Local { config_path, .. } | Self::Remote { config_path, .. } => config_path,
        }
    }

    pub(super) const fn config(&self) -> &NormalizedDevContainer {
        match self {
            Self::Local { config, .. } | Self::Remote { config, .. } => config,
        }
    }
}

pub(super) fn load_project(
    executor: &Executor,
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
    workspace: &str,
) -> Result<Project> {
    let project = match executor.provider() {
        Provider::Local { .. } => load_local_project(source, requested, persisted),
        Provider::Ssh { .. } => load_remote_project(executor, source, requested, persisted),
    };
    resolve_project(executor, project, workspace, Some(source))
}

pub(super) fn load_session_project(
    executor: &Executor,
    target: &ResolvedTarget,
    workspace: &str,
) -> Result<Project> {
    if let (Provider::Ssh { .. }, Some(relative)) = (executor.provider(), &target.devcontainer) {
        let location = checkout_location(workspace, target);
        let project = read_remote_project(executor, &location, relative.clone());
        return resolve_project(executor, project, workspace, None);
    }
    let source = checkout_path(executor, workspace, target)?;
    load_project(
        executor,
        &source,
        None,
        target.devcontainer.as_deref(),
        workspace,
    )
}

fn resolve_project(
    executor: &Executor,
    project: Result<Project>,
    workspace: &str,
    original_source: Option<&str>,
) -> Result<Project> {
    let mut project = project.inspect_err(|error| {
        logs::record_failure(match error.downcast_ref::<DevContainerError>() {
            Some(DevContainerError::Parse { .. }) => {
                "Could not parse the Dev Container configuration"
            }
            Some(DevContainerError::Validation(_)) => {
                "The Dev Container configuration failed validation"
            }
            _ => "Could not locate or read the Dev Container configuration",
        });
    })?;
    let (source, config) = match &mut project {
        Project::Local { root, config, .. } => (root.to_string_lossy(), config),
        Project::Remote { root, config, .. } => (std::borrow::Cow::Borrowed(root.as_str()), config),
    };
    substitution::resolve_project_fields(
        config,
        executor,
        original_source.unwrap_or(&source),
        workspace,
    )
    .inspect_err(|_| {
        logs::record_failure("Could not resolve variables in the Dev Container configuration");
    })?;
    Ok(project)
}

pub(super) fn load_local_project(
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
) -> Result<Project> {
    let candidates = devcontainer::discover(Path::new(source))?;
    let paths = candidates
        .iter()
        .map(|candidate| candidate.relative_path.clone())
        .collect::<Vec<_>>();
    ensure_config_candidates(&paths, source)?;
    let choice = selection::choose_config(source, &paths, requested, persisted)?;
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.relative_path == choice.path)
        .context("selected Dev Container configuration disappeared")?;
    let parsed = devcontainer::load_candidate(candidate)?;
    let config_directory = parsed.origin.config_dir.clone();
    let root = candidate.workspace_root.clone();
    let config = parsed.validate()?;
    Ok(Project::Local {
        root,
        config_directory,
        config_path: choice.path,
        config,
    })
}

fn load_remote_project(
    executor: &Executor,
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
) -> Result<Project> {
    let relative = if let Some(path) = requested.or(persisted) {
        path.to_owned()
    } else {
        let candidates = remote_config_candidates(executor, source)?;
        ensure_config_candidates(&candidates, source)?;
        selection::choose_config(source, &candidates, None, None)?.path
    };
    read_remote_project(executor, source, relative)
}

fn read_remote_project(executor: &Executor, source: &str, relative: String) -> Result<Project> {
    ensure!(
        matches!(
            relative.as_str(),
            devcontainer::PRIMARY_CONFIG | devcontainer::ROOT_CONFIG
        ) || is_nested_config_path(&relative),
        "selected Dev Container configuration must be a workspace-relative discovery path"
    );
    // Resolve the login-relative checkout and read the saved config in one
    // SSH invocation. NUL separates the root from the JSONC document.
    let result = executor
        .run(
            "/bin/sh",
            &[
                "-c".into(),
                r#"case "$1" in
    /*) root=$1 ;;
    *) home=$(pwd -P) && root=${home%/}/$1 || exit 1 ;;
esac
file=${root%/}/$2
test -f "$file" && printf '%s\000' "$root" && exec cat -- "$file""#.into(),
                "sshpod-config".into(),
                source.into(),
                relative.clone(),
            ],
        )
        .with_context(|| format!(
            "cannot read selected Dev Container configuration {relative:?} on provider {:?}; use --config to select another",
            executor.provider_name(),
        ))?;
    let (source, contents) = result
        .split_once('\0')
        .context("missing checkout root in configuration response")?;
    let path = join_path(source, &relative);
    let origin = ConfigOrigin::from_path(PathBuf::from(&path), Some(PathBuf::from(source)));
    let config = devcontainer::parse_bytes(origin, contents.as_bytes())?.validate()?;
    let config_directory = Path::new(&path)
        .parent()
        .context("remote devcontainer path has no parent")?
        .display()
        .to_string();
    Ok(Project::Remote {
        root: source.to_owned(),
        config_directory,
        config_path: relative,
        config,
    })
}

fn ensure_config_candidates(candidates: &[String], source: &str) -> Result<()> {
    ensure!(
        !candidates.is_empty(),
        "no Dev Container configuration found in workspace source {source:?}; checked {}, {}, and {}",
        devcontainer::PRIMARY_CONFIG,
        devcontainer::ROOT_CONFIG,
        devcontainer::NESTED_CONFIG_PATTERN
    );
    Ok(())
}

fn remote_config_candidates(executor: &Executor, source: &str) -> Result<Vec<String>> {
    let mut candidates = Vec::new();
    for relative in devcontainer::config_relative_paths() {
        let probe = executor.run_status_in(
            Some(source),
            "test",
            &["-f".to_owned(), relative.to_owned()],
        )?;
        if probe.status.success() {
            candidates.push(relative.to_owned());
            continue;
        }
        if probe.status.code() != Some(1) {
            bail!(
                "failed to inspect devcontainer config on provider {:?} ({}): {}",
                executor.provider_name(),
                probe.status,
                probe.stderr.trim()
            );
        }
    }

    let directory_probe = executor.run_status_in(
        Some(source),
        "test",
        &["-d".to_owned(), ".devcontainer".to_owned()],
    )?;
    if directory_probe.status.success() {
        let output = executor.run_in(
            Some(source),
            "find",
            &[
                ".devcontainer".to_owned(),
                "-mindepth".to_owned(),
                "2".to_owned(),
                "-maxdepth".to_owned(),
                "2".to_owned(),
                "-type".to_owned(),
                "f".to_owned(),
                "-name".to_owned(),
                "devcontainer.json".to_owned(),
                "-print".to_owned(),
            ],
        )?;
        candidates.extend(parse_nested_candidates(&output)?);
    } else if directory_probe.status.code() != Some(1) {
        bail!(
            "failed to inspect devcontainer directory on provider {:?} ({}): {}",
            executor.provider_name(),
            directory_probe.status,
            directory_probe.stderr.trim()
        );
    }
    Ok(candidates)
}

fn parse_nested_candidates(output: &str) -> Result<Vec<String>> {
    let mut candidates = output
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            ensure!(
                is_nested_config_path(line),
                "remote Dev Container discovery returned unsupported path {line:?}"
            );
            Ok(line.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    candidates.sort();
    candidates.dedup();
    Ok(candidates)
}

fn is_nested_config_path(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(".devcontainer"), Some(folder), Some("devcontainer.json"), None)
            if !folder.is_empty() && !matches!(folder, "." | "..")
    )
}

#[cfg(test)]
mod tests {
    use super::parse_nested_candidates;

    #[test]
    fn parses_sorted_one_level_remote_config_candidates() -> anyhow::Result<()> {
        assert_eq!(
            parse_nested_candidates(
                ".devcontainer/rust/devcontainer.json\n.devcontainer/go/devcontainer.json"
            )?,
            [
                ".devcontainer/go/devcontainer.json",
                ".devcontainer/rust/devcontainer.json"
            ]
        );
        assert!(parse_nested_candidates(".devcontainer/rust/deeper/devcontainer.json").is_err());
        Ok(())
    }
}
