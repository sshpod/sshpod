//! Publish `appPort` mappings on the provider's IPv4 loopback. sshpod never
//! tunnels them to the client; `forwardPorts` stays the client-side path.

use anyhow::{Result, bail, ensure};

use crate::{
    devcontainer::RuntimeOptions,
    podman::{self, EngineLocation, StoppedRemoval},
    progress::{self, Level},
    provider::{Executor, ProviderUnavailable},
};

/// Refuse publishing before any side effect when the resolved options use
/// host networking or the engine is not confirmed local to the provider.
pub(super) fn preflight(executor: &Executor, options: RuntimeOptions) -> Result<RuntimeOptions> {
    if options.published_ports().is_empty() {
        return Ok(options);
    }
    require_own_network(&options)?;
    require_local_engine(executor)?;
    Ok(options)
}

/// Normalization rejects `appPort` with host networking statically; the
/// resolved options are checked again because resolution can add the mode.
fn require_own_network(options: &RuntimeOptions) -> Result<()> {
    ensure!(
        options.published_ports().is_empty() || options.network_mode().is_none(),
        "/appPort: sshpod cannot publish ports for host-network containers; services listen on the Podman host directly"
    );
    Ok(())
}

/// Confirm that the engine runs on the provider itself. Called before
/// `initializeCommand` and again immediately before `podman create`, because
/// the provider's engine can change while initialization and builds run.
pub(super) fn require_local_engine(executor: &Executor) -> Result<()> {
    let provider = executor.provider_name();
    match podman::engine_location(executor)? {
        EngineLocation::Local => Ok(()),
        EngineLocation::Remote => bail!(
            "appPort publishes on the provider's loopback, but the Podman engine of provider {provider:?} is a remote service, so ports would open on another host; use a provider whose Podman engine runs on it, or use sshpod forward with forwardPorts"
        ),
        EngineLocation::MachineGuest => bail!(
            "appPort publishes on the provider's loopback, but provider {provider:?} is a Podman machine guest, where Podman binds published ports on every guest interface rather than loopback; use sshpod forward with forwardPorts instead"
        ),
        EngineLocation::Unknown => bail!(
            "appPort publishes on the provider's loopback, but sshpod could not confirm that the Podman engine of provider {provider:?} runs on that provider; check `podman info` there and retry"
        ),
    }
}

/// For a configuration that requests ports, confirm the engine is still local
/// before a retained container is reused or started: the provider's Podman
/// connection can change between runs and during `initializeCommand`.
pub(super) fn check_engine(executor: &Executor, options: &RuntimeOptions) -> Result<()> {
    if options.published_ports().is_empty() {
        return Ok(());
    }
    require_local_engine(executor)
}

/// Before rollback restarts an original the rebuild stopped, confirm that any
/// ports it was created to publish still land on the provider's loopback:
/// the engine is local and its network, by verified ID, publishes. An error
/// other than [`ProviderUnavailable`] means it must stay stopped.
pub(super) fn check_restart(executor: &Executor, id: &str) -> Result<()> {
    if !podman::publishes_ports(executor, id)? {
        return Ok(());
    }
    require_local_engine(executor)?;
    let Some(problem) = network_problem(executor, id)? else {
        return Ok(());
    };
    bail!(
        "the original container {id} on provider {:?} {problem}, so the ports it publishes cannot take effect",
        executor.provider_name()
    )
}

/// How the network of a container verified by ID fails to publish, or
/// `None` when its mappings take effect.
fn network_problem(executor: &Executor, id: &str) -> Result<Option<String>> {
    Ok(match podman::network_mode(executor, id)? {
        Some(mode) if mode.publishes() => None,
        Some(mode) => Some(format!("reports network mode {}", mode.as_str())),
        None => Some("did not report a verifiable network mode in time".to_owned()),
    })
}

/// Before a retained container whose configuration requests ports starts,
/// confirm the engine's locality and the container's effective network by
/// its verified ID. A failure leaves the container untouched and stopped.
pub(super) fn check_retained(
    executor: &Executor,
    options: &RuntimeOptions,
    id: &str,
    workspace: &str,
) -> Result<()> {
    if options.published_ports().is_empty() {
        return Ok(());
    }
    require_own_network(options)?;
    require_local_engine(executor)?;
    let Some(problem) = network_problem(executor, id)? else {
        return Ok(());
    };
    let provider = executor.provider_name();
    bail!(
        "the stopped container {id} on provider {provider:?} {problem}, so its appPort mappings cannot take effect; it was not started. Check the default network in the provider's containers.conf, then run sshpod rebuild {workspace} --provider {provider} to replace it"
    )
}

/// A persistent attach or pull must not trust stale publishing configuration
/// after the provider's engine or the retained container's network changed.
pub(super) fn check_running(
    executor: &Executor,
    options: &RuntimeOptions,
    id: &str,
    workspace: &str,
) -> Result<()> {
    if options.published_ports().is_empty() {
        return Ok(());
    }
    require_own_network(options)?;
    require_local_engine(executor)?;
    if let Some(problem) = network_problem(executor, id)? {
        bail!(
            "the running container {id} on provider {:?} {problem}, so its appPort mappings cannot take effect; check the provider network and run sshpod rebuild {workspace} --provider {} to replace it",
            executor.provider_name(),
            executor.provider_name()
        );
    }
    Ok(())
}

/// Confirm by verified ID that a new container publishes its mappings
/// before it starts; otherwise remove it, but only while it is stopped, so a
/// container someone started meanwhile is never killed. A dropped
/// connection keeps it for the check that precedes every later start.
pub(super) fn verify_created(executor: &Executor, id: &str) -> Result<()> {
    let provider = executor.provider_name();
    let problem = network_problem(executor, id).map_err(|error| {
        error.context(format!(
            "could not verify the network of the created container {id} on provider {provider:?}; it has not been started"
        ))
    })?;
    let Some(problem) = problem else {
        return Ok(());
    };
    let problem = format!(
        "the created container {id} on provider {provider:?} {problem}, so its appPort mappings cannot take effect"
    );
    match podman::remove_stopped(executor, id) {
        Ok(StoppedRemoval::Removed) => bail!(
            "{problem}; it was removed. Check the default network in the provider's containers.conf and retry"
        ),
        Ok(StoppedRemoval::InUse) => bail!(
            "{problem}, and it was started meanwhile, so it was kept; stop and remove container {id} on the provider before retrying"
        ),
        Ok(StoppedRemoval::TimedOut) => bail!(
            "{problem}, and its removal did not finish in time, so whether container {id} still exists is unknown; check for it on the provider and remove it before retrying"
        ),
        Err(error) => Err(error.context(format!(
            "{problem}, and it could not be removed; remove container {id} on the provider before retrying"
        ))),
    }
}

pub(super) fn podman_ports(options: &RuntimeOptions) -> Result<Vec<podman::PublishedPort>> {
    options
        .published_ports()
        .iter()
        .map(|mapping| {
            let (host, container) = (mapping.host(), mapping.container());
            podman::PublishedPort::new(
                (host.start(), host.end()),
                (container.start(), container.end()),
            )
            .ok_or_else(|| anyhow::anyhow!("invalid appPort mapping {mapping}"))
        })
        .collect()
}

/// What failed, so the advice names the state the operator is left with.
#[derive(Clone, Copy)]
pub(super) enum Failure {
    /// `up` could not create the container; nothing was retained.
    Create,
    /// `up` could not start a container that keeps its creation mappings.
    StartRetained,
    /// A rebuild replacement failed; rollback restores the original.
    Rebuild,
}

/// Port conflicts are reported by Podman in provider-specific text that is
/// never parsed; the advice is added to Podman's own failure whenever
/// publishing was requested, never to sshpod's verification failures.
pub(super) fn advise(
    error: anyhow::Error,
    options: &RuntimeOptions,
    failure: Failure,
    workspace: &str,
    provider: &str,
) -> anyhow::Error {
    if options.published_ports().is_empty() || !podman_refused(&error) {
        return error;
    }
    let up = format!("sshpod up {workspace} --provider {provider}");
    error.context(match failure {
        Failure::Create => format!(
            "appPort publishes host ports on the loopback of provider {provider:?}; if one is already in use there, free it and run {up} again"
        ),
        Failure::StartRetained => format!(
            "the container keeps the appPort mappings it was created with; if a published host port is in use on provider {provider:?}, free it and run {up} again. Changing a mapping requires sshpod rebuild {workspace} --provider {provider}"
        ),
        Failure::Rebuild => format!(
            "the replacement publishes appPort host ports on the loopback of provider {provider:?}; if one is already in use there, free it and run sshpod rebuild {workspace} --provider {provider} again"
        ),
    })
}

/// Whether Podman's own create or start invocation failed. sshpod's check
/// of the printed ID, the liveness confirmation after a successful start,
/// and a dropped connection are not a refusal to bind a port.
fn podman_refused(error: &anyhow::Error) -> bool {
    if error.is::<ProviderUnavailable>() || error.is::<podman::InvalidCreatedId>() {
        return false;
    }
    error.is::<podman::LifecycleCommandFailed>()
        || error
            .downcast_ref::<podman::StartupError>()
            .is_some_and(podman::StartupError::start_refused)
}

/// Report the requested mappings, then the running container's effective
/// bindings. The request is reported even when the observation fails, and
/// the bindings are observed, never derived from the request.
pub(super) fn report(executor: &Executor, options: &RuntimeOptions, id: &str) {
    let requested = options.published_ports();
    if requested.is_empty() {
        return;
    }
    let provider = executor.provider_name();
    for mapping in requested {
        progress::emit(
            Level::Info,
            format_args!("Publishing appPort on provider {provider:?} loopback: {mapping}"),
        );
    }
    let Some(bindings) = podman::published_ports(executor, id) else {
        progress::emit(
            Level::Warn,
            format_args!(
                "Could not observe the published ports of the container on provider {provider:?}; run sshpod status to retry"
            ),
        );
        return;
    };
    if bindings.is_empty() {
        progress::emit(
            Level::Warn,
            format_args!("Podman reports no published ports on provider {provider:?}"),
        );
    }
    for binding in bindings {
        let level = if binding.scope == podman::BindScope::Loopback {
            Level::Info
        } else {
            Level::Warn
        };
        progress::emit(
            level,
            format_args!("Published on provider {provider:?}: {binding}"),
        );
    }
}

#[cfg(test)]
mod tests;
