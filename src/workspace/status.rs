use super::{checkout_path, container_name, resolve_configured_target};
use crate::{
    config::Store,
    podman,
    provider::{Executor, validate_name},
};
use anyhow::Result;

pub(crate) struct Status {
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) state: String,
    pub(crate) source: String,
    pub(crate) devcontainer: Option<String>,
    pub(crate) setup_pending: bool,
}

pub(crate) fn status(store: &Store, workspace: &str, provider: Option<&str>) -> Result<Status> {
    validate_name(workspace, "workspace")?;
    let config = store.load()?;
    let target = resolve_configured_target(&config, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container = container_name(workspace, &target.provider_name);
    let state = podman::managed_container(&executor, &container, workspace)?
        .map_or_else(|| "missing".to_owned(), |c| c.status);
    let source = checkout_path(&executor, workspace, &target)?;
    let setup_pending = config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(&target.provider_name))
        .is_some_and(|t| t.pending_hook.is_some() || t.rebuild.is_some());
    Ok(Status {
        provider: target.provider_name,
        container,
        state,
        source,
        devcontainer: target.devcontainer,
        setup_pending,
    })
}
