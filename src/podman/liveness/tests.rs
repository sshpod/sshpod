use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use anyhow::Context;

use super::{
    Failure, Fault, Instance, Liveness, Logs, Outcome, Sample, StartupError, State, Status,
    confirm, parse, same_instance,
};
use crate::provider::{Executor, Provider};

const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const FIRST: &str = "2026-12-11T10:00:00.123456789Z";
const SECOND: &str = "2026-12-11T10:00:02.5Z";

fn instance(started_at: &str) -> anyhow::Result<Instance> {
    Instance::parse(started_at).context("valid start marker")
}

fn state(status: &str, running: bool, exit_code: i32, started_at: &str) -> String {
    serde_json::json!({
        "Id": ID, "Status": status, "Running": running,
        "ExitCode": exit_code, "StartedAt": started_at,
    })
    .to_string()
}

/// The state of an inspection of container [`ID`] by its own ID.
fn parsed(output: &str) -> Result<State, Failure> {
    parse(output, ID, ID).and_then(|inspection| inspection.state())
}

/// Replay observations for a confirmation that starts without a first
/// sample; return its outcome and how many probes it made.
fn sequence(states: &[Result<State, Failure>]) -> (Result<(), Failure>, usize) {
    let mut queue = states.iter().cloned().collect::<VecDeque<_>>();
    let mut calls = 0;
    let result = confirm(
        None,
        Instant::now() + Duration::from_secs(10),
        Duration::ZERO,
        |_| {
            calls += 1;
            queue
                .pop_front()
                .unwrap_or(Err(Failure::InspectFailed))
                .map_err(Fault::from)
        },
        |_| {},
    );
    (result.map(drop).map_err(|fault| fault.failure), calls)
}

#[test]
fn parses_running_exited_paused_and_other_states() -> anyhow::Result<()> {
    assert_eq!(
        parsed(&state("running", true, 0, FIRST)),
        Ok(State::Running(instance(FIRST)?))
    );
    for (status, code) in [("exited", 0), ("exited", 42), ("stopped", 137)] {
        assert_eq!(
            parsed(&state(status, false, code, FIRST)),
            Ok(State::Exited(code))
        );
    }
    assert_eq!(parsed(&state("paused", true, 0, FIRST)), Ok(State::Paused));
    for (text, status) in [
        ("created", Status::Created),
        ("configured", Status::Configured),
        ("initialized", Status::Initialized),
        ("stopping", Status::Stopping),
        ("removing", Status::Removing),
    ] {
        assert_eq!(
            parsed(&state(text, false, 0, FIRST)),
            Ok(State::NotRunning(status))
        );
    }
    // Recognised by value only: any other word is no evidence of a stop.
    for status in ["unknown", "frobnicating"] {
        assert_eq!(
            parsed(&state(status, false, 0, FIRST)),
            Ok(State::Unrecognized)
        );
    }
    Ok(())
}

#[test]
fn a_name_that_refers_to_another_container_is_replaced() {
    let other = "f".repeat(64);
    let output = state("running", true, 0, FIRST).replace(ID, &other);
    assert_eq!(
        parse(&output, ID, "sshpod-demo").map(drop),
        Err(Failure::Replaced("sshpod-demo".to_owned()))
    );
}

#[test]
fn rejects_malformed_and_contradictory_states() {
    let running = state("running", true, 0, FIRST);
    let body = running.trim_start_matches('{');
    for output in [
        String::new(),
        "[]".to_owned(),
        "not json".to_owned(),
        state("running", false, 0, FIRST),
        state("exited", true, 1, FIRST),
        // A running container must carry a valid start marker.
        state("running", true, 0, ""),
        state("running", true, 0, "0001-01-01T00:00:00Z"),
        state("running", true, 0, "yesterday"),
        state("Running", true, 0, FIRST),
        state("exited\u{1b}[2J", false, 1, FIRST),
        state(&"x".repeat(17), false, 1, FIRST),
        state("", false, 1, FIRST),
        running.replace(ID, "not-an-id"),
        running.replace('}', r#","Extra":1}"#),
        r#"{"Id":"x"}"#.to_owned(),
        // Serde would read a struct from its fields in order.
        serde_json::json!([ID, "running", true, 0, FIRST]).to_string(),
        // A map would keep the last of each duplicate, which here is valid.
        format!(r#"{{"Id":"{}",{body}"#, "f".repeat(64)),
        format!(r#"{{"Running":false,{body}"#),
        format!(r#"{{"StartedAt":"0001-01-01T00:00:00Z",{body}"#),
    ] {
        assert_eq!(
            parsed(&output).map(drop),
            Err(Failure::Malformed),
            "{output}"
        );
    }
}

#[test]
fn a_restart_is_its_own_outcome_and_not_a_stop() {
    for (failure, outcome) in [
        (Failure::Restarted, Outcome::Restarted),
        (Failure::Exited(0), Outcome::Stopped),
        (Failure::NotStarted, Outcome::Stopped),
        (Failure::NotRunning(Status::Created), Outcome::Stopped),
        (Failure::UnknownState, Outcome::Unknown),
        (Failure::Missing, Outcome::Gone),
        (Failure::Replaced(ID.to_owned()), Outcome::Gone),
        (Failure::TimedOut, Outcome::Unknown),
        (Failure::StartFailed(None), Outcome::Unknown),
    ] {
        assert_eq!(failure.outcome(), outcome, "{failure:?}");
    }
}

#[test]
fn confirms_the_same_instance_across_two_samples() -> anyhow::Result<()> {
    let running = State::Running(instance(FIRST)?);
    assert_eq!(sequence(&[Ok(running.clone()), Ok(running)]), (Ok(()), 2));
    Ok(())
}

#[test]
fn a_restart_between_samples_fails_instead_of_resetting() -> anyhow::Result<()> {
    let first = State::Running(instance(FIRST)?);
    let restarted = State::Running(instance(SECOND)?);
    assert_eq!(
        sequence(&[Ok(first), Ok(restarted)]),
        (Err(Failure::Restarted), 2)
    );
    Ok(())
}

#[test]
fn reports_each_non_running_outcome_distinctly() -> anyhow::Result<()> {
    let running = State::Running(instance(FIRST)?);
    for (observed, expected) in [
        (Ok(State::Exited(0)), Failure::Exited(0)),
        (Ok(State::Exited(42)), Failure::Exited(42)),
        (Ok(State::Paused), Failure::Paused),
        (
            Ok(State::NotRunning(Status::Created)),
            Failure::NotRunning(Status::Created),
        ),
        (Ok(State::Unrecognized), Failure::UnknownState),
        (Err(Failure::Missing), Failure::Missing),
        (Err(Failure::Malformed), Failure::Malformed),
        (Err(Failure::Unreachable), Failure::Unreachable),
        (Err(Failure::TimedOut), Failure::TimedOut),
        (Err(Failure::InspectFailed), Failure::InspectFailed),
    ] {
        // Death right after start and death within the window are both caught.
        assert_eq!(
            sequence(std::slice::from_ref(&observed)),
            (Err(expected.clone()), 1)
        );
        assert_eq!(
            sequence(&[Ok(running.clone()), observed]),
            (Err(expected), 2)
        );
    }
    Ok(())
}

#[test]
fn waits_for_the_window_from_the_first_sample_within_the_deadline() -> anyhow::Result<()> {
    // Far longer than this test can take, so its own duration never decides.
    let window = Duration::from_secs(60);
    let deadline = Duration::from_secs(120);
    let observed = Instant::now();
    let first = Sample {
        instance: instance(FIRST)?,
        at: observed,
    };
    let paused = Cell::new(None);
    let budgets = RefCell::new(Vec::new());
    let confirmed = confirm(
        Some(first),
        Instant::now() + deadline,
        window,
        |budget| {
            budgets.borrow_mut().push(budget);
            Ok(State::Running(first.instance))
        },
        |wait| paused.set(Some(wait)),
    );
    let elapsed = observed.elapsed();
    assert!(confirmed.is_ok());
    let wait = paused.get().context("confirmation must wait")?;
    // The wait ends exactly one window after the first sample, however long
    // this test took to get there.
    assert!(wait <= window && wait + elapsed >= window, "{wait:?}");
    // The reused first sample costs no probe; the second gets the remaining budget.
    assert!(matches!(
        budgets.borrow().as_slice(),
        [budget] if *budget <= deadline
    ));

    // A window that cannot end before the deadline is a timeout, not a pass.
    let late = confirm(
        Some(first),
        Instant::now() + window / 2,
        window,
        |_| Ok(State::Running(first.instance)),
        |_| {},
    );
    assert!(matches!(late, Err(fault) if fault.failure == Failure::TimedOut));
    Ok(())
}

#[test]
fn an_exhausted_deadline_times_out_without_probing() -> anyhow::Result<()> {
    let first = Sample {
        instance: instance(FIRST)?,
        at: Instant::now(),
    };
    let result = same_instance(&first, Instant::now(), |_| {
        Err(Failure::InspectFailed.into())
    });
    assert!(matches!(result, Err(fault) if fault.failure == Failure::TimedOut));
    Ok(())
}

#[test]
fn a_running_observation_that_returns_after_the_deadline_times_out() -> anyhow::Result<()> {
    let first = Sample {
        instance: instance(FIRST)?,
        at: Instant::now(),
    };
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut calls = 0;
    let result = same_instance(&first, deadline, |_| {
        calls += 1;
        // The probe itself outlives the deadline, as a slow but unkilled
        // one can; the elapsed time is the behavior under test.
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()) * 2);
        Ok(State::Running(first.instance))
    });
    assert!(matches!(result, Err(fault) if fault.failure == Failure::TimedOut));
    assert_eq!(calls, 1);
    Ok(())
}

#[test]
fn ownership_samples_require_a_valid_start_marker() {
    let now = Instant::now();
    assert!(Sample::observed(Some(FIRST), now).is_some());
    for marker in [None, Some(""), Some("0001-01-01T00:00:00Z"), Some("soon")] {
        assert!(Sample::observed(marker, now).is_none(), "{marker:?}");
    }
}

/// A fake Podman executable in a fresh directory, removed on drop.
struct FakePodman(PathBuf);

impl FakePodman {
    fn new(body: &str) -> anyhow::Result<Self> {
        let temp = Command::new("mktemp").arg("-d").output()?;
        anyhow::ensure!(temp.status.success(), "mktemp failed");
        let fake = Self(PathBuf::from(String::from_utf8(temp.stdout)?.trim()));
        // A child process writes the script, so no descriptor open for
        // writing can leak into another test's fork and make executing it
        // fail with ETXTBSY.
        let written = Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
                "sh",
                &format!("#!/bin/sh\ncd \"${{0%/*}}\"\n{body}\n"),
            ])
            .arg(fake.0.join("podman"))
            .status()?;
        anyhow::ensure!(written.success(), "could not write the fake Podman");
        Ok(fake)
    }

    fn executor(&self) -> Executor {
        Executor::new(
            "local",
            &Provider::Local {
                podman: self.0.join("podman"),
            },
        )
    }
}

impl Drop for FakePodman {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn failure_of(result: Result<Sample, StartupError>) -> anyhow::Result<StartupError> {
    result.err().context("expected a startup failure")
}

#[test]
fn a_hung_probe_times_out_within_its_budget() -> anyhow::Result<()> {
    let fake = FakePodman::new("exec sleep 30")?;
    let executor = fake.executor();
    let liveness = Liveness::new(&executor, ID, Logs::Retained);
    let started = Instant::now();
    let fault = liveness
        .observe(Duration::from_millis(200))
        .err()
        .context("a hung probe must fail")?;
    assert!(started.elapsed() < Duration::from_secs(5));
    let error = liveness.error(fault);
    assert_eq!(error.failure(), &Failure::TimedOut);
    assert!(error.to_string().contains("startup outcome is unknown"));
    Ok(())
}

/// Printed on Podman's stderr; error messages must never contain it.
const STDERR: &str = "stderr-sentinel-81c4\u{1b}[2J";

fn message(error: StartupError) -> anyhow::Result<String> {
    let message = format!("{:#}", anyhow::Error::from(error));
    anyhow::ensure!(
        !message.contains("stderr-sentinel") && !message.contains('\u{1b}'),
        "Podman diagnostics leaked: {message:?}"
    );
    Ok(message)
}

/// A failed `podman start` and whether its classification inspects the
/// container afterwards.
struct StartCase {
    start: String,
    inspected: bool,
    never_ran: bool,
}

fn launch_failure(code: i32, inspected: bool, never_ran: bool) -> StartCase {
    StartCase {
        start: format!(
            "echo 'Error: OCI runtime error: executable file not found {STDERR}' >&2; exit {code}"
        ),
        inspected,
        never_ran,
    }
}

#[test]
fn only_a_confirmed_launch_failure_means_the_entrypoint_never_ran() -> anyhow::Result<()> {
    // `state` holds what the inspection reports; a container that never
    // started carries Podman's year-1 start marker.
    let never = state("created", false, 0, "0001-01-01T00:00:00Z");
    let earlier = state("exited", false, 1, FIRST);
    let running = state("running", true, 0, SECOND);
    let configured = state("configured", false, 0, "0001-01-01T00:00:00Z");
    // Contradictory: running, in a never-started status, with no valid time.
    let contradictory = state("created", true, 0, "garbage");
    let malformed = state("stopped", false, 0, "0001-01-01");
    let unmarked = state("created", false, 0, "");
    let unrecognized = state("frobnicating", false, 0, "0001-01-01T00:00:00Z");
    for (case, inspection, status) in [
        (launch_failure(125, true, true), &never, 125),
        (launch_failure(126, true, true), &never, 126),
        (launch_failure(127, true, true), &never, 127),
        (launch_failure(125, true, true), &configured, 125),
        // Started before, so this start may have run the entrypoint.
        (launch_failure(125, true, false), &earlier, 125),
        // Only a parsed zero start time and a consistent state prove it.
        (launch_failure(125, true, false), &contradictory, 125),
        (launch_failure(125, true, false), &malformed, 125),
        (launch_failure(125, true, false), &unmarked, 125),
        (launch_failure(125, true, false), &unrecognized, 125),
        (launch_failure(1, false, false), &never, 1),
        (launch_failure(128, false, false), &never, 128),
        (
            StartCase {
                start: format!("printf '%s' '{STDERR}' >&2; exit 125"),
                inspected: false,
                never_ran: false,
            },
            &never,
            125,
        ),
        // The recognised text lies beyond the retained diagnostic prefix.
        (
            StartCase {
                start: "head -c 100000 /dev/zero | tr '\\0' x >&2; echo ' OCI runtime error' >&2; exit 125".to_owned(),
                inspected: false,
                never_ran: false,
            },
            &never,
            125,
        ),
        // A wrapper that started the container, then reported a launch failure.
        (
            StartCase {
                start: format!(
                    "printf '%s' '{running}' > state; echo 'Error: OCI runtime error {STDERR}' >&2; exit 125"
                ),
                inspected: true,
                never_ran: false,
            },
            &never,
            125,
        ),
    ] {
        let fake = FakePodman::new(&format!(
            "echo \"$1\" >> calls\ncase \"$1\" in start) {};; container) cat state; exit 0;; esac\nexit 99",
            case.start
        ))?;
        fs::write(fake.0.join("state"), inspection)?;
        let error = failure_of(Liveness::new(&fake.executor(), ID, Logs::Retained).start())?;
        let expected = if case.never_ran {
            Failure::NotStarted
        } else {
            Failure::StartFailed(Some(std::process::ExitStatus::from_raw(status << 8)))
        };
        assert_eq!(error.failure(), &expected, "{}", case.start);
        let message = message(error)?;
        if case.never_ran {
            assert!(message.contains("its entrypoint never ran"), "{message}");
        } else {
            assert!(message.contains("podman start failed"), "{message}");
            assert!(message.contains("startup outcome is unknown"), "{message}");
            assert!(!message.contains("never ran"), "{message}");
        }
        // The start is attempted once, and never followed by a log read.
        let calls = if case.inspected {
            "start\ncontainer\n"
        } else {
            "start\n"
        };
        assert_eq!(fs::read_to_string(fake.0.join("calls"))?, calls);
    }
    Ok(())
}

#[test]
fn a_client_killed_after_podman_started_the_container_is_unknown() -> anyhow::Result<()> {
    let fake = FakePodman::new(
        "echo \"$1\" >> calls\ncase \"$1\" in start) echo running > state; kill -9 $$;; esac\nexit 99",
    )?;
    let error = failure_of(Liveness::new(&fake.executor(), ID, Logs::Retained).start())?;
    assert_eq!(
        error.failure(),
        &Failure::StartFailed(Some(std::process::ExitStatus::from_raw(9)))
    );
    assert_eq!(error.outcome(), Outcome::Unknown);
    assert_eq!(fs::read_to_string(fake.0.join("calls"))?, "start\n");
    Ok(())
}

#[test]
fn named_probes_verify_that_the_name_still_refers_to_the_container() -> anyhow::Result<()> {
    let other = "f".repeat(64);
    for (output, expected) in [
        (
            state("running", true, 0, FIRST).replace(ID, &other),
            Failure::Replaced("sshpod-demo".to_owned()),
        ),
        (String::new(), Failure::Missing),
    ] {
        // Absent output means the name is free: inspect fails, exists says 1.
        let fake = FakePodman::new(
            "printf '%s\\n' \"$*\" >> calls\ncase \"$2\" in inspect) test -s state || exit 125; cat state; exit 0;; exists) exit 1;; esac\nexit 99",
        )?;
        fs::write(fake.0.join("state"), output)?;
        let executor = fake.executor();
        let first = Sample {
            instance: instance(FIRST)?,
            at: Instant::now(),
        };
        let error = failure_of(
            Liveness::named(&executor, "sshpod-demo", ID, Logs::Retained).recheck(&first),
        )?;
        assert_eq!(error.failure(), &expected);
        assert_eq!(error.outcome(), Outcome::Gone);
        let calls = fs::read_to_string(fake.0.join("calls"))?;
        assert!(
            calls.lines().all(|call| call.ends_with(" sshpod-demo")),
            "{calls}"
        );
    }
    Ok(())
}

#[test]
fn absence_is_confirmed_by_status_not_by_podman_wording() -> anyhow::Result<()> {
    for (exists, expected) in [(0, Failure::InspectFailed), (1, Failure::Missing)] {
        let fake = FakePodman::new(&format!(
            "echo \"$2\" >> calls\ncase \"$2\" in inspect) echo 'Error: no such container {STDERR}' >&2; exit 125;; exists) exit {exists};; esac\nexit 99"
        ))?;
        let executor = fake.executor();
        let error = failure_of(Liveness::new(&executor, ID, Logs::Retained).confirm(None))?;
        assert_eq!(error.failure(), &expected);
        let message = message(error)?;
        if expected == Failure::InspectFailed {
            assert!(
                message.contains("podman container inspect failed (exit status: 125)"),
                "{message}"
            );
        }
        assert_eq!(
            fs::read_to_string(fake.0.join("calls"))?,
            "inspect\nexists\n"
        );
    }
    // Empty stderr is no evidence either way.
    let fake =
        FakePodman::new("case \"$2\" in inspect) exit 125;; exists) exit 1;; esac\nexit 99")?;
    let error = failure_of(Liveness::new(&fake.executor(), ID, Logs::Retained).confirm(None))?;
    assert_eq!(error.failure(), &Failure::Missing);
    Ok(())
}

#[test]
fn logs_hints_quote_the_configured_executable() {
    let podman = "/opt/it's here/podman";
    for (provider, expected) in [
        (
            Provider::Local {
                podman: podman.into(),
            },
            format!(
                "container {ID} on provider \"p\" exited during startup (exit code 3); show its output with `'/opt/it'\"'\"'s here/podman' logs --tail 20 {ID}` as the same user"
            ),
        ),
        (
            Provider::Ssh {
                host: "h".into(),
                podman: podman.into(),
                ssh_args: Vec::new(),
            },
            format!(
                "container {ID} on provider \"p\" exited during startup (exit code 3); show its output by running `'/opt/it'\"'\"'s here/podman' logs --tail 20 {ID}` on the provider host as the user sshpod connects as"
            ),
        ),
    ] {
        let executor = Executor::new("p", &provider);
        let liveness = Liveness::new(&executor, ID, Logs::Retained);
        assert_eq!(
            liveness.error(Failure::Exited(3).into()).to_string(),
            expected
        );
        let deferred = Liveness::new(&executor, ID, Logs::Deferred);
        assert_eq!(
            deferred.error(Failure::Exited(3).into()).to_string(),
            format!("container {ID} on provider \"p\" exited during startup (exit code 3)")
        );
    }
}

#[test]
fn startup_failures_name_the_logs_command_without_reading_logs() -> anyhow::Result<()> {
    let fake = FakePodman::new(&format!(
        "echo \"$1\" >> calls\ncase \"$1\" in start) exit 0;; container) printf '%s' '{}'; exit 0;; esac\nexit 99",
        state("exited", false, 42, FIRST)
    ))?;
    let executor = fake.executor();
    let podman = executor.provider().podman().into_owned();
    for (logs, expected) in [
        (
            Logs::Retained,
            Some(format!("`{podman} logs --tail 20 {ID}` as the same user")),
        ),
        (Logs::Deferred, None),
    ] {
        let error = failure_of(Liveness::new(&executor, ID, logs).start())?;
        assert_eq!(error.failure(), &Failure::Exited(42));
        assert!(error.entrypoint_exited() && error.outcome() == Outcome::Stopped);
        let message = error.to_string();
        assert!(
            message.contains("exited during startup (exit code 42)"),
            "{message}"
        );
        // The Dev Container property belongs to the workspace layer.
        assert!(!message.contains("overrideCommand"), "{message}");
        assert_eq!(message.contains("logs --tail"), expected.is_some());
        if let Some(expected) = expected {
            assert!(message.contains(&expected), "{message}");
        }
    }
    assert_eq!(
        fs::read_to_string(fake.0.join("calls"))?,
        "start\ncontainer\nstart\ncontainer\n"
    );
    Ok(())
}

#[test]
fn explains_a_failed_step_only_when_the_container_stopped() -> anyhow::Result<()> {
    let fake = FakePodman::new("test -f output || exit 125\ncat output")?;
    let executor = fake.executor();
    let liveness = Liveness::new(&executor, ID, Logs::Retained);
    let sample = Sample {
        instance: instance(FIRST)?,
        at: Instant::now(),
    };
    let output = fake.0.join("output");
    fs::write(&output, state("exited", false, 3, FIRST))?;
    let explained = liveness.explain(anyhow::anyhow!("postCreateCommand failed"), &sample);
    let message = format!("{explained:#}");
    assert!(message.contains("exit code 3"), "{message}");
    assert!(message.contains("postCreateCommand failed"), "{message}");

    // An inspection failure never masks the step's own error; the fake
    // reports the container as present, so it is not missing either.
    fs::remove_file(&output)?;
    let kept = liveness.explain(anyhow::anyhow!("checkpoint write failed"), &sample);
    assert_eq!(format!("{kept:#}"), "checkpoint write failed");
    fs::write(&output, state("running", true, 0, FIRST))?;
    let kept = liveness.explain(anyhow::anyhow!("hook failed"), &sample);
    assert_eq!(format!("{kept:#}"), "hook failed");
    Ok(())
}
