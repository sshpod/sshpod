use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::process::{Pid, Signal, getpgid, kill_process, kill_process_group, test_kill_process};

use super::{Fixture, ROOTLESS_INFO, projecting_podman, script};
use crate::compose_features;

fn ignoring(f: &Fixture, target: &str, signal: &str) -> Command {
    let mut shell = Command::new("/bin/sh");
    shell.args([
        "-c",
        r#"trap '' "$1" || exit 97; shift; exec "$@""#,
        "sh",
        signal,
        env!("CARGO_BIN_EXE_sshpod"),
    ]);
    f.command_with(target, shell)
}

#[test]
fn inherited_ignores_survive_isolated_checks() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    let ssh = f.0.join("ssh");
    let original = fs::read_to_string(&ssh)?;
    // Signal sshpod from the isolated check itself, before returning its report.
    script(
        &ssh,
        &original.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nkill -\"$TEST_SIGNAL\" \"$PPID\" || exit 96\n",
            1,
        ),
    )?;
    for signal in ["HUP", "INT", "TERM"] {
        let output = ignoring(&f, "remote", signal)
            .env("TEST_SIGNAL", signal)
            .args(["doctor", "--provider", "remote"])
            .output()?;
        assert!(output.status.success(), "{signal}: {output:?}");
    }
    Ok(())
}

#[test]
fn inherited_ignores_survive_foreground_sessions() -> Result<()> {
    let f = Fixture::new()?;
    // Remote exec replaces sshpod; local exec uses a private environment file.
    for target in ["remote", "local"] {
        for signal in ["HUP", "INT", "TERM"] {
            let output = ignoring(&f, target, signal)
                .args([
                    "exec",
                    "demo",
                    "--provider",
                    target,
                    "--",
                    "sh",
                    "-c",
                    r#"kill -"$1" "$$" || exit 96; exit 37"#,
                    "sh",
                    signal,
                ])
                .output()?;
            assert_eq!(
                output.status.code(),
                Some(37),
                "{target} {signal}: {output:?}"
            );
        }
    }
    Ok(())
}

fn has_state(pid: Pid, prefix: char) -> Result<bool> {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.as_raw_nonzero().to_string()])
        .output()?;
    Ok(state.status.success()
        && String::from_utf8_lossy(&state.stdout)
            .trim()
            .starts_with(prefix))
}

fn stopped(pid: Pid) -> Result<bool> {
    if test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
        return Ok(true);
    }
    // Only the grandchild's new parent can reap it, possibly much later.
    has_state(pid, 'Z')
}

#[derive(Clone, Copy)]
enum Probe {
    Doctor,
    Image,
}

#[derive(Clone, Copy)]
enum Phase {
    Reading,
    AfterEof,
    Exited,
}

// Fixture::drop removes HOME even if PID publication fails. Keep it alive
// through the assertions so this backstop can't mask a missed group kill.
// The descendant must survive the leader's death in Phase::Exited.
const HOLD_PROBE: &str = r#"
(
    ticks=0
    while [ -d "$HOME" ] && [ "$ticks" -lt 120 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
) &
echo "$$ $!" > "$HOME/pids"
wait "$!"
"#;

#[test]
fn descendant_exits_without_pid_publication() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join("pids"))?;
    let mut leader = Command::new("/bin/sh")
        .args(["-c", HOLD_PROBE])
        .env("HOME", &f.0)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    // Wait for the failed redirection so we know the descendant was started.
    let mut error = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(leader.stderr.take().context("no stderr")?),
        &mut error,
    )?;
    drop(f);
    let start = Instant::now();
    let status = leader.wait()?;
    assert!(error.contains("pids"), "{error}");
    assert!(status.success(), "{status}");
    assert!(start.elapsed() < Duration::from_secs(3));
    Ok(())
}

fn start(probe: Probe, phase: Phase) -> Result<(Fixture, std::process::Child)> {
    let (f, mut command, executable) = match probe {
        Probe::Doctor => {
            let f = Fixture::new()?;
            let mut command = f.command("remote");
            command.args(["doctor", "--provider", "remote"]);
            (f, command, "ssh")
        }
        Probe::Image => {
            let f = compose_features::fixture()?;
            fs::remove_file(f.0.join("base-present"))?;
            fs::rename(f.0.join("custom podman"), f.0.join("feature-podman"))?;
            let mut command = f.command("local");
            command
                .current_dir(f.0.join("project"))
                .args(["up", "demo", "--provider", "local"]);
            (f, command, "custom podman")
        }
    };
    let mut body = String::from("#!/bin/sh\n");
    if matches!(probe, Probe::Image) {
        body.push_str(
            r#"if [ "$1 $2" != "image exists" ]; then exec "$HOME/feature-podman" "$@"; fi
"#,
        );
    }
    if !matches!(phase, Phase::Reading) {
        body.push_str("exec >/dev/null 2>&1\n");
    }
    body.push_str(HOLD_PROBE);
    script(&f.0.join(executable), &body)?;
    Ok((f, command.spawn()?))
}

fn wait_state(pid: Pid, state: char) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !has_state(pid, state)? {
        ensure!(Instant::now() < deadline, "{pid:?} never reached {state}");
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn control(cli: Pid, action: &str) -> Result<()> {
    let status = Command::new("kill")
        .args([action, &cli.as_raw_nonzero().to_string()])
        .status()?;
    ensure!(status.success(), "kill {action} failed: {status}");
    Ok(())
}

fn inherited_ignore(signal: Signal, name: &str) -> Result<bool> {
    #[cfg(target_os = "linux")]
    if let Ok(status) = fs::read_to_string("/proc/self/status")
        && let Some(hex) = status.lines().find_map(|line| line.strip_prefix("SigIgn:"))
        && let Ok(mask) = u64::from_str_radix(hex.trim(), 16)
    {
        return Ok(mask & (1 << (signal.as_raw() - 1)) != 0);
    }
    // A non-interactive shell cannot trap an inherited ignore. Signal only
    // the disposable shell, never the test runner.
    let output = Command::new("/bin/sh")
        .env_clear()
        .args([
            "-ec",
            r#"trap 'echo caught' "$1"; kill -s "$1" $$"#,
            "sh",
            name,
        ])
        .output()?;
    ensure!(output.status.success(), "check {signal:?}: {output:?}");
    Ok(output.stdout.is_empty())
}

#[test]
fn ignored_signals_skip_only_positive_interruption_cases() -> Result<()> {
    let output = Command::new("/bin/sh")
        .args(["-ec", r#"trap '' HUP INT TERM; exec "$@""#, "sh"])
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            "preflight::interrupt::local_image_presence_reaps_the_group_on_termination",
            "--nocapture",
        ])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let notes = String::from_utf8(output.stderr)?;
    for name in ["INT", "TERM", "HUP"] {
        assert!(
            notes.contains(&format!("runner ignores SIG{name}")),
            "{notes}"
        );
    }
    Ok(())
}

fn interrupt(probe: Probe, phase: Phase, signal: Signal, code: i32) -> Result<()> {
    let name = match signal {
        Signal::INT => "INT",
        Signal::TERM => "TERM",
        Signal::HUP => "HUP",
        _ => anyhow::bail!("unexpected interruption signal: {signal:?}"),
    };
    if inherited_ignore(signal, name)? {
        eprintln!("skipping interruption case: test runner ignores SIG{name}");
        return Ok(());
    }
    let (f, mut cli) = start(probe, phase)?;
    let pid = Pid::from_child(&cli);
    let mut group = None;
    let result = (|| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (leader, descendant) = loop {
            if let Ok(pids) = fs::read_to_string(f.0.join("pids"))
                && let Some((leader, descendant)) = pids.trim().split_once(' ')
            {
                break (
                    Pid::from_raw(leader.parse()?).context("missing probe PID")?,
                    Pid::from_raw(descendant.parse()?).context("missing descendant PID")?,
                );
            }
            ensure!(Instant::now() < deadline, "probe never started");
            thread::sleep(Duration::from_millis(10));
        };
        ensure!(getpgid(Some(leader))? == leader, "probe not isolated");
        group = Some(leader);
        ensure!(
            getpgid(Some(descendant))? == leader,
            "unexpected descendant group"
        );
        if matches!(phase, Phase::Exited) {
            // Freeze collection, leave only the leader as a zombie, then
            // queue termination before the CLI can reap it. Neither descendant
            // pipe can keep the CLI in its read loop.
            control(pid, "-STOP")?;
            wait_state(pid, 'T')?;
            kill_process(leader, Signal::KILL)?;
            wait_state(leader, 'Z')?;
            ensure!(!stopped(descendant)?, "descendant exited too soon");
            kill_process(pid, signal)?;
            control(pid, "-CONT")?;
        } else {
            kill_process(pid, signal)?;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let status = cli.try_wait()?;
            let gone = test_kill_process(leader) == Err(rustix::io::Errno::SRCH);
            let dead = stopped(descendant)?;
            if let Some(status) = status
                && gone
                && dead
            {
                ensure!(status.code() == Some(code), "{signal:?}: {status}");
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "{signal:?}: {status:?}, leader reaped: {gone}, descendant stopped: {dead}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    })();
    if result.is_err() {
        if let Some(group) = group {
            let _ = kill_process_group(group, Signal::KILL);
        }
        let _ = cli.kill();
        let _ = cli.wait();
    }
    result
}

#[test]
fn sigint_reaps_isolated_probe_and_stops_descendant() -> Result<()> {
    interrupt(Probe::Doctor, Phase::Reading, Signal::INT, 130)
}

#[test]
fn sigterm_reaps_isolated_probe_and_stops_descendant() -> Result<()> {
    interrupt(Probe::Doctor, Phase::Reading, Signal::TERM, 143)
}

#[test]
fn sighup_reaps_isolated_probe_and_stops_descendant() -> Result<()> {
    interrupt(Probe::Doctor, Phase::Reading, Signal::HUP, 129)
}

#[test]
fn termination_at_completion_stops_descendants_of_exited_leaders() -> Result<()> {
    for probe in [Probe::Doctor, Probe::Image] {
        interrupt(probe, Phase::Exited, Signal::TERM, 143)?;
    }
    Ok(())
}

#[test]
fn interruption_after_both_pipes_close_reaps_a_running_leader() -> Result<()> {
    interrupt(Probe::Doctor, Phase::AfterEof, Signal::INT, 130)
}

#[test]
fn local_image_presence_reaps_the_group_on_termination() -> Result<()> {
    for (signal, code) in [(Signal::INT, 130), (Signal::TERM, 143), (Signal::HUP, 129)] {
        interrupt(Probe::Image, Phase::AfterEof, signal, code)?;
    }
    Ok(())
}
