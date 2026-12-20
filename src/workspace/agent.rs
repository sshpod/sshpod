//! Operator policy for forwarding into workspace processes.

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::{
    config::{AgentGeneration, Config, RestartPolicy},
    podman::{self, ManagedContainer},
    progress::{self, Level},
    provider::{
        Executor,
        agent::{Generation, GenerationStorage},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Policy {
    #[default]
    Off,
    Provider,
    Explicit,
}

impl Policy {
    pub(super) fn resolve(config: &Config, provider: &str, flag: Option<bool>) -> Self {
        match flag {
            Some(true) => Self::Explicit,
            None if config
                .providers
                .get(provider)
                .is_some_and(|p| p.forward_agent) =>
            {
                Self::Provider
            }
            Some(false) | None => Self::Off,
        }
    }

    pub(super) fn unavailable(self, reason: &str) -> Result<()> {
        match self {
            Self::Explicit => bail!("agent forwarding {reason}"),
            Self::Provider => progress::emit(
                Level::Warn,
                format_args!("Agent forwarding {reason}; continuing without forwarding."),
            ),
            Self::Off => (),
        }
        Ok(())
    }

    pub(super) fn compose(self) -> Result<()> {
        self.unavailable("is not supported for Compose workspaces yet")
    }

    pub(super) fn check_env(self, explicit: bool) -> Result<()> {
        ensure!(
            self == Self::Off || !explicit,
            "explicit SSH_AUTH_SOCK conflicts with agent forwarding; use --no-forward-agent to supply your own socket"
        );
        Ok(())
    }

    pub(super) fn hook_generation(
        self,
        executor: &Executor,
        container: &ManagedContainer,
        existing: bool,
    ) -> Result<Option<Generation>> {
        match self {
            Self::Explicit => self.generation(executor, container),
            Self::Provider if existing => self.generation(executor, container).map(|_| None),
            Self::Provider | Self::Off => Ok(None),
        }
    }

    pub(super) fn generation(
        self,
        executor: &Executor,
        container: &ManagedContainer,
    ) -> Result<Option<Generation>> {
        if self == Self::Off {
            return Ok(None);
        }
        let Some(name) = &container.agent_generation else {
            self.unavailable("requires an agent mount; run sshpod rebuild --forward-agent")?;
            return Ok(None);
        };
        let observation = podman::runtime_observation(executor, &container.id)?;
        if let Some(source) = observation.agent_source {
            return Generation::observed(executor, name, &source).map(Some);
        }
        self.unavailable(if observation.agent_mount == Some(false) {
            "requires an agent mount; run sshpod rebuild --forward-agent"
        } else {
            "mount inspection failed; verify the provider runtime and retry"
        })?;
        Ok(None)
    }
}

/// A change to a target's generation records, which the caller commits.
pub(super) enum Inventory<'a> {
    Record(&'a Generation),
    Forget(&'a str),
}

impl Inventory<'_> {
    pub(super) fn apply(&self, records: &mut Vec<AgentGeneration>) {
        match self {
            Self::Record(generation) => records.push(AgentGeneration {
                name: generation.name().to_owned(),
                directory: generation.directory().to_owned(),
            }),
            Self::Forget(name) => records.retain(|record| record.name != *name),
        }
    }
}

pub(super) type Recorder<'a> = dyn FnMut(Inventory<'_>) -> Result<()> + 'a;

/// Create the agent directory a new container mounts, once no repository
/// mount can shadow its target. The record is saved before the directory
/// exists, so `delete` finds whatever an interrupted creation leaves.
pub(super) fn create(
    executor: &Executor,
    restart: RestartPolicy,
    inventory: &mut Recorder<'_>,
) -> Result<Generation> {
    let storage = match restart {
        RestartPolicy::No => GenerationStorage::Runtime,
        RestartPolicy::UnlessStopped => GenerationStorage::Persistent,
    };
    let mut generation = Generation::new(executor, storage)?;
    inventory(Inventory::Record(&generation))?;
    match generation.create(executor) {
        Ok(()) => Ok(generation),
        Err(error) => Err(discard(executor, &generation, inventory, error)),
    }
}

/// Remove the directory of a container that was never created. Only a
/// completed removal drops the record, and a failed cleanup never replaces
/// the original error.
pub(super) fn discard(
    executor: &Executor,
    generation: &Generation,
    inventory: &mut Recorder<'_>,
    error: anyhow::Error,
) -> anyhow::Error {
    match remove_generation(executor, generation, inventory) {
        Ok(()) => error,
        Err(cleanup) => error.context(format!("agent generation cleanup also failed: {cleanup:#}")),
    }
}

pub(super) fn remove_generation(
    executor: &Executor,
    generation: &Generation,
    inventory: &mut Recorder<'_>,
) -> Result<()> {
    generation.remove(executor)?;
    inventory(Inventory::Forget(generation.name()))
}

/// The record of the generation a container's label names. Creation always
/// sets the label, so an image cannot supply a recorded name.
fn recorded<'a>(
    container: &ManagedContainer,
    records: &'a [AgentGeneration],
) -> Option<&'a AgentGeneration> {
    let name = container.agent_generation.as_ref()?;
    records.iter().find(|record| record.name == *name)
}

fn moved(source: &str, record: &AgentGeneration) -> String {
    format!(
        "the container mounts agent directory {source:?}, but sshpod recorded {:?} for it",
        record.directory
    )
}

/// Whether the container mounts the directory recorded for its generation.
pub(super) fn trusted_mount(
    container: &ManagedContainer,
    records: &[AgentGeneration],
    source: Option<&str>,
) -> bool {
    recorded(container, records).is_some_and(|record| source == Some(record.directory.as_str()))
}

/// Recreate the bind source of a stopped container before it starts again:
/// a reboot or logout empties the runtime directory that holds it. Only a
/// recorded generation is restored, at the directory it was created in.
pub(super) fn ensure_mount_source(
    executor: &Executor,
    container: &ManagedContainer,
    records: &[AgentGeneration],
) -> Result<()> {
    let Some(record) = recorded(container, records) else {
        return Ok(());
    };
    let remedy = "restore the runtime directory it was created in, or run sshpod rebuild --forward-agent (or --no-forward-agent) to replace the container";
    let observed = podman::runtime_observation(executor, &container.id)?.agent_source;
    if let Some(source) = observed.filter(|source| *source != record.directory) {
        bail!("{}; {remedy}", moved(&source, record));
    }
    Generation::recorded(&record.name, &record.directory)?
        .ensure(executor)
        .with_context(|| format!("cannot restore the container's agent directory; {remedy}"))
}

/// Remove the directory first, so a failed cleanup retains the container's
/// generation and the saved binding for a retry.
pub(super) fn remove_container(
    executor: &Executor,
    container: &ManagedContainer,
    records: &[AgentGeneration],
) -> Result<()> {
    if let Some(generation) = owned_generation(executor, container, records)? {
        if !container.is_stopped() {
            podman::stop(executor, &container.id)?;
        }
        generation.remove(executor)?;
    }
    podman::remove(executor, &container.id)
}

/// The generation directory a removal may delete: the recorded one, unless
/// the container mounts another directory, or else one the container
/// observably mounts from its own name. sshpod creates the label and the
/// bind together, so a label without any agent bind is not sshpod's.
fn owned_generation(
    executor: &Executor,
    container: &ManagedContainer,
    records: &[AgentGeneration],
) -> Result<Option<Generation>> {
    let Some(name) = &container.agent_generation else {
        return Ok(None);
    };
    let remedy = "cannot verify agent generation for cleanup; preserving workspace binding. Retry when the provider is reachable. For manual cleanup, verify the container and its 16-hex generation under the provider user's runtime directory, remove that container and its sshpod-agent/<generation> directory, then retry delete";
    let observation = podman::runtime_observation(executor, &container.id).context(remedy)?;
    if let Some(record) = recorded(container, records) {
        if let Some(source) = observation
            .agent_source
            .filter(|source| *source != record.directory)
        {
            bail!("{}; {remedy}", moved(&source, record));
        }
        return Generation::recorded(&record.name, &record.directory)
            .context(remedy)
            .map(Some);
    }
    match observation.agent_source {
        Some(source) => Generation::observed(executor, name, &source)
            .context(remedy)
            .map(Some),
        None if observation.agent_mount == Some(false) => Ok(None),
        None => Err(anyhow!(remedy)),
    }
}

pub(super) fn validate_mounts(
    mounts: &[String],
    mapped_secrets: bool,
) -> Result<Vec<std::path::PathBuf>> {
    use std::path::{Component, Path};
    // Images commonly make /var/run a symlink to /run, so its forms reach
    // the agent directory too.
    let reserved = [
        Path::new(crate::provider::agent::TARGET),
        Path::new("/var/run/sshpod-agent"),
    ];
    let mut destinations = Vec::with_capacity(mounts.len());
    for mount in mounts {
        // Fail closed on ambiguous CSV rather than interpreting a different
        // destination from the runtime.
        ensure!(
            !mount.contains('"'),
            "cannot verify the reserved agent directory with quoted mount fields"
        );
        let mut found = false;
        for (key, value) in mount.split(',').filter_map(|field| field.split_once('=')) {
            if super::account_mounts::is_target_key(key) {
                let path = Path::new(value.trim());
                ensure!(
                    !found
                        && path.is_absolute()
                        && !path.components().any(|p| p == Component::ParentDir),
                    "ambiguous agent mount destination"
                );
                let clean: std::path::PathBuf = path.components().collect();
                if mapped_secrets {
                    super::secrets::check_path(&clean)?;
                }
                ensure!(
                    reserved
                        .iter()
                        .all(|path| !path.starts_with(&clean) && !clean.starts_with(path)),
                    "repository mount overlaps reserved agent directory /run/sshpod-agent (or /var/run/sshpod-agent)"
                );
                destinations.push(clean);
                found = true;
            }
        }
        ensure!(
            found,
            "missing mount target while checking the reserved agent directory"
        );
    }
    Ok(destinations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_default_cannot_grant_startup_hooks() -> Result<()> {
        for (setting, flag, expected) in [
            (false, None, Policy::Off),
            (true, None, Policy::Provider),
            (true, Some(false), Policy::Off),
            (false, Some(true), Policy::Explicit),
        ] {
            let config = serde_saphyr::from_str(&format!(
                "providers:\n  box: {{type: local, forwardAgent: {setting}}}"
            ))?;
            let policy = Policy::resolve(&config, "box", flag);
            assert_eq!(policy, expected);
            assert_eq!(policy.compose().is_err(), expected == Policy::Explicit);
            assert_eq!(policy.check_env(true).is_err(), expected != Policy::Off);
        }
        Ok(())
    }
}
