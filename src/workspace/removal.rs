use anyhow::{Context, Result, ensure};

use super::{TargetGuards, container};
use crate::{
    config::{ComposeRetention, Store},
    podman::{self, ContainerLookup},
    progress::{self, Level},
    provider::{Executor, validate_name},
};

pub(crate) fn delete(store: &Store, workspace: &str, provider: Option<&str>) -> Result<String> {
    validate_name(workspace, "workspace")?;
    let (_guards, config, target) = match provider {
        // An explicitly named target may already be absent after an
        // interrupted delete, so a retry succeeds without runtime commands.
        // Without a provider, an absent or ambiguous target stays an error.
        Some(provider) => {
            // Check first so a mistyped name leaves no lock file behind.
            ensure!(
                store.load()?.providers.contains_key(provider),
                "provider {provider:?} does not exist"
            );
            let guards = TargetGuards::acquire(store, workspace, provider)?;
            let config = store.load_locked()?;
            let configured = config
                .workspaces
                .get(workspace)
                .is_some_and(|binding| binding.targets.contains_key(provider));
            if !configured {
                return Ok(provider.to_owned());
            }
            let target = super::resolve_configured_target(&config, workspace, Some(provider))?;
            (guards, config, target)
        }
        None => super::guard_target(store, workspace, None)?,
    };
    let executor = Executor::new(&target.provider_name, &target.provider);
    super::rebuild::require_idle(&config, workspace, &target.provider_name)?;
    executor.progress(format_args!("Checking the workspace container"));
    let names = target.name_record();
    // Deletion is the remedy for two targets that record one container name
    // or checkout leaf. The occupant may then belong to the other target, or
    // to nobody, and must survive: no runtime resource is removed and only
    // this binding is forgotten. Deletion never removes a checkout, so a
    // shared one needs no special case.
    let sharer = config.recorded_name_sharer(workspace, &target.provider_name);
    let (current, kept) = match (sharer, names.recorded) {
        (Some(sharer), Some(name)) => match podman::lookup_container(&executor, name, workspace)? {
            ContainerLookup::Owned(container) => (Some(*container), false),
            ContainerLookup::Absent => (None, false),
            ContainerLookup::Foreign => {
                progress::emit(
                    Level::Notice,
                    format_args!(
                        "[{}] Container {name:?} belongs to workspace {:?} on provider {:?} and was kept",
                        target.provider_name, sharer.workspace, sharer.provider
                    ),
                );
                (None, true)
            }
        },
        _ => (
            container::resolve(&executor, workspace, names)?.current,
            false,
        ),
    };
    let mut retention = None;
    let generations = &config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(&target.provider_name))
        .context("missing workspace target")?
        .agent_generations;
    let mut removed = None;
    if let Some(state) = super::compose_state(&config, workspace, &target.provider_name) {
        if !kept {
            super::compose::delete(&executor, current.as_ref(), state)?;
        }
        retention = Some(ComposeRetention {
            key: super::compose::retention_key(workspace, &target, state)?,
            project: state.project.clone(),
        });
    } else if let Some(container) = current {
        executor.progress(format_args!("Removing the container"));
        super::agent::remove_container(&executor, &container, generations)?;
        removed = container.agent_generation;
    }
    // These cleanup records survive an interrupted create and external
    // removal of a container. They never authorize a session lease.
    for record in generations
        .iter()
        .filter(|record| removed.as_ref() != Some(&record.name))
    {
        crate::provider::agent::Generation::recorded(&record.name, &record.directory)?
            .remove(&executor)?;
    }
    executor.progress(format_args!("Removing the workspace binding"));
    // Removing the binding last lets a retry finish after a failed config save.
    store.commit_removal(workspace, &target.provider_name, retention)?;
    Ok(target.provider_name)
}
