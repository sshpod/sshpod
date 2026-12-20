//! Confirm that a container whose image owns its main process keeps running.
//!
//! No finite check guarantees later survival or service readiness. Two
//! running observations of the same start instance at least [`WINDOW`] apart
//! reject entrypoints that exit, daemonize, or are restarted right after
//! start. Neither container output nor Podman's diagnostics are read into
//! messages: logs can hold secrets, so failures name a command that shows
//! them instead.

use std::{
    fmt,
    process::ExitStatus,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::provider::{
    Bounded, CommandOutput, Executor, Provider, ProviderUnavailable, shell_quote,
};

const WINDOW: Duration = Duration::from_secs(1);
/// Starts after `podman start` returns and bounds every state probe.
const DEADLINE: Duration = Duration::from_secs(10);
/// Bounds `podman start` itself, which may wait for an SSH prompt.
const START_DEADLINE: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: usize = 4096;
// `ExitCode` distinguishes this template from the ownership inspection.
const FORMAT: &str = r#"{"Id":{{json .ID}},"Status":{{json .State.Status}},"Running":{{json .State.Running}},"ExitCode":{{json .State.ExitCode}},"StartedAt":{{json .State.StartedAt}}}"#;

/// One start of a container, identified by Podman's start time. A PID alone
/// cannot tell a restart apart, because PIDs are reused across instances.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Instance(jiff::Timestamp);

impl Instance {
    fn parse(started_at: &str) -> Option<Self> {
        // Podman reports a container that never started as year 1.
        started_at
            .parse::<jiff::Timestamp>()
            .ok()
            .filter(|time| *time > jiff::Timestamp::UNIX_EPOCH)
            .map(Self)
    }
}

/// A running observation of one instance and when it was confirmed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    instance: Instance,
    at: Instant,
}

impl Sample {
    /// A running observation that completed no later than `at`, such as the
    /// ownership inspection. Without a valid start marker there is none.
    pub(crate) fn observed(started_at: Option<&str>, at: Instant) -> Option<Self> {
        started_at
            .and_then(Instance::parse)
            .map(|instance| Self { instance, at })
    }

    pub(crate) const fn started_at(self) -> jiff::Timestamp {
        self.instance.0
    }
}

/// A Podman status, other than running, exited, or paused, in which the
/// container is known not to run. Only these values are ever shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Created,
    Configured,
    Initialized,
    Stopping,
    Removing,
}

impl Status {
    fn parse(status: &str) -> Option<Self> {
        Some(match status {
            "created" => Self::Created,
            "configured" => Self::Configured,
            "initialized" => Self::Initialized,
            "stopping" => Self::Stopping,
            "removing" => Self::Removing,
            _ => return None,
        })
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Configured => "configured",
            Self::Initialized => "initialized",
            Self::Stopping => "stopping",
            Self::Removing => "removing",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum State {
    Running(Instance),
    /// A confirmed terminal state with the main process's exit code.
    Exited(i32),
    Paused,
    NotRunning(Status),
    /// A status this release does not recognise, which proves nothing.
    Unrecognized,
}

/// What a failed confirmation established about the container.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    /// Known not to be running.
    Stopped,
    /// Running, but as a different instance than the one first observed.
    Restarted,
    /// The probed name or ID no longer refers to the container.
    Gone,
    /// It may or may not be running.
    Unknown,
}

/// Why the container could not be confirmed running.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    /// The OCI runtime could not launch the entrypoint, so it never ran.
    NotStarted,
    /// `podman start` failed or was killed after Podman may have started the
    /// container. `None` when it could not be run or its output was invalid.
    StartFailed(Option<ExitStatus>),
    StartTimedOut,
    Exited(i32),
    /// A different instance than the one first observed is running.
    Restarted,
    Paused,
    NotRunning(Status),
    /// Podman reported a status that is not recognised.
    UnknownState,
    Missing,
    /// The probed name refers to another container.
    Replaced(String),
    Malformed,
    InspectFailed,
    TimedOut,
    Unreachable,
}

impl Failure {
    const fn outcome(&self) -> Outcome {
        match self {
            Self::NotStarted | Self::Exited(_) | Self::Paused | Self::NotRunning(_) => {
                Outcome::Stopped
            }
            Self::Restarted => Outcome::Restarted,
            Self::Missing | Self::Replaced(_) => Outcome::Gone,
            Self::StartFailed(_)
            | Self::StartTimedOut
            | Self::UnknownState
            | Self::Malformed
            | Self::InspectFailed
            | Self::TimedOut
            | Self::Unreachable => Outcome::Unknown,
        }
    }

    /// The container's own process stopped, so its output explains why.
    const fn shows_output(&self) -> bool {
        matches!(
            self,
            Self::Exited(_) | Self::Restarted | Self::NotRunning(_)
        )
    }
}

struct Fault {
    failure: Failure,
    cause: Option<anyhow::Error>,
}

impl From<Failure> for Fault {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            cause: None,
        }
    }
}

/// Whether a failed container's logs can be named when it fails.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Logs {
    Retained,
    /// The caller may remove the container, so it reports where the logs
    /// are once its cleanup has finished.
    Deferred,
}

/// How to read a container's output without sshpod reading it. The
/// configured executable is quoted for the shell the user runs it in.
pub(crate) fn logs_hint(executor: &Executor, id: &str) -> String {
    let command = format!(
        "{} logs --tail 20 {id}",
        shell_quote(&executor.provider().podman())
    );
    match executor.provider() {
        Provider::Local { .. } => format!("show its output with `{command}` as the same user"),
        Provider::Ssh { .. } => format!(
            "show its output by running `{command}` on the provider host as the user sshpod connects as"
        ),
    }
}

/// A startup that could not be confirmed. The message never contains
/// container output or Podman diagnostics.
#[derive(Debug)]
pub(crate) struct StartupError {
    provider: String,
    id: String,
    failure: Failure,
    logs: Option<String>,
    cause: Option<anyhow::Error>,
}

impl StartupError {
    #[cfg(test)]
    pub(crate) const fn failure(&self) -> &Failure {
        &self.failure
    }

    /// What the failure established. `Unknown` when the state could not be
    /// read, or Podman may have started the container before the client
    /// failed.
    pub(crate) const fn outcome(&self) -> Outcome {
        self.failure.outcome()
    }

    /// Podman's own `podman start` invocation failed, as opposed to the
    /// confirmation that the started instance keeps running.
    pub(crate) const fn start_refused(&self) -> bool {
        matches!(
            self.failure,
            Failure::NotStarted | Failure::StartFailed(Some(_))
        )
    }

    pub(crate) const fn entrypoint_exited(&self) -> bool {
        matches!(self.failure, Failure::Exited(_) | Failure::Restarted)
    }

    pub(crate) const fn shows_output(&self) -> bool {
        self.failure.shows_output()
    }
}

impl fmt::Display for StartupError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { provider, id, .. } = self;
        let unknown = "the startup outcome is unknown, and sshpod will not start the container again automatically";
        match &self.failure {
            Failure::NotStarted => write!(
                out,
                "Podman could not launch container {id} on provider {provider:?}, so its entrypoint never ran"
            )?,
            Failure::StartFailed(status) => {
                write!(
                    out,
                    "podman start failed for container {id} on provider {provider:?}"
                )?;
                if let Some(status) = status {
                    write!(out, " ({status})")?;
                }
                write!(out, "; {unknown}")?;
            }
            Failure::StartTimedOut => write!(
                out,
                "podman start for container {id} on provider {provider:?} did not finish in time; {unknown}"
            )?,
            Failure::Exited(code) => write!(
                out,
                "container {id} on provider {provider:?} exited during startup (exit code {code})"
            )?,
            Failure::Restarted => write!(
                out,
                "container {id} on provider {provider:?} was restarted during startup, so its first entrypoint process exited"
            )?,
            Failure::Paused => write!(
                out,
                "container {id} on provider {provider:?} is paused, so its startup cannot be confirmed; unpause it and retry"
            )?,
            Failure::NotRunning(status) => write!(
                out,
                "container {id} on provider {provider:?} is {} instead of running",
                status.as_str()
            )?,
            Failure::UnknownState => write!(
                out,
                "Podman reported a state that sshpod does not recognize for container {id} on provider {provider:?}; {unknown}"
            )?,
            Failure::Missing => write!(
                out,
                "container {id} on provider {provider:?} disappeared during startup"
            )?,
            Failure::Replaced(target) => write!(
                out,
                "container name {target} on provider {provider:?} no longer refers to container {id}"
            )?,
            Failure::Malformed => write!(
                out,
                "Podman returned an invalid state for container {id} on provider {provider:?}"
            )?,
            Failure::InspectFailed => write!(
                out,
                "could not read the state of container {id} on provider {provider:?}"
            )?,
            Failure::TimedOut => write!(
                out,
                "reading the state of container {id} on provider {provider:?} did not finish within {} seconds; {unknown}",
                DEADLINE.as_secs()
            )?,
            Failure::Unreachable => write!(
                out,
                "provider {provider:?} became unreachable while starting container {id}; {unknown}"
            )?,
        }
        match &self.logs {
            Some(hint) if self.failure.shows_output() => write!(out, "; {hint}"),
            Some(_) | None => Ok(()),
        }
    }
}

impl std::error::Error for StartupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause
            .as_ref()
            .map(|cause| AsRef::<dyn std::error::Error + Send + Sync>::as_ref(cause) as _)
    }
}

/// Startup checks for one verified container ID.
pub(crate) struct Liveness<'a> {
    executor: &'a Executor,
    id: &'a str,
    /// What each state probe resolves: the ID itself, or a name that must
    /// still refer to it.
    target: &'a str,
    logs: Logs,
}

impl<'a> Liveness<'a> {
    pub(crate) const fn new(executor: &'a Executor, id: &'a str, logs: Logs) -> Self {
        Self {
            executor,
            id,
            target: id,
            logs,
        }
    }

    /// Checks that resolve `name` on every probe and accept it only while it
    /// refers to container `id`. A start still addresses the ID.
    pub(crate) const fn named(
        executor: &'a Executor,
        name: &'a str,
        id: &'a str,
        logs: Logs,
    ) -> Self {
        Self {
            executor,
            id,
            target: name,
            logs,
        }
    }

    /// Start the container and confirm that the started instance keeps
    /// running. Unless the entrypoint is shown never to have run, a failed
    /// start leaves the outcome unknown; it is never repeated.
    pub(crate) fn start(&self) -> Result<Sample, StartupError> {
        self.executor
            .progress(format_args!("Starting the container"));
        let fault = match self.run(
            &["start", self.id],
            "podman start",
            super::time_limit(START_DEADLINE),
        ) {
            Ok(Bounded::Completed(output)) if output.status.success() => {
                return self.confirm(None);
            }
            Ok(Bounded::Completed(output)) => self.start_failure(&output),
            Ok(Bounded::TimedOut) => Failure::StartTimedOut.into(),
            Err(error) => Fault {
                failure: if error.is::<ProviderUnavailable>() {
                    Failure::Unreachable
                } else {
                    Failure::StartFailed(None)
                },
                cause: Some(error),
            },
        };
        Err(self.error(fault))
    }

    /// Confirm with a fresh deadline that `first`, or a new running sample,
    /// and one at least [`WINDOW`] later observe the same instance.
    pub(crate) fn confirm(&self, first: Option<Sample>) -> Result<Sample, StartupError> {
        confirm(
            first,
            Instant::now() + DEADLINE,
            WINDOW,
            |budget| self.observe(budget),
            std::thread::sleep,
        )
        .map_err(|fault| self.error(fault))
    }

    /// Confirm that the instance of `sample` is still running.
    pub(crate) fn recheck(&self, sample: &Sample) -> Result<Sample, StartupError> {
        same_instance(sample, Instant::now() + DEADLINE, |budget| {
            self.observe(budget)
        })
        .map_err(|fault| self.error(fault))
    }

    /// Add what happened to the container to a failed step's error. The
    /// step's error stays in the chain; an inspection that fails adds nothing.
    pub(crate) fn explain(&self, error: anyhow::Error, sample: &Sample) -> anyhow::Error {
        match self.recheck(sample) {
            Err(known) if known.outcome() != Outcome::Unknown => error.context(known),
            Ok(_) | Err(_) => error,
        }
    }

    /// Classify a failed `podman start`. Only a recognised OCI launch failure
    /// of a container that a bounded inspection then shows not running and
    /// never started proves that the entrypoint never ran; Podman's
    /// diagnostic is matched here but never shown. Anything else, including a
    /// client killed after Podman may have started the container, leaves the
    /// outcome unknown.
    fn start_failure(&self, output: &CommandOutput) -> Fault {
        let unknown = Failure::StartFailed(Some(output.status));
        let launch_failed = matches!(output.status.code(), Some(125..=127))
            && output.stderr.contains("OCI runtime");
        if !launch_failed {
            return unknown.into();
        }
        match self.inspect(DEADLINE) {
            Ok(inspection) if inspection.never_started() => Failure::NotStarted.into(),
            Ok(_) => unknown.into(),
            Err(fault) => Fault {
                failure: unknown,
                cause: fault.cause,
            },
        }
    }

    fn run(&self, args: &[&str], operation: &str, budget: Duration) -> anyhow::Result<Bounded> {
        let executor = self.executor;
        let args = args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>();
        executor.bounded_probe(
            &executor.provider().podman(),
            &args,
            operation,
            OUTPUT_LIMIT,
            budget,
        )
    }

    fn probe(
        &self,
        args: &[&str],
        operation: &str,
        budget: Duration,
    ) -> Result<CommandOutput, Fault> {
        match self.run(args, operation, budget) {
            Ok(Bounded::Completed(output)) => Ok(output),
            Ok(Bounded::TimedOut) => Err(Failure::TimedOut.into()),
            Err(error) => Err(Fault {
                failure: if error.is::<ProviderUnavailable>() {
                    Failure::Unreachable
                } else {
                    Failure::InspectFailed
                },
                cause: Some(error),
            }),
        }
    }

    fn observe(&self, budget: Duration) -> Result<State, Fault> {
        self.inspect(budget)?.state().map_err(Fault::from)
    }

    fn inspect(&self, budget: Duration) -> Result<Inspection, Fault> {
        let deadline = Instant::now() + budget;
        let inspection = self.probe(
            &["container", "inspect", "--format", FORMAT, self.target],
            "podman container inspect",
            budget,
        )?;
        if inspection.status.success() {
            return parse(&inspection.stdout, self.id, self.target).map_err(Fault::from);
        }
        // Podman's wording is not a contract, so absence is confirmed by
        // status within what remains of the same budget.
        let remaining = remaining(deadline).ok_or(Failure::TimedOut)?;
        let exists = self.probe(
            &["container", "exists", self.target],
            "podman container exists",
            remaining,
        )?;
        if exists.status.code() == Some(1) {
            return Err(Failure::Missing.into());
        }
        Err(Fault {
            failure: Failure::InspectFailed,
            cause: Some(anyhow::anyhow!(
                "podman container inspect failed ({})",
                inspection.status
            )),
        })
    }

    fn error(&self, fault: Fault) -> StartupError {
        let logs = match self.logs {
            Logs::Retained => Some(logs_hint(self.executor, self.id)),
            Logs::Deferred => None,
        };
        StartupError {
            provider: self.executor.provider_name().to_owned(),
            id: self.id.to_owned(),
            failure: fault.failure,
            logs,
            cause: fault.cause,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Inspection {
    id: String,
    status: String,
    running: bool,
    exit_code: i32,
    started_at: String,
}

impl Inspection {
    fn state(&self) -> Result<State, Failure> {
        match (self.status.as_str(), self.running) {
            ("running", true) => Instance::parse(&self.started_at)
                .map(State::Running)
                .ok_or(Failure::Malformed),
            ("running", false) | ("exited" | "stopped", true) => Err(Failure::Malformed),
            ("exited" | "stopped", false) => Ok(State::Exited(self.exit_code)),
            ("paused", _) => Ok(State::Paused),
            (status, _) => Ok(Status::parse(status).map_or(State::Unrecognized, State::NotRunning)),
        }
    }

    /// Not running, in a status Podman gives a container that never ran, and
    /// carrying Podman's zero start time. Anything malformed or contradictory
    /// proves nothing.
    fn never_started(&self) -> bool {
        // Go's zero time, 0001-01-01T00:00:00Z, in Unix seconds.
        const ZERO_TIME: i64 = -62_135_596_800;
        !self.running
            && matches!(self.status.as_str(), "created" | "configured" | "exited")
            && self
                .started_at
                .parse::<jiff::Timestamp>()
                .is_ok_and(|time| time.as_second() == ZERO_TIME && time.subsec_nanosecond() == 0)
    }
}

/// Parse an inspection of `target`, which must report container `id`.
fn parse(output: &str, id: &str, target: &str) -> Result<Inspection, Failure> {
    // Serde also reads a struct from a positional array, and a map
    // deserialized first would merge duplicate fields; only the object the
    // template prints, deserialized directly, is valid.
    if !output.trim_start().starts_with('{') {
        return Err(Failure::Malformed);
    }
    let inspection: Inspection = serde_json::from_str(output).map_err(|_| Failure::Malformed)?;
    // Only a short lowercase word is a status at all; even then, only
    // recognised values are shown.
    if !super::inspect::valid_id(&inspection.id)
        || !super::inspect::plain_status(&inspection.status)
    {
        return Err(Failure::Malformed);
    }
    if inspection.id != id {
        return Err(Failure::Replaced(target.to_owned()));
    }
    Ok(inspection)
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|budget| !budget.is_zero())
}

fn sample(
    deadline: Instant,
    observe: &mut impl FnMut(Duration) -> Result<State, Fault>,
) -> Result<Sample, Fault> {
    let budget = remaining(deadline).ok_or(Failure::TimedOut)?;
    match observe(budget)? {
        // A running observation that returns after the deadline is too
        // late to confirm anything.
        State::Running(_) if remaining(deadline).is_none() => Err(Failure::TimedOut.into()),
        State::Running(instance) => Ok(Sample {
            instance,
            at: Instant::now(),
        }),
        State::Exited(code) => Err(Failure::Exited(code).into()),
        State::Paused => Err(Failure::Paused.into()),
        State::NotRunning(status) => Err(Failure::NotRunning(status).into()),
        State::Unrecognized => Err(Failure::UnknownState.into()),
    }
}

fn same_instance(
    first: &Sample,
    deadline: Instant,
    mut observe: impl FnMut(Duration) -> Result<State, Fault>,
) -> Result<Sample, Fault> {
    let next = sample(deadline, &mut observe)?;
    if next.instance != first.instance {
        return Err(Failure::Restarted.into());
    }
    Ok(next)
}

fn confirm(
    first: Option<Sample>,
    deadline: Instant,
    window: Duration,
    mut observe: impl FnMut(Duration) -> Result<State, Fault>,
    pause: impl FnOnce(Duration),
) -> Result<Sample, Fault> {
    let first = match first {
        Some(first) => first,
        None => sample(deadline, &mut observe)?,
    };
    let due = first.at + window;
    if due >= deadline {
        return Err(Failure::TimedOut.into());
    }
    if let Some(wait) = due.checked_duration_since(Instant::now()) {
        pause(wait);
    }
    same_instance(&first, deadline, observe)
}

#[cfg(test)]
mod tests;
