//! Attach a private generation only to the selected Compose workspace service.

use anyhow::{Context, Result, ensure};

use crate::{
    config::{AgentGeneration, ComposeAgent, ComposeState},
    podman::ManagedContainer,
    provider::{Executor, agent::Generation},
};

use super::{Checkpoint, ComposePlan};
use crate::workspace::agent::{self, Policy};

const NEED_MOUNT: &str = "requires a Compose service created with --forward-agent; preserve the writable layer before replacing the service";

pub(super) fn preflight(
    requested: Policy,
    saved: Option<&ComposeState>,
    existing: Option<&ManagedContainer>,
) -> Result<()> {
    if requested == Policy::Explicit
        && let Some(existing) = existing
    {
        let recorded = saved.and_then(|state| state.agent.as_ref());
        ensure!(recorded.is_some(), "agent forwarding {NEED_MOUNT}");
        ensure!(
            recorded.is_some_and(
                |agent| existing.agent_generation.as_deref() == Some(&agent.generation.name)
            ),
            "Compose container does not have its recorded agent generation"
        );
    }
    Ok(())
}

pub(in crate::workspace) fn policy(
    executor: &Executor,
    requested: Policy,
    saved: Option<&ComposeState>,
    container: &ManagedContainer,
) -> Result<Policy> {
    if requested == Policy::Off {
        return Ok(Policy::Off);
    }
    let Some(agent) = saved.and_then(|state| state.agent.as_ref()) else {
        requested.unavailable(NEED_MOUNT)?;
        return Ok(Policy::Off);
    };
    ensure!(
        container.agent_generation.as_deref() == Some(&agent.generation.name),
        "Compose container does not have its recorded agent generation"
    );
    let observed = crate::podman::runtime_observation(executor, &container.id)?;
    ensure!(
        agent::trusted_mount(
            container,
            std::slice::from_ref(&agent.generation),
            observed.agent_source.as_deref()
        ),
        "Compose container does not mount its recorded private agent directory"
    );
    Ok(requested)
}

pub(super) fn prepare(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    plan: &ComposePlan<'_>,
    state: &mut ComposeState,
    current: Option<&ManagedContainer>,
    requested: Policy,
) -> Result<()> {
    if current.is_none() && requested != Policy::Explicit {
        if let Some(generation) = take_unattached(checkpoint)? {
            agent::remove_generation(executor, &generation, &mut |change| {
                checkpoint.update_generations(&change)
            })?;
        }
        state.agent = None;
        return Ok(());
    }
    if let Some(agent) = &state.agent {
        ensure!(
            plan.agent_mount_available,
            "Compose mounts overlap sshpod's private agent mount"
        );
        let records = &checkpoint.target()?.agent_generations;
        ensure!(
            records.contains(&agent.generation),
            "missing recorded Compose agent directory"
        );
        if let Some(container) = current {
            ensure!(
                container.agent_generation.as_deref() == Some(&agent.generation.name),
                "Compose container does not have its recorded agent generation"
            );
            if container.is_stopped() {
                agent::ensure_mount_source(executor, container, records)?;
            }
        } else {
            Generation::recorded(&agent.generation.name, &agent.generation.directory)?
                .ensure(executor)?;
        }
        return Ok(());
    }
    if requested != Policy::Explicit || current.is_some() {
        return Ok(());
    }
    ensure!(
        plan.agent_mount_available,
        "Compose mounts overlap sshpod's private agent mount"
    );
    let generation = agent::create(executor, crate::config::RestartPolicy::No, &mut |change| {
        checkpoint.update_generations(&change)
    })?;
    let mount = ComposeAgent {
        generation: AgentGeneration {
            name: generation.name().into(),
            directory: generation.directory().into(),
        },
        relabel: generation.relabel(),
    };
    let binding = checkpoint.target()?;
    binding
        .compose
        .as_mut()
        .context("missing Compose binding")?
        .agent = Some(mount.clone());
    let next = binding.pending_hook;
    checkpoint.save(next)?;
    state.agent = Some(mount);
    Ok(())
}

pub(super) fn rollback_unattached(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    name: &str,
    original: anyhow::Error,
) -> anyhow::Error {
    // Compose can create the service and then fail. Only a confirmed
    // absence permits removing a bind source it may already be using.
    let unused = crate::podman::managed_container(executor, name, checkpoint.workspace).and_then(
        |container| {
            if container.is_some() {
                return Ok(None);
            }
            take_unattached(checkpoint)
        },
    );
    match unused {
        Ok(Some(generation)) => agent::discard(
            executor,
            &generation,
            &mut |change| checkpoint.update_generations(&change),
            original,
        ),
        Ok(None) => original,
        Err(cleanup) => original.context(format!(
            "could not roll back the unused Compose agent generation: {cleanup:#}"
        )),
    }
}

fn take_unattached(checkpoint: &mut Checkpoint<'_>) -> Result<Option<Generation>> {
    let binding = checkpoint.target()?;
    let state = binding
        .compose
        .as_mut()
        .context("missing Compose binding")?;
    let Some(agent) = &state.agent else {
        return Ok(None);
    };
    ensure!(
        binding.agent_generations.contains(&agent.generation),
        "missing recorded Compose agent directory"
    );
    let generation = Generation::recorded(&agent.generation.name, &agent.generation.directory)?;
    state.agent = None;
    let next = binding.pending_hook;
    checkpoint.save(next)?;
    Ok(Some(generation))
}
