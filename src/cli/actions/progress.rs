use std::{
    io::{self, Write},
    time::Instant,
};

use anyhow::Result;
use jiff::Timestamp;

pub(super) fn timed<T>(
    action: &str,
    workspace: &str,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    let timestamp = Timestamp::now();
    // Progress is best effort so a closed diagnostic stream does not change
    // the outcome of a workspace operation.
    let _ = writeln!(
        io::stderr().lock(),
        "[{timestamp:.0}] {action} workspace {workspace:?}"
    );

    let result = run();
    let timestamp = Timestamp::now();
    let elapsed = started.elapsed().as_secs_f64();
    let outcome = if result.is_ok() { "Finished" } else { "Failed" };
    let _ = writeln!(
        io::stderr().lock(),
        "[{timestamp:.0}] {outcome} {action_lower} workspace {workspace:?} ({elapsed:.2}s)",
        action_lower = action.to_ascii_lowercase(),
    );
    result
}
