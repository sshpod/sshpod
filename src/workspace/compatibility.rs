//! Inspect a local Dev Container without resolving a provider or running hooks.

use std::path::Path;

use anyhow::{Context, Result};

use super::{project::load_local_project, runtime};
use crate::devcontainer::{ContainerSource, Diagnostic};

pub(crate) struct Compatibility {
    pub(crate) config_path: String,
    pub(crate) unsupported: Vec<&'static str>,
    pub(crate) provider_checks: Vec<&'static str>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) needs_compose: bool,
    pub(crate) needs_features: bool,
}

pub(crate) fn check_compatibility(root: &Path, selected: Option<&str>) -> Result<Compatibility> {
    let project = load_local_project(
        root.to_str().context("checkout path must be UTF-8")?,
        selected,
        None,
    )?;
    let config = project.config();
    let mut provider_checks = match config.source {
        ContainerSource::Compose(_) => {
            vec!["Compose file, resolved services, and Podman Compose backend"]
        }
        ContainerSource::Build(_) => vec!["Dockerfile, build context, and resolved build options"],
        ContainerSource::Image(_) => vec!["image availability and metadata"],
        ContainerSource::Unspecified => Vec::new(),
    };
    if !config.features.declarations.is_empty() {
        provider_checks.push("Dev Container CLI, Feature metadata, and installation");
    }
    if runtime::run_args_need_provider(config) {
        provider_checks.push("runArgs variable resolution");
    }
    let mut unsupported = runtime::unsupported_settings(config, runtime::VariableState::Static);
    if let Some(folder) = &config.workspace.folder {
        if folder.contains("${") {
            provider_checks.push("workspaceFolder variable resolution");
        } else if let Some(reason) = super::environment::workspace_folder_problem(
            folder,
            matches!(config.source, ContainerSource::Compose(_)),
        ) {
            unsupported.push(reason);
        }
    }
    Ok(Compatibility {
        config_path: project.config_path().to_owned(),
        unsupported,
        provider_checks,
        diagnostics: config.diagnostics.clone(),
        needs_compose: matches!(config.source, ContainerSource::Compose(_)),
        needs_features: !config.features.declarations.is_empty(),
    })
}
