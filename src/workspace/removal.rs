use anyhow::{Context, Result};

use super::{container_name, resolve_configured_target};
use crate::{
    config::Store,
    podman,
    provider::{Executor, validate_name},
};

pub(crate) fn delete(store: &Store, workspace: &str, provider: Option<&str>) -> Result<String> {
    validate_name(workspace, "workspace")?;
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let target = resolve_configured_target(&config, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    super::rebuild::require_idle(&config, workspace, &target.provider_name)?;
    let name = container_name(workspace, &target.provider_name);
    executor.progress(format_args!("Checking the workspace container"));
    if let Some(state) = super::compose_state(&config, workspace, &target.provider_name) {
        super::compose::delete(&executor, workspace, state)?;
        let key = super::compose::project_key(workspace, &target.provider_name, &target.source)?;
        config
            .retained_compose_projects
            .insert(key, state.project.clone());
    } else if let Some(container) = podman::managed_container(&executor, &name, workspace)? {
        executor.progress(format_args!("Removing the container"));
        podman::remove(&executor, &container.id)?;
    }
    executor.progress(format_args!("Removing the workspace binding"));
    // Removing the binding last lets a retry finish after a failed config save.
    let entry = config
        .workspaces
        .get_mut(workspace)
        .context("workspace disappeared")?;
    entry.targets.remove(&target.provider_name);
    if entry.targets.is_empty() {
        config.workspaces.remove(workspace);
    }
    store.save(&config)?;
    Ok(target.provider_name)
}
