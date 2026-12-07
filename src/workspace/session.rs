use super::{
    checkout_path, container_name, load_project, resolve_configured_target,
    resolved_remote_environment, substituted_workspace_folder,
};
use crate::{
    config::Store,
    podman,
    provider::{Executor, validate_name},
};
use anyhow::{Context, Result, ensure};

pub(crate) fn enter(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: &[String],
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let target = resolve_configured_target(&store.load()?, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let name = container_name(workspace, &target.provider_name);
    let container = podman::managed_container(&executor, &name, workspace)?.with_context(|| {
        format!(
            "container {name} is missing; run sshpod up {workspace} --provider {}",
            target.provider_name
        )
    })?;
    ensure!(
        container.status == "running",
        "container {name} is {}; run sshpod up {workspace} --provider {}",
        container.status,
        target.provider_name
    );
    let source = checkout_path(&executor, workspace, &target)?;
    let project = load_project(&executor, &source, None, target.devcontainer.as_deref())?;
    let config = project.config();
    let folder = match container.folder {
        Some(folder) => folder,
        None => substituted_workspace_folder(&executor, config, &source, workspace)?,
    };
    let env = resolved_remote_environment(
        &executor,
        &container.id,
        &config.environment.remote,
        &source,
        &folder,
        workspace,
    )?;
    podman::session(
        &executor,
        &container.id,
        &folder,
        config.environment.remote_user.as_deref(),
        &env,
        command,
    )
}
