//! Operations on a running target only. No lifecycle actions or record changes.
use std::{
    fmt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::{Project, ResolvedTarget, client_files, mapping, session};
use crate::{
    config::{Store, WorkspaceTarget},
    file_manifest,
    podman::{
        self,
        secrets::{Inventory, SecretRuntimeError, Session, Sweep},
    },
    provider::{Deadline, Executor, validate_name},
};
use anyhow::{Context, Result};

#[derive(Debug)]
enum SecretError {
    Target,
    Instance,
    Identity,
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Target => "invalid --to path; use a normalized absolute path with short ASCII components and no reserved names",
            Self::Instance => "cannot verify the running container's start time",
            Self::Identity => "load the original project and session user to access secrets",
        })
    }
}
impl std::error::Error for SecretError {}

fn reset_hint(workspace: &str, provider: &str) -> String {
    format!("to clear the entire tmpfs run sshpod down {workspace} --provider {provider}")
}

fn guidance(error: SecretRuntimeError, workspace: &str, provider: &str) -> anyhow::Error {
    use SecretRuntimeError as Runtime;
    match error {
        Runtime::Unknown
        | Runtime::RemovalUnconfirmed
        | Runtime::Cleanup
        | Runtime::CleanupAfter(_)
        | Runtime::PublishedCleanup => anyhow::Error::new(error).context(format!(
            "inspect the result with sshpod status {workspace} --secrets --provider {provider}"
        )),
        Runtime::Busy | Runtime::Inaccessible | Runtime::Unmanaged | Runtime::Transfer(_) => {
            anyhow::Error::new(error).context(reset_hint(workspace, provider))
        }
        _ => error.into(),
    }
}

pub(crate) fn change(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    destination: &str,
    paths: Option<&[PathBuf]>,
    cancelled: &AtomicBool,
    before_start: impl FnOnce() -> Result<()>,
) -> Result<Sweep> {
    validate_name(workspace, "workspace")?;
    if !file_manifest::target(destination) {
        return Err(SecretError::Target.into());
    }
    let (_guards, settings, target) = super::guard_configured_target(store, workspace, provider)?;
    super::rebuild::require_idle(&settings, workspace, &target.provider_name)?;
    // Reject invalid inputs before provider execution, but defer reading bytes.
    let inputs = paths
        .map(|paths| client_files::open(paths, destination))
        .transpose()?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container = session::running_container(&executor, workspace, &target)?;
    let sample = podman::Sample::observed(container.started_at.as_deref(), Instant::now())
        .ok_or(SecretError::Instance)?;
    let compose = super::compose_state(&settings, workspace, &target.provider_name);
    if let Some(state) = compose {
        super::compose::verify_project(Some(&container), state)?;
        if let Some(expected) = state.feature_image.as_deref() {
            super::compose::verify_image(&executor, &container, expected)?;
        }
    }
    let project = super::project::load_session_project(&executor, &target, workspace)
        .context(SecretError::Identity)
        .with_context(|| reset_hint(workspace, &target.provider_name))?;
    before_start()?;
    session::verify_feature_plan(&executor, compose, &target, workspace, &project)
        .with_context(|| reset_hint(workspace, &target.provider_name))?;
    let user = mapping::session_user(
        &project,
        &container,
        target.is_compose,
        workspace,
        &target.provider_name,
    )
    .context(SecretError::Identity)
    .with_context(|| reset_hint(workspace, &target.provider_name))?;
    let session = Session::new(&executor, &container.id, user.as_deref())
        .map_err(|error| guidance(error, workspace, &target.provider_name))?;
    podman::Liveness::new(&executor, &container.id, podman::Logs::Deferred).recheck(&sample)?;
    let token = super::new_token()?;
    let count = u64::try_from(paths.map_or(0, <[PathBuf]>::len))?;
    let deadline = Deadline {
        until: Instant::now() + podman::time_limit(Duration::from_secs(30 + count)),
        cancelled: Some(cancelled),
    };
    let context = || {
        format!(
            "manage session secrets for workspace {workspace:?} on provider {:?}",
            target.provider_name
        )
    };
    let mounts = session
        .inspect(deadline)
        .map_err(|error| guidance(error, workspace, &target.provider_name))
        .with_context(context)?;
    let files = inputs.map(client_files::ClientFiles::load).transpose()?;
    session
        .change(destination, &token, files.as_deref(), &mounts, deadline)
        .map_err(|error| match error {
            SecretRuntimeError::Transfer(_) if cancelled.load(Ordering::Relaxed) => {
                SecretRuntimeError::Interrupted
            }
            other => other,
        })
        .map_err(|error| guidance(error, workspace, &target.provider_name))
        .with_context(context)
}

pub(super) fn observe(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
    binding: &WorkspaceTarget,
    current: Option<&podman::ManagedContainer>,
    project: Option<&Project>,
    mounts: Option<&[String]>,
) -> Result<Option<Inventory>> {
    let Some(container) = current.filter(|c| c.status == "running") else {
        return Ok(None);
    };
    if let Some(state) = &binding.compose {
        super::compose::verify_project(Some(container), state)?;
    }
    let project = project
        .ok_or(SecretError::Identity)
        .with_context(|| reset_hint(workspace, &target.provider_name))?;
    session::verify_feature_plan(
        executor,
        binding.compose.as_ref(),
        target,
        workspace,
        project,
    )
    .with_context(|| reset_hint(workspace, &target.provider_name))?;
    let user = mapping::session_user(
        project,
        container,
        target.is_compose,
        workspace,
        &target.provider_name,
    )
    .context(SecretError::Identity)
    .with_context(|| reset_hint(workspace, &target.provider_name))?;
    let Some(mounts) = mounts else {
        return Ok(None);
    };
    Session::new(executor, &container.id, user.as_deref())
        .and_then(|session| session.observe(mounts))
        .map_err(|error| guidance(error, workspace, &target.provider_name))
}
