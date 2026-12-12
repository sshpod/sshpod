//! Container removal by verified ID.

use std::time::Duration;

use anyhow::{Result, bail};

use crate::provider::{Bounded, Executor};

/// Bounds a stopped-only removal, which may wait for an SSH prompt or a
/// wedged engine; a cleanup must never hold the workspace lock indefinitely.
const REMOVAL_DEADLINE: Duration = Duration::from_secs(60);
const REMOVAL_OUTPUT_LIMIT: usize = 64 * 1024;

/// Remove only this container. Source mounts and volumes outlive the target.
pub(crate) fn remove(executor: &Executor, id: &str) -> Result<()> {
    executor.run(
        &executor.provider().podman(),
        &["rm".into(), "--force".into(), "--".into(), id.into()],
    )?;
    Ok(())
}

/// The result of [`remove_stopped`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoppedRemoval {
    Removed,
    /// Podman refused because the container is running or paused, so it was
    /// kept.
    InUse,
    /// The removal did not finish within its deadline, so whether the
    /// container still exists is unknown.
    TimedOut,
}

/// Remove this container only while it is not running, so one that was
/// started meanwhile is never killed. Podman documents exit status 2 for a
/// running or paused container.
pub(crate) fn remove_stopped(executor: &Executor, id: &str) -> Result<StoppedRemoval> {
    let output = match executor.bounded_probe(
        &executor.provider().podman(),
        &["rm".into(), "--".into(), id.into()],
        "podman rm",
        REMOVAL_OUTPUT_LIMIT,
        super::time_limit(REMOVAL_DEADLINE),
    )? {
        Bounded::Completed(output) => output,
        Bounded::TimedOut => return Ok(StoppedRemoval::TimedOut),
    };
    if output.status.success() {
        return Ok(StoppedRemoval::Removed);
    }
    if output.status.code() == Some(2) {
        return Ok(StoppedRemoval::InUse);
    }
    // Podman's diagnostic can echo provider-controlled names, so only the
    // status is reported.
    bail!(
        "podman rm failed for container {id} on provider {:?} ({})",
        executor.provider_name(),
        output.status
    )
}
