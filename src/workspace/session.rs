use std::collections::BTreeMap;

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

// This fixed script runs inside the container. User argv is never part of it.
const PREFERRED_SHELL: &str = r#"
if [ -n "${SHELL:-}" ] && [ -x "$SHELL" ]; then exec "$SHELL"; fi
if command -v bash >/dev/null 2>&1; then exec bash; fi
exec /bin/sh
"#;

pub(crate) fn enter(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
) -> Result<()> {
    enter_with_environment(store, workspace, provider, command, BTreeMap::new())
}

pub(crate) fn enter_with_environment(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
) -> Result<()> {
    open_session(store, workspace, provider, command, overrides, false)
}

pub(crate) fn enter_for_probe(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: &[String],
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        Some(command),
        BTreeMap::new(),
        true,
    )
}

fn open_session(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: Option<&[String]>,
    overrides: BTreeMap<String, Option<String>>,
    probe: bool,
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let settings = store.load()?;
    let target = resolve_configured_target(&settings, workspace, provider)?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let executor = if probe {
        executor.noninteractive()
    } else {
        executor
    };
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
    let project = load_project(
        &executor,
        &source,
        None,
        target.devcontainer.as_deref(),
        workspace,
    )?;
    let config = project.config();
    let folder = match container.folder {
        Some(folder) => folder,
        None => substituted_workspace_folder(&executor, config, &source, workspace)?,
    };
    let mut env = resolved_remote_environment(
        &executor,
        &container.id,
        &config.environment.remote,
        &source,
        &folder,
        workspace,
    )?;
    env.extend(overrides);
    let shell;
    let command = if let Some(argv) = command {
        argv
    } else {
        super::lifecycle::run_container(
            &executor,
            &container.id,
            &folder,
            config.environment.remote_user.as_deref(),
            &env,
            "postAttachCommand",
            config.lifecycle.post_attach.as_ref(),
        )?;
        shell = ["/bin/sh".into(), "-c".into(), PREFERRED_SHELL.into()];
        &shell
    };
    podman::session(
        &executor,
        &container.id,
        &folder,
        config.environment.remote_user.as_deref(),
        &env,
        command,
    )
}
