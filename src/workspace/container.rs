//! Resolve the provider container name of one workspace target.
//!
//! The client-side binding is the only authority for a name. Container labels
//! are an ownership check: a repository's `initializeCommand` can run Podman
//! on the provider, so remote metadata never selects a name. Raw `runArgs`
//! passthrough always rejects `--name` and `sshpod.*` labels (#35 rule 6), so
//! the name and ownership labels inspected here stay under sshpod's control.

use anyhow::{Result, bail};

use crate::{
    config::WorkspaceTarget,
    naming,
    podman::{self, ContainerLookup, ManagedContainer},
    provider::Executor,
};

#[derive(Clone, Copy)]
pub(super) struct NameRecord<'a> {
    pub(super) recorded: Option<&'a str>,
    pub(super) compose: bool,
}

impl<'a> From<&'a WorkspaceTarget> for NameRecord<'a> {
    fn from(binding: &'a WorkspaceTarget) -> Self {
        Self {
            recorded: binding.container_name.as_deref(),
            compose: binding.compose.is_some(),
        }
    }
}

pub(super) struct TargetContainer {
    pub(super) name: String,
    pub(super) current: Option<ManagedContainer>,
    recorded: bool,
}

impl TargetContainer {
    /// Store a newly resolved name in the binding; true when it changed.
    pub(super) fn record(&self, binding: &mut WorkspaceTarget) -> bool {
        if self.recorded || binding.container_name.is_some() {
            return false;
        }
        binding.container_name = Some(self.name.clone());
        true
    }
}

/// Bindings created before unambiguous naming keep a legacy container they
/// own. Otherwise they move to the hashed name, which no other pair derives.
pub(super) fn resolve(
    executor: &Executor,
    workspace: &str,
    binding: NameRecord<'_>,
) -> Result<TargetContainer> {
    if let Some(name) = binding.recorded {
        return Ok(TargetContainer {
            name: name.to_owned(),
            current: podman::managed_container(executor, name, workspace)?,
            recorded: true,
        });
    }
    let provider = executor.provider_name();
    let legacy = naming::legacy_container_name(workspace, provider);
    let unrecorded = |name, current| TargetContainer {
        name,
        current,
        recorded: false,
    };
    match podman::lookup_container(executor, &legacy, workspace)? {
        ContainerLookup::Owned(container) => return Ok(unrecorded(legacy, Some(*container))),
        // A Compose fingerprint covers the service's container name, so a
        // legacy Compose binding keeps it to avoid configuration drift.
        ContainerLookup::Absent if binding.compose => return Ok(unrecorded(legacy, None)),
        ContainerLookup::Foreign if binding.compose => bail!(
            "container name {legacy} is held by a container that does not belong to workspace {workspace:?} on provider {provider:?}, and this Compose workspace was created with that name; remove or rename the other container, then retry. The other container has been left in place"
        ),
        ContainerLookup::Absent | ContainerLookup::Foreign => {}
    }
    let hashed = naming::hashed_container_name(workspace, provider)?;
    // A foreign occupant of the hashed name is an error, never a fallback.
    let current = podman::managed_container(executor, &hashed, workspace)?;
    Ok(unrecorded(hashed, current))
}

/// Whether another binding owns a container at a name it may use. Unlike
/// [`resolve`], an occupant that is not this binding's is only "not owned":
/// the caller operates on a different target and must not fail on this one's
/// conflicts, which its own commands report.
pub(super) fn owns_container(
    executor: &Executor,
    workspace: &str,
    binding: NameRecord<'_>,
) -> Result<bool> {
    let owned = |name: &str| -> Result<bool> {
        Ok(matches!(
            podman::lookup_container(executor, name, workspace)?,
            ContainerLookup::Owned(_)
        ))
    };
    if let Some(name) = binding.recorded {
        return owned(name);
    }
    let provider = executor.provider_name();
    if owned(&naming::legacy_container_name(workspace, provider))? {
        return Ok(true);
    }
    // A legacy Compose binding never moves to the hashed name.
    if binding.compose {
        return Ok(false);
    }
    owned(&naming::hashed_container_name(workspace, provider)?)
}
