use std::collections::BTreeMap;

use super::{
    container_name, resolve_configured_target, resolved_remote_environment,
    substituted_workspace_folder,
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
    open_session(
        store,
        workspace,
        provider,
        SessionRequest {
            command,
            overrides,
            ..SessionRequest::default()
        },
    )
}

pub(crate) fn open_relay(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    command: &[String],
    probe: bool,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionRequest {
            command: Some(command),
            binary: true,
            probe,
            ..SessionRequest::default()
        },
    )
}

pub(crate) fn open_shell(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    overrides: BTreeMap<String, Option<String>>,
    start: bool,
) -> Result<()> {
    open_session(
        store,
        workspace,
        provider,
        SessionRequest {
            overrides,
            start,
            ..SessionRequest::default()
        },
    )
}

#[derive(Default)]
struct SessionRequest<'a> {
    command: Option<&'a [String]>,
    overrides: BTreeMap<String, Option<String>>,
    probe: bool,
    start: bool,
    binary: bool,
}

fn open_session(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    request: SessionRequest<'_>,
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    let settings = store.load()?;
    let target = resolve_configured_target(&settings, workspace, provider)?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let executor = if request.probe {
        executor.noninteractive()
    } else {
        executor
    };
    let name = container_name(workspace, &target.provider_name);
    let pending = if request.start {
        let binding = settings
            .workspaces
            .get(workspace)
            .and_then(|entry| entry.targets.get(&target.provider_name))
            .context("workspace target disappeared")?;
        binding.require_completed_legacy_sync(workspace, &target.provider_name)?;
        binding.pending_hook.is_some()
    } else {
        false
    };
    let container = podman::managed_container(&executor, &name, workspace)?;
    if request.start && (pending || container.as_ref().is_none_or(|c| c.status != "running")) {
        if let Some(result) = super::resume_for_attach(store, workspace, &target.provider_name)? {
            result.emit_diagnostics();
        }
        return open_session(
            store,
            workspace,
            Some(&target.provider_name),
            SessionRequest {
                start: false,
                ..request
            },
        );
    }
    let container = container.with_context(|| {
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
    let project = super::project::load_session_project(&executor, &target, workspace)?;
    let source = project.root();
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
    env.extend(request.overrides);
    let shell;
    let command = if let Some(argv) = request.command {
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
        if request.binary {
            podman::SessionIo::Binary
        } else {
            podman::SessionIo::Terminal
        },
    )
}
