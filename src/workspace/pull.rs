//! Fast-forward the provider-managed checkout in its running container.

use anyhow::{Context, Result, ensure};

use super::{
    checkout_path, container, load_project,
    runtime_policy::{ApprovalCommand, RuntimeApproval},
    selection::Prompt,
};
use crate::{
    config::{AllowList, Store},
    podman,
    provider::{Executor, validate_name, validate_network_git_source},
};

pub(crate) fn pull(store: &Store, workspace: &str, provider: Option<&str>) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let (_guards, settings, target) = super::guard_configured_target(store, workspace, provider)?;
    ensure!(
        super::source::uses_checkout(&target.provider, &target.source),
        "sshpod pull requires a workspace cloned from a Git URL; run Git directly in the source checkout"
    );
    validate_network_git_source(&target.source)
        .context("sshpod pull requires a workspace cloned from a Git URL")?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container::TargetContainer { name, current, .. } =
        container::resolve(&executor, workspace, target.name_record())?;
    let container = current
        .with_context(|| format!("workspace container {name} is missing; run sshpod up first"))?;
    ensure!(
        container.status == "running",
        "container {name} is {}; run sshpod up first",
        container.status
    );

    let checkout = checkout_path(&executor, workspace, &target)?;
    let root = target.workspace_root(&executor, checkout.clone())?;
    let project = load_project(
        &executor,
        root,
        None,
        target.devcontainer.as_deref(),
        workspace,
        Prompt::Never,
    )?;
    let approval = RuntimeApproval::for_provider(
        &settings,
        store,
        &target.provider_name,
        &AllowList::new(),
        ApprovalCommand::Pull,
    )?;
    let options = super::runtime::authorize_runtime(&project, &approval, &target.provider_name)?;
    let options = if let Some(features) = &container.feature_runtime {
        super::runtime::authorize_features(&approval, &options, features, &target.provider_name)?
            .unwrap_or(options)
    } else {
        options
    };
    super::publish::check_running(&executor, &options, &container.id, workspace)?;
    let source = project.root()?;
    // Pull updates the whole Git checkout, even when configuration is selected
    // from a subdirectory. A subdirectory-only mount cannot expose its .git.
    let destination = podman::checkout_mount(&executor, &container.id, checkout.as_str())?;
    let config = project.config();
    let user = super::mapping::session_user(
        &project,
        &container,
        target.is_compose,
        workspace,
        &target.provider_name,
    )?;
    let defaults = podman::container_image_defaults(&executor, &container)?;
    let folder = match container.folder {
        Some(folder) => folder,
        None => super::substituted_workspace_folder(&executor, config, source, workspace)?,
    };
    let environment = super::resolved_remote_environment(
        &executor,
        &container.id,
        &config.environment.remote,
        &defaults.remote,
        source,
        &folder,
        workspace,
    )?;
    podman::exec(
        &executor,
        &container.id,
        &destination,
        user.as_deref(),
        &environment,
        "/bin/sh",
        &[
            "-c".into(),
            include_str!("pull.sh").into(),
            "sshpod-pull".into(),
            destination.clone(),
            target.source,
        ],
    )
    .with_context(|| {
        format!(
            "update workspace {workspace:?} on provider {:?}",
            target.provider_name
        )
    })
}
