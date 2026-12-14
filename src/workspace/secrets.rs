//! Operator-configured paths and verified session delivery.
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::{Project, ResolvedTarget, client_files, mapping, session};
use crate::{
    config::{ComposeSecretMount, ComposeState, SecretMapping, Store, WorkspaceTarget},
    file_manifest,
    podman::{
        self,
        secrets::{Destination, Inventory, SecretRuntimeError, Session, Sweep},
    },
    provider::{Deadline, Executor, validate_name},
};
use anyhow::{Context, Result};

#[derive(Debug)]
pub(super) enum SecretError {
    MissingMount,
    Compose,
    Reserved,
    Conflict,
    Target,
    Instance,
    Identity,
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingMount => "missing the dedicated secret tmpfs for this session user",
            Self::Compose => "Compose secret mappings require a dedicated, writable tmpfs at /run/sshpod-secrets on the selected service",
            Self::Reserved => "path overlaps the reserved secret directory /run/sshpod-secrets (or /var/run/sshpod-secrets)",
            Self::Conflict => "secret destination already mapped to a different file; unmap it first",
            Self::Target => "invalid --to path; use a normalized absolute path with short ASCII components and no reserved names",
            Self::Instance => "cannot verify the running container's start time",
            Self::Identity => "load the original project and session user to access secrets",
        })
    }
}
impl std::error::Error for SecretError {}

pub(super) fn check_path(path: &Path) -> Result<()> {
    if path
        .components()
        .any(|p| p == std::path::Component::ParentDir)
        || [file_manifest::MOUNT, "/var/run/sshpod-secrets"]
            .iter()
            .any(|root| path.starts_with(root) || Path::new(root).starts_with(path))
    {
        return Err(SecretError::Reserved.into());
    }
    Ok(())
}

/// Record the same session identity used by `mapping::session_user`, even
/// when it differs from the container process user.
pub(super) fn mount(
    project: &Project,
    plan: &super::plan::CreationPlan<'_>,
    image: &podman::PreparedImage,
) -> Result<String> {
    use crate::identity::{Mapping, Selector};
    check_path(Path::new(&plan.folder))?;
    if let Some(auto) = plan.mapping.as_ref().and_then(Mapping::automatic) {
        return Ok(auto.session.to_string());
    }
    let Some(user) = crate::devcontainer::image_metadata::effective_user(
        project.config().environment.remote_user.as_deref(),
        image.metadata.remote_user.as_deref(),
    )
    .0
    else {
        return Ok("@".into());
    };
    Selector::parse(user)?;
    Ok(user.into())
}

pub(crate) fn maps(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
) -> Result<Vec<SecretMapping>> {
    validate_name(workspace, "workspace")?;
    let mut config = store.load()?;
    let target = super::resolve_configured_target(&config, workspace, provider)?;
    Ok(std::mem::take(
        &mut super::binding_mut(&mut config, workspace, &target.provider_name)?.secret_mappings,
    ))
}

pub(crate) fn edit(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    to: &str,
    client: Option<&Path>,
) -> Result<()> {
    validate_name(workspace, "workspace")?;
    SecretMapping::name(to)?;
    let (_guards, mut config, target) = super::guard_configured_target(store, workspace, provider)?;
    let provider = &target.provider_name;
    let binding = super::binding_mut(&mut config, workspace, provider)?;
    if let Some(state) = &mut binding.compose
        && client.is_some()
    {
        state.secret_mount = Some(record_compose_mount(workspace, &target, state)?);
    }
    let mappings = &mut binding.secret_mappings;
    if let Some(client) = client {
        // Joining rather than canonicalizing preserves symlinks and traversal
        // for the descriptor-relative validator. No bytes are read here.
        let client = std::env::current_dir()?.join(client);
        if let Some(previous) = mappings.iter_mut().find(|entry| entry.to == to) {
            if previous.client != client {
                return Err(SecretError::Conflict.into());
            }
            // Path equality ignores trailing `/` and `/.`; validate the actual argument.
            previous.client = client;
            client_files::mapped(mappings)?;
        } else {
            mappings.push(SecretMapping {
                client,
                to: to.into(),
            });
            client_files::mapped(mappings)?;
        }
    } else {
        mappings.retain(|entry| entry.to != to);
    }
    store.commit(|fresh| {
        let updated = super::binding_mut(fresh, workspace, provider)?;
        updated.secret_mappings = std::mem::take(mappings);
        if let Some(state) = &mut updated.compose {
            state.secret_mount = binding
                .compose
                .as_ref()
                .and_then(|state| state.secret_mount.clone());
        }
        Ok(())
    })
}

pub(super) fn check_compose(binding: &WorkspaceTarget) -> Result<()> {
    if !binding.secret_mappings.is_empty()
        && binding
            .compose
            .as_ref()
            .and_then(|state| state.secret_mount.as_ref())
            .is_none()
    {
        return Err(SecretError::Compose.into());
    }
    Ok(())
}

fn record_compose_mount(
    workspace: &str,
    target: &ResolvedTarget,
    state: &ComposeState,
) -> Result<ComposeSecretMount> {
    let executor = Executor::new(&target.provider_name, &target.provider);
    let container = session::running_container(&executor, workspace, target)?;
    super::compose::verify_project(Some(&container), state)?;
    if let Some(expected) = &state.feature_image {
        super::compose::verify_image(&executor, &container, expected)?;
    }
    let project = super::project::load_session_project(&executor, target, workspace)
        .map_err(super::project::InvalidConfiguration::into_ordinary)?;
    verify_compose_plan(&executor, target, workspace, &project, state)?;
    let user = project.config().environment.remote_user.as_deref();
    if let Some(user) = user {
        crate::identity::Selector::parse(user)?;
    }
    let session = Session::new(&executor, &container.id, user)?;
    let deadline = podman::time_limit(Duration::from_secs(30)).into();
    let mounts = session.inspect(deadline).context(SecretError::Compose)?;
    if !mounts.iter().any(|root| root == file_manifest::MOUNT) {
        return Err(SecretError::Compose.into());
    }
    session
        .verify_mapped_mount(&mounts, deadline)
        .context(SecretError::Compose)?;
    Ok(ComposeSecretMount {
        container: container.id,
        user: user.unwrap_or("@").into(),
    })
}

fn verify_compose_plan(
    executor: &Executor,
    target: &ResolvedTarget,
    workspace: &str,
    project: &Project,
    state: &ComposeState,
) -> Result<()> {
    let name = target
        .container_name
        .clone()
        .unwrap_or_else(|| crate::naming::legacy_container_name(workspace, &target.provider_name));
    super::compose::verify_session_plan(executor, project, workspace, &name, state)
}

/// Reconcile under the target lock without running host initialization.
pub(super) fn provision_for_attach(
    store: &Store,
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
    binding: &WorkspaceTarget,
    container: &podman::ManagedContainer,
) -> Result<Option<Box<Project>>> {
    if binding.secret_mappings.is_empty()
        && container.secret_user.is_none()
        && binding
            .compose
            .as_ref()
            .and_then(|state| state.secret_mount.as_ref())
            .is_none()
    {
        return Ok(None);
    }
    // A standalone mount still needs reconciliation after the last unmap.
    let reject_compose = || {
        check_compose(binding)?;
        anyhow::bail!(
            "workspace already has a standalone container; delete it before switching to Compose"
        )
    };
    if let Some(state) = &binding.compose {
        super::compose::verify_project(Some(container), state)?;
        if let Some(expected) = &state.feature_image {
            super::compose::verify_image(executor, container, expected)?;
        }
        let project = super::project::load_session_project(executor, target, workspace)
            .map_err(super::project::InvalidConfiguration::into_ordinary)?;
        verify_compose_plan(executor, target, workspace, &project, state)?;
        provision_compose(
            executor,
            workspace,
            container,
            project.config().environment.remote_user.as_deref(),
            state.secret_mount.as_ref(),
            &binding.secret_mappings,
        )?;
        if let Some(registration) = state.secret_mount.as_ref()
            && binding.secret_mappings.is_empty()
        {
            store.commit(|fresh| {
                let target = super::binding_mut(fresh, workspace, &target.provider_name)?;
                if target.secret_mappings.is_empty()
                    && let Some(compose) = target.compose.as_mut()
                    && compose.secret_mount.as_ref() == Some(registration)
                {
                    compose.secret_mount = None;
                }
                Ok(())
            })?;
        }
        return Ok(Some(Box::new(project)));
    }
    if container.compose_project.is_some() {
        return reject_compose();
    }
    let project = super::project::load_session_project(executor, target, workspace)
        .map_err(super::project::InvalidConfiguration::into_ordinary)?;
    if matches!(
        project.config().source,
        crate::devcontainer::ContainerSource::Compose(_)
    ) {
        return reject_compose();
    }
    let user = mapping::session_user(&project, container, false, workspace, &target.provider_name)?;
    provision(
        executor,
        workspace,
        container,
        user.as_deref(),
        Inputs::Client(&binding.secret_mappings),
    )?;
    Ok(Some(Box::new(project)))
}

#[derive(Clone, Copy)]
pub(super) enum Inputs<'a> {
    Client(&'a [SecretMapping]),
    Loaded(&'a [file_manifest::Payload]),
}

fn rebuild_hint(workspace: &str, provider: &str) -> String {
    format!("rebuild once with sshpod rebuild {workspace} --provider {provider}")
}

pub(super) fn check_mount_label(
    container: &podman::ManagedContainer,
    user: Option<&str>,
    workspace: &str,
    provider: &str,
) -> Result<()> {
    if container.secret_user.as_deref() != Some(user.unwrap_or("@")) {
        return Err(anyhow::Error::new(SecretError::MissingMount)
            .context(rebuild_hint(workspace, provider)));
    }
    Ok(())
}

/// One link owns the entire configured set. The creation label survives
/// removal of the last mapping, so even an empty set can be reconciled.
pub(super) fn provision(
    executor: &Executor,
    workspace: &str,
    container: &podman::ManagedContainer,
    user: Option<&str>,
    inputs: Inputs<'_>,
) -> Result<()> {
    if matches!(inputs, Inputs::Client([]) | Inputs::Loaded([])) && container.secret_user.is_none()
    {
        return Ok(());
    }
    check_mount_label(container, user, workspace, executor.provider_name())?;
    deliver(
        executor,
        workspace,
        container,
        user,
        inputs,
        MountOwner::Align,
    )
}

#[derive(Clone, Copy)]
enum MountOwner {
    Align,
    Compose,
}

pub(super) fn provision_compose(
    executor: &Executor,
    workspace: &str,
    container: &podman::ManagedContainer,
    user: Option<&str>,
    record: Option<&ComposeSecretMount>,
    mappings: &[SecretMapping],
) -> Result<()> {
    match record {
        Some(record) if record.container == container.id && record.user == user.unwrap_or("@") => {}
        _ if mappings.is_empty() => return Ok(()),
        _ => {
            return Err(anyhow::Error::new(SecretError::Compose).context(
                "register the verified tmpfs and session user again with sshpod secret map",
            ));
        }
    }
    deliver(
        executor,
        workspace,
        container,
        user,
        Inputs::Client(mappings),
        MountOwner::Compose,
    )
}

fn deliver(
    executor: &Executor,
    workspace: &str,
    container: &podman::ManagedContainer,
    user: Option<&str>,
    inputs: Inputs<'_>,
    owner: MountOwner,
) -> Result<()> {
    let (count, mappings, snapshot) = match inputs {
        Inputs::Client(mappings) => (mappings.len(), Some(mappings), None),
        Inputs::Loaded(files) => (files.len(), None, Some(files)),
    };
    let provider = executor.provider_name();
    let opened = mappings
        .filter(|mappings| !mappings.is_empty())
        .map(client_files::mapped)
        .transpose()
        .context("validate mapped client secrets before workspace hooks")?;
    let session = Session::new(executor, &container.id, user)?;
    let liveness = podman::Liveness::new(executor, &container.id, podman::Logs::Deferred);
    let sample = liveness.confirm(None)?;
    let deadline = podman::time_limit(Duration::from_secs(30 + u64::try_from(count)?)).into();
    let mounts = session.inspect(deadline).map_err(|error| match error {
        SecretRuntimeError::Storage if matches!(owner, MountOwner::Compose) => {
            anyhow::Error::new(error).context(SecretError::Compose)
        }
        SecretRuntimeError::Storage => {
            anyhow::Error::new(error).context(rebuild_hint(workspace, provider))
        }
        other => guidance(other, workspace, provider),
    })?;
    if !mounts.iter().any(|root| root == file_manifest::MOUNT) {
        return Err(anyhow::Error::new(SecretError::MissingMount)
            .context(rebuild_hint(workspace, provider)));
    }
    if matches!(owner, MountOwner::Align) {
        session
            .prepare_owner(&mounts, deadline)
            .context("assign the verified secret tmpfs to the session user; check chown support")?;
    } else {
        session
            .verify_mapped_mount(&mounts, deadline)
            .context(SecretError::Compose)?;
    }
    let loaded = opened.map(client_files::ClientFiles::load).transpose()?;
    let files = snapshot
        .or(loaded.as_deref())
        .filter(|files| !files.is_empty());
    let sweep = session
        .change(
            Destination::Mapped,
            &super::new_token()?,
            files,
            &mounts,
            deadline,
        )
        .map_err(|error| guidance(error, workspace, provider))
        .context("provision mapped secrets before workspace hooks")?;
    if sweep == Sweep::Skipped {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!("Skipped incomplete or unrecognized secret generations"),
        );
    }
    liveness.recheck(&sample)?;
    Ok(())
}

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
    let compose = super::compose_state(&settings, workspace, &target.provider_name);
    if container.secret_user.is_some() || compose.is_some_and(|state| state.secret_mount.is_some())
    {
        check_path(Path::new(destination))?;
    }
    let sample = podman::Sample::observed(container.started_at.as_deref(), Instant::now())
        .ok_or(SecretError::Instance)?;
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
        .change(
            Destination::Manual(destination),
            &token,
            files.as_deref(),
            &mounts,
            deadline,
        )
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
