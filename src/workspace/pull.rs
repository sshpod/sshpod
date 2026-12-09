//! Fast-forward the provider-managed checkout in its running container.

use anyhow::{Context, Result, ensure};

use super::{container_name, project::load_session_project, resolve_configured_target};
use crate::{
    config::Store,
    podman,
    provider::{Executor, Provider, validate_name, validate_network_git_source},
};

pub(crate) fn pull(store: &Store, workspace: &str, provider: Option<&str>) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let settings = store.load()?;
    let target = resolve_configured_target(&settings, workspace, provider)?;
    ensure!(
        matches!(target.provider, Provider::Ssh { .. }),
        "sshpod pull requires an SSH workspace; run Git directly in a local checkout"
    );
    validate_network_git_source(&target.source)
        .context("sshpod pull requires a workspace cloned from a Git URL")?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let name = container_name(workspace, &target.provider_name);
    let container = podman::managed_container(&executor, &name, workspace)?
        .with_context(|| format!("workspace container {name} is missing; run sshpod up first"))?;
    ensure!(
        container.status == "running",
        "container {name} is {}; run sshpod up first",
        container.status
    );

    let project = load_session_project(&executor, &target, workspace)?;
    let source = project.root();
    let destination = podman::checkout_mount(&executor, &container.id, &source)?;
    let config = project.config();
    let user = config.environment.remote_user.as_deref();
    let folder = match container.folder {
        Some(folder) => folder,
        None => super::substituted_workspace_folder(&executor, config, &source, workspace)?,
    };
    let environment = super::resolved_remote_environment(
        &executor,
        &container.id,
        &config.environment.remote,
        &source,
        &folder,
        workspace,
    )?;
    podman::exec(
        &executor,
        &container.id,
        &destination,
        user,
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
