//! Inspect a local Dev Container without resolving a provider or running hooks.

mod features;

use std::path::Path;

use anyhow::{Context, Result};

use super::{
    project::load_local_project,
    runtime,
    runtime_policy::{RuntimeRequest, classify},
};
use crate::config::{AllowList, InvalidSubdir, WorkspaceSubdir};
use crate::devcontainer::{
    ContainerSource, Diagnostic, HostRequirements, RuntimeOptions, Variables, WaitFor,
};
pub(crate) use features::FeatureReport;

pub(crate) struct Compatibility {
    pub(crate) config_path: String,
    pub(crate) unsupported: Vec<String>,
    pub(crate) provider_checks: Vec<&'static str>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) needs_compose: bool,
    pub(crate) mapping_notice: Option<&'static str>,
    pub(crate) needs_features: bool,
    pub(crate) approval: AllowList,
    pub(crate) features: FeatureReport,
    pub(crate) raw_run_args: Vec<(usize, String)>,
    /// The explicit `waitFor`; sshpod always completes startup hooks first.
    pub(crate) wait_for: Option<WaitFor>,
    pub(crate) host_requirements: Option<HostRequirements>,
    /// Whether resolution reads `${localEnv:...}` or `${env:...}`.
    pub(crate) reads_provider_variables: bool,
    /// Reported only; `check` never runs the probe.
    pub(crate) user_env_probe: super::ProbeSetting,
    /// The checked directory below its Git checkout's top level, or why no
    /// `--subdir` can name it; `None` at the top level or outside Git.
    pub(crate) subdir: Option<Result<WorkspaceSubdir, InvalidSubdir>>,
    /// Canonical `appPort` mappings for the provider's loopback.
    pub(crate) published_ports: Vec<String>,
}

pub(crate) fn check_compatibility(root: &Path, selected: Option<&str>) -> Result<Compatibility> {
    let project = load_local_project(
        root.to_str().context("checkout path must be UTF-8")?,
        selected,
        None,
        super::selection::Prompt::Terminal,
    )?;
    let config = project.config();
    let mut provider_checks = match config.source {
        ContainerSource::Compose(_) => {
            vec!["Compose files, resolved services, and Podman Compose backend"]
        }
        ContainerSource::Build(_) => vec!["Dockerfile, build context, and resolved build options"],
        ContainerSource::Image(_) => vec!["image availability and metadata"],
        ContainerSource::Unspecified => Vec::new(),
    };
    if !config.features.declarations.is_empty() {
        provider_checks.push("Dev Container CLI, Feature metadata, and installation");
    }
    if matches!(
        config.source,
        ContainerSource::Image(_) | ContainerSource::Build(_)
    ) {
        provider_checks.push("image user mapping (resolved at creation)");
    }
    if matches!(project.runtime(), super::project::RuntimeState::Pending(_)) {
        provider_checks.push("runArgs variable resolution");
    }
    if config
        .host_requirements
        .is_some_and(|requirements| requirements.needs_facts())
    {
        provider_checks.push("hostRequirements CPU, memory, and storage capacity (advisory)");
    }
    let published_ports = super::status::requested_ports(project.runtime()).unwrap_or_default();
    if !published_ports.is_empty() {
        provider_checks.push("Podman engine local to the provider (appPort publishing)");
    }
    let mut unsupported = runtime::project_unsupported_settings(&project);
    if let Some(folder) = &config.workspace.folder {
        if folder.contains("${") {
            provider_checks.push("workspaceFolder variable resolution");
        } else if let Some(reason) = super::environment::workspace_folder_problem(
            folder,
            matches!(config.source, ContainerSource::Compose(_)),
        ) {
            unsupported.push(reason.to_owned());
        } else if !matches!(config.source, ContainerSource::Compose(_))
            && config.workspace.mount.is_none()
            && folder.contains('"')
        {
            unsupported.push("workspaceFolder must not contain double quotes".to_owned());
        }
    }
    let features = if matches!(
        config.source,
        ContainerSource::Image(_) | ContainerSource::Build(_)
    ) {
        features::inspect(&project, &mut unsupported)?
    } else {
        FeatureReport::default()
    };
    let approval = approval(&project, &features)?;
    Ok(Compatibility {
        config_path: project.config_path().to_owned(),
        unsupported,
        provider_checks,
        diagnostics: diagnostics(&project)?,
        needs_compose: matches!(config.source, ContainerSource::Compose(_)),
        mapping_notice: (matches!(config.source, ContainerSource::Compose(_))
            && config.environment.update_remote_user_uid != Some(false))
        .then_some(super::mapping::COMPOSE_NOTICE),
        needs_features: !config.features.declarations.is_empty(),
        wait_for: config
            .explicitly_set
            .contains("waitFor")
            .then_some(config.lifecycle.wait_for),
        host_requirements: config.host_requirements,
        user_env_probe: super::ProbeSetting::of(config),
        subdir: super::source::local_checkout_subdir(root),
        published_ports,
        reads_provider_variables: !super::substitution::provider_variables(
            config,
            project.runtime(),
        )
        .is_empty(),
        raw_run_args: raw_arguments(project.runtime()),
        approval,
        features,
    })
}

fn diagnostics(project: &super::Project) -> Result<Vec<Diagnostic>> {
    let config = project.config();
    let diagnostics = config
        .diagnostics
        .iter()
        .cloned()
        .chain(super::ssh_environment::multiline_diagnostics(
            &config.environment.remote,
            &Variables {
                source: project.root()?,
                folder: "/workspace",
                workspace: "check",
                provider: "local",
            },
            |key| Ok(std::env::var(key).ok()),
        ))
        .collect();
    Ok(diagnostics)
}

/// The project's requests and those its local Features declare.
fn approval(project: &super::Project, features: &FeatureReport) -> Result<AllowList> {
    let mut approval = match project.runtime() {
        super::project::RuntimeState::Resolved(options) => {
            classify(&RuntimeRequest::from(options))?
        }
        super::project::RuntimeState::Pending(template) => {
            classify(&RuntimeRequest::from(template))?
        }
        super::project::RuntimeState::Invalid(_) => AllowList::new(),
    };
    approval.extend(classify(&RuntimeRequest::from(
        &features.runtime.apply(&RuntimeOptions::default()),
    ))?);
    Ok(approval)
}

fn raw_arguments(runtime: &super::project::RuntimeState) -> Vec<(usize, String)> {
    match runtime {
        super::project::RuntimeState::Resolved(options) => options
            .raw_run_args()
            .iter()
            .map(|arg| (arg.index(), arg.to_string()))
            .collect(),
        super::project::RuntimeState::Pending(template) => template
            .raw_run_args()
            .iter()
            .map(crate::devcontainer::RawRunArgTemplate::report_entry)
            .collect(),
        super::project::RuntimeState::Invalid(_) => Vec::new(),
    }
}
