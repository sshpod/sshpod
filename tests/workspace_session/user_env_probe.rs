//! Verify `userEnvProbe` for hooks and sessions without Podman.
//!
//! The fixture runtimes answer the probe from `$HOME/user-env-probe` and
//! count every probe in `$HOME/user-env-probes`. The lifecycle runtime gives
//! every `podman exec` the workspace markers sshpod set when it created the
//! container, as a container's own environment would.

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Fixture, fixture_git, script};

const LIFECYCLE: &str = include_str!("../fixtures/podman-lifecycle.sh");
const REBUILD: &str = include_str!("../fixtures/podman-rebuild.sh");
const CANARY: &str = "canary-48-token";

const PROFILE: &str = r"printf 'profile chatter canary-48-token\n'
printf 'SSHPOD_USER_ENV_BEGIN\000PATH=/opt/probe/bin:/usr/bin:/bin\000PROBED=from-profile\000OVERRIDDEN=probe\000REMOVED=probe\000SSHPOD=probe\000SSHPOD_WORKSPACE_ID=probe\000REMOTE_CONTAINERS=false\000PWD=/home/dev\000MULTI=a\nb\000SECRET=canary-48-token\000SSHPOD_USER_ENV_END\000'
printf 'stderr canary-48-token\n' >&2
";

const FAILING: &str = "exit 3\n";

const REPORT: &str = r#"printf '%s|%s|%s|%s|%s|%s\n' "$PATH" "${PROBED-unset}" "${OVERRIDDEN-unset}" "${REMOVED-unset}" "${SSHPOD-unset}" "${MULTI-unset}""#;

const MARKERS: &str = r#"printf '%s|%s|%s|%s\n' "${SSHPOD-unset}" "${SSHPOD_WORKSPACE_ID-unset}" "${SSHPOD_WORKSPACE_UID-unset}" "${REMOTE_CONTAINERS-unset}" >> "$HOME/markers""#;

const CONTINUING: &str = "; continuing without the probed environment";

fn fixture(runtime: &str, project: &Value) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    script(&f.0.join("custom podman"), runtime)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(project)?,
    )?;
    Ok(f)
}

fn command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut cli = f.command(provider);
    cli.args([action, "demo", "--provider", provider]);
    cli
}

fn success(command: &mut Command) -> Result<Output> {
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

/// Run `command` while another thread writes `input` to its stdin, so a
/// command that echoes its input cannot block on a full pipe.
fn with_input(command: &mut Command, input: Vec<u8>) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("stdin")?;
    let writer = thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output()?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("the stdin writer panicked"))??;
    Ok(output)
}

fn probes(f: &Fixture) -> usize {
    fs::read_to_string(f.0.join("user-env-probes")).map_or(0, |probes| probes.lines().count())
}

fn hook_lines(f: &Fixture) -> Result<String> {
    Ok(fs::read_to_string(f.0.join("hook-env"))?)
}

/// `project` with `userEnvProbe` set to `mode`, or left unset.
fn with_mode(mut project: Value, mode: Option<&str>) -> Value {
    if let (Some(mode), Some(object)) = (mode, project.as_object_mut()) {
        object.insert("userEnvProbe".to_owned(), json!(mode));
    }
    project
}

fn report_to(file: &str) -> String {
    format!("{REPORT} >> \"$HOME/{file}\"")
}

/// The report of a hook that ran without probe values.
fn unprobed(f: &Fixture) -> String {
    format!(
        "{}|unset|unset|unset|true|unset\n",
        super::provider_fixture::path(f)
    )
}

/// A fake profile whose probe reports `PROBED`.
fn probed(value: &str) -> String {
    format!(
        r"printf 'SSHPOD_USER_ENV_BEGIN\000PROBED={value}\000SSHPOD_USER_ENV_END\000'
"
    )
}

fn pending_hook(f: &Fixture) -> Result<bool> {
    Ok(fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("pendingHook"))
}

/// Fail if sshpod left the canary in any file it wrote. The fixture runtime's
/// own record of the private file it read and the fake profile are excluded.
fn assert_no_canary_on_disk(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "exec-env" | "user-env-probe") {
            continue;
        }
        if path.is_dir() {
            assert_no_canary_on_disk(&path)?;
        } else if let Ok(contents) = fs::read(&path) {
            ensure!(
                !String::from_utf8_lossy(&contents).contains(CANARY),
                "canary written to {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn assert_no_canary(output: &Output) {
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains(CANARY));
    }
}

#[test]
fn probed_values_reach_hooks_and_local_sessions_below_remote_env_and_session_overrides()
-> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image": "alpine",
                "remoteEnv": {
                    "OVERRIDDEN": "remote",
                    "REMOVED": null,
                    "SSHPOD": "spoof",
                    "REMOTE_CONTAINERS": "spoof",
                },
                "onCreateCommand": report_to("hook-env"),
                "updateContentCommand": MARKERS,
                "postCreateCommand": report_to("hook-env"),
                "postStartCommand": report_to("hook-env"),
            }),
        )?;
        fs::write(f.0.join("user-env-probe"), PROFILE)?;
        let up = success(command(&f, provider, "up").env("SSHPOD_LOG_LEVEL", "debug"))?;
        assert_no_canary(&up);
        let stderr = String::from_utf8_lossy(&up.stderr);
        assert!(
            stderr.contains(r#"userEnvProbe variables not applied: "MULTI" (line break)"#),
            "{stderr}"
        );
        assert!(
            stderr.contains("SSHPOD is set by sshpod; the session setting is ignored"),
            "{stderr}"
        );
        assert_eq!(probes(&f), 1, "{provider}");
        assert_eq!(
            hook_lines(&f)?,
            "/opt/probe/bin:/usr/bin:/bin|from-profile|remote|unset|true|unset\n".repeat(3),
            "{provider}"
        );
        // The markers keep the container's real, non-empty values against
        // both the probe and remoteEnv.
        let markers = fs::read_to_string(f.0.join("markers"))?;
        let fields = markers.trim_end().split('|').collect::<Vec<_>>();
        assert_eq!(fields.len(), 4, "{markers}");
        assert_eq!(fields.first(), Some(&"true"), "{markers}");
        assert_eq!(fields.get(1), Some(&"demo"), "{markers}");
        assert!(
            fields
                .get(2)
                .is_some_and(|uid| !uid.is_empty() && !matches!(*uid, "unset" | "probe")),
            "{markers}"
        );
        assert_eq!(fields.get(3), Some(&"true"), "{markers}");
        let args = fs::read_to_string(f.0.join("user-env-probe-args"))?;
        assert!(
            args.contains("\nsshpod-user-env-probe\n-l\n-i\n-c\n"),
            "{args}"
        );
        assert!(!args.contains("--env"), "{args}");
        assert!(!fs::read_to_string(f.0.join("exec-args"))?.contains(CANARY));

        let env_file = f.0.join("session.env");
        fs::write(&env_file, "PROBED=file\nOVERRIDDEN=file\n")?;
        let session = success(
            command(&f, provider, "exec")
                .arg("--env-file")
                .arg(&env_file)
                .args(["--env", "OVERRIDDEN=session", "--", "/bin/sh", "-c", REPORT]),
        )?;
        assert_no_canary(&session);
        assert!(!fs::read_to_string(f.0.join("exec-args"))?.contains(CANARY));
        if provider == "local" {
            assert_eq!(
                String::from_utf8(session.stdout)?,
                "/opt/probe/bin:/usr/bin:/bin|file|session|unset|true|unset\n"
            );
            assert_eq!(probes(&f), 2);
        } else {
            // SSH exec neither probes nor applies probe values, and the
            // default mode does not warn about it.
            assert_eq!(
                String::from_utf8(session.stdout)?,
                format!(
                    "{}|file|session|unset|true|unset\n",
                    super::provider_fixture::path(&f)
                )
            );
            assert_eq!(probes(&f), 1);
            assert!(!String::from_utf8_lossy(&session.stderr).contains("userEnvProbe"));
        }
        assert_no_canary_on_disk(&f.0)?;
    }
    Ok(())
}

#[test]
fn remote_path_extends_the_inspected_container_path_in_exec_and_ssh() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image":"alpine",
                "remoteEnv":{"PATH":"${containerEnv:PATH}:/extra/bin"}
            }),
        )?;
        fs::write(
            f.0.join("container-env.json"),
            r#"["OTHER_PATH=/wrong","PATH=/base/bin:/usr/bin:/bin"]"#,
        )?;
        // Explicit remoteEnv wins even when the probe returns another PATH.
        fs::write(f.0.join("user-env-probe"), PROFILE)?;
        success(&mut command(&f, provider, "up"))?;
        let exec =
            success(command(&f, provider, "exec").args(["--", "/bin/sh", "-c", "echo \"$PATH\""]))?;
        let ssh = with_input(
            &mut command(&f, provider, "ssh"),
            b"echo \"$PATH\"\n".to_vec(),
        )?;
        for output in [exec, ssh] {
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                output.stdout, b"/base/bin:/usr/bin:/bin:/extra/bin\n",
                "{provider}"
            );
        }
    }
    Ok(())
}

#[test]
fn profile_only_command_runs_in_local_exec_and_both_ssh_shells() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image":"alpine","remoteUser":"dev","updateRemoteUserUID":false,
                "userEnvProbe":"loginInteractiveShell"
            }),
        )?;
        let bin = f.0.join("profile-bin");
        fs::create_dir(&bin)?;
        script(
            &bin.join("profile-only"),
            "#!/bin/sh\necho \"found by $FIXTURE_USER\"\n",
        )?;
        fs::write(
            f.0.join("session-login"),
            "export PATH=\"$HOME/profile-bin:$PATH\"\n",
        )?;
        fs::write(
            f.0.join("user-env-probe"),
            r#". "$HOME/session-login"
printf 'SSHPOD_USER_ENV_BEGIN\000PATH=%s\000SSHPOD_USER_ENV_END\000' "$PATH"
"#,
        )?;
        success(&mut command(&f, provider, "up"))?;
        let exec = command(&f, provider, "exec")
            .args(["--", "profile-only"])
            .output()?;
        if provider == "local" {
            ensure!(
                exec.status.success(),
                "{}",
                String::from_utf8_lossy(&exec.stderr)
            );
            assert_eq!(exec.stdout, b"found by dev\n");
        } else {
            // Direct exec on an SSH provider deliberately skips the probe.
            assert_eq!(exec.status.code(), Some(127));
            assert_eq!(probes(&f), 0);
        }
        let shell = with_input(
            &mut command(&f, provider, "ssh"),
            b"profile-only\n".to_vec(),
        )?;
        ensure!(
            shell.status.success(),
            "{}",
            String::from_utf8_lossy(&shell.stderr)
        );
        assert_eq!(shell.stdout, b"found by dev\n", "{provider}");
    }
    Ok(())
}

#[test]
fn ssh_start_shares_one_probe_and_starts_the_ssh_shell_in_the_probe_mode() -> Result<()> {
    for (provider, shell_tail) in [("local", "\nsh\n"), ("remote", "\nsh\n-l\n-i\n")] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image": "alpine",
                "postStartCommand": report_to("hook-env"),
                "postAttachCommand": report_to("hook-env"),
            }),
        )?;
        fs::write(f.0.join("user-env-probe"), PROFILE)?;
        let start = success(command(&f, provider, "ssh").arg("--start"))?;
        assert_no_canary(&start);
        assert_eq!(probes(&f), 1, "{provider}");
        assert_eq!(
            hook_lines(&f)?,
            "/opt/probe/bin:/usr/bin:/bin|from-profile|probe|probe|true|unset\n".repeat(2),
            "{provider}"
        );
        let session = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(session.ends_with(shell_tail), "{provider}: {session}");
        assert!(!session.contains(CANARY));
        assert_no_canary_on_disk(&f.0)?;
    }
    Ok(())
}

#[test]
fn an_explicit_probe_failure_fails_without_output_and_keeps_hooks_pending() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({
            "image": "alpine",
            "userEnvProbe": "loginShell",
            "postCreateCommand": "echo ran >> \"$HOME/trace\"",
        }),
    )?;
    fs::write(
        f.0.join("user-env-probe"),
        "printf 'SSHPOD_USER_ENV_BEGIN\\000SECRET=canary-48-token\\000'\necho canary-48-token >&2\nexit 3\n",
    )?;
    let failed = command(&f, "local", "up").output()?;
    assert!(!failed.status.success());
    assert_no_canary(&failed);
    let stderr = String::from_utf8(failed.stderr)?;
    assert!(
        stderr.contains(r#"userEnvProbe loginShell failed for workspace "demo" on provider "local": the shell exited unsuccessfully"#),
        "{stderr}"
    );
    assert!(stderr.contains("fix shell startup or set userEnvProbe to none"));
    assert!(!f.0.join("trace").exists());
    let settings = f.0.join("sshpod/config.yaml");
    assert!(fs::read_to_string(&settings)?.contains("pendingHook: postCreate"));
    assert!(
        fs::read_to_string(f.0.join("user-env-probe-args"))?
            .contains("\nsshpod-user-env-probe\n-l\n-c\n"),
        "loginShell requests only a login shell"
    );
    assert_no_canary_on_disk(&f.0)?;

    fs::remove_file(f.0.join("user-env-probe"))?;
    success(&mut command(&f, "local", "up"))?;
    assert_eq!(fs::read_to_string(f.0.join("trace"))?, "ran\n");
    assert!(!fs::read_to_string(&settings)?.contains("pendingHook"));
    Ok(())
}

#[test]
fn a_default_probe_failure_warns_once_and_runs_hooks_with_todays_environment() -> Result<()> {
    for (profile, reason) in [
        (
            "printf 'This account is currently not available. canary-48-token\\n'\nexit 1\n",
            "the shell exited unsuccessfully",
        ),
        (
            "echo 'env: canary-48-token: not found' >&2\nexit 127\n",
            "the login shell or env -0 could not be run",
        ),
        (
            "printf 'SSHPOD_USER_ENV_BEGIN\\000SECRET=canary-48-token\\000'\n",
            "its output ended before the environment was complete",
        ),
        (
            "yes canary-48-token | head -c 1100000\n",
            "its output exceeded 1 MiB",
        ),
        (
            "echo canary-48-token\nexec sleep 30\n",
            "timed out after 1 seconds",
        ),
    ] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image": "alpine",
                "onCreateCommand": report_to("hook-env"),
                "postCreateCommand": report_to("hook-env"),
                "postStartCommand": report_to("hook-env"),
            }),
        )?;
        fs::write(f.0.join("user-env-probe"), profile)?;
        let up = success(
            command(&f, "local", "up").env("SSHPOD_TEST_SHORT_USER_ENV_PROBE_TIMEOUT", "1"),
        )?;
        assert_no_canary(&up);
        let stderr = String::from_utf8(up.stderr)?;
        let failure = format!(
            r#"userEnvProbe loginInteractiveShell (default) failed for workspace "demo" on provider "local": {reason}"#
        );
        assert_eq!(stderr.matches(&failure).count(), 1, "{stderr}");
        assert_eq!(
            stderr
                .matches("; continuing without the probed environment; set userEnvProbe explicitly to enforce it or to none to skip it\n")
                .count(),
            1,
            "{stderr}"
        );
        assert_eq!(hook_lines(&f)?, unprobed(&f).repeat(3));
        assert_eq!(probes(&f), 1);
        assert_no_canary_on_disk(&f.0)?;
    }
    Ok(())
}

#[test]
fn ssh_exec_skips_the_probe_and_reports_it_only_at_debug_level() -> Result<()> {
    const REPLY: &str = r#"printf '%s|' "$@"; cat; exit 7"#;
    const WARNING: &str = "userEnvProbe interactiveShell is not applied to sshpod exec on SSH providers; hooks and interactive sessions use it";
    let input = "input line\n".repeat(2000);
    for mode in [Some("interactiveShell"), None, Some("none")] {
        let project = with_mode(
            json!({"image": "alpine", "postCreateCommand": "true"}),
            mode,
        );
        let f = fixture(LIFECYCLE, &project)?;
        success(&mut command(&f, "remote", "up"))?;
        let before = probes(&f);
        // A probe would now fail; the command must not depend on one.
        fs::write(f.0.join("user-env-probe"), FAILING)?;
        let output = with_input(
            command(&f, "remote", "exec").args([
                "--",
                "/bin/sh",
                "-c",
                REPLY,
                "sh",
                "one",
                "two words",
                "$HOME",
            ]),
            input.clone().into_bytes(),
        )?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(7), "{mode:?}: {stderr}");
        assert_eq!(
            String::from_utf8(output.stdout.clone())?,
            format!("one|two words|$HOME|{input}"),
            "{mode:?}"
        );
        assert_eq!(probes(&f), before, "{mode:?}");
        assert!(!stderr.contains("userEnvProbe"), "{mode:?}: {stderr}");
        let args = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(
            args.ends_with(&format!(
                "\n/bin/sh\n-c\n{REPLY}\nsh\none\ntwo words\n$HOME\n"
            )),
            "{args}"
        );
        assert!(!args.contains("exec \"$@\""), "{args}");
        if mode == Some("interactiveShell") {
            let debug = success(
                command(&f, "remote", "exec")
                    .env("SSHPOD_LOG_LEVEL", "debug")
                    .args(["--", "true"]),
            )?;
            assert_eq!(
                String::from_utf8_lossy(&debug.stderr)
                    .matches(WARNING)
                    .count(),
                1
            );
        }
    }
    Ok(())
}

#[test]
fn an_explicit_probe_failure_stops_local_exec_before_the_command_starts() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image": "alpine", "userEnvProbe": "loginShell"}),
    )?;
    success(&mut command(&f, "local", "up"))?;
    fs::write(
        f.0.join("user-env-probe"),
        "printf 'SSHPOD_USER_ENV_BEGIN\\000SECRET=canary-48-token\\000'\necho canary-48-token >&2\nexit 3\n",
    )?;
    let failed = command(&f, "local", "exec")
        .args(["--", "/bin/sh", "-c", "echo ran >> \"$HOME/trace\""])
        .output()?;
    assert!(!failed.status.success());
    assert_no_canary(&failed);
    let stderr = String::from_utf8(failed.stderr)?;
    assert!(
        stderr.contains(r#"userEnvProbe loginShell failed for workspace "demo" on provider "local": the shell exited unsuccessfully"#),
        "{stderr}"
    );
    assert_eq!(failed.stdout, [] as [u8; 0]);
    assert!(!f.0.join("trace").exists());
    assert_no_canary_on_disk(&f.0)?;
    Ok(())
}

#[test]
fn a_failed_default_probe_starts_the_ssh_shell_as_before_probing() -> Result<()> {
    // The probe for postAttachCommand fails or hangs, or the startup probe
    // of `ssh --start` failed and the session has no postAttachCommand.
    for (profile, start) in [
        (FAILING, false),
        ("exec sleep 30\n", false),
        (FAILING, true),
    ] {
        let hook = if start {
            "postStartCommand"
        } else {
            "postAttachCommand"
        };
        let f = fixture(
            LIFECYCLE,
            &json!({"image": "alpine", hook: report_to("hook-env")}),
        )?;
        if !start {
            success(&mut command(&f, "remote", "up"))?;
        }
        fs::write(f.0.join("user-env-probe"), profile)?;
        let mut ssh = command(&f, "remote", "ssh");
        if start {
            ssh.arg("--start");
        }
        let output = success(ssh.env("SSHPOD_TEST_SHORT_USER_ENV_PROBE_TIMEOUT", "1"))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.matches(CONTINUING).count(), 1, "{stderr}");
        assert_eq!(hook_lines(&f)?, unprobed(&f), "{hook}");
        let session = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(session.ends_with("\nsh\n"), "{profile:?} {hook}: {session}");
        assert_eq!(probes(&f), 1, "{hook}");
    }

    // An explicit mode still fails before attaching.
    let f = fixture(
        LIFECYCLE,
        &json!({
            "image": "alpine",
            "userEnvProbe": "loginShell",
            "postAttachCommand": report_to("hook-env"),
        }),
    )?;
    success(&mut command(&f, "remote", "up"))?;
    fs::write(f.0.join("user-env-probe"), FAILING)?;
    let failed = command(&f, "remote", "ssh").output()?;
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("userEnvProbe loginShell failed"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(!f.0.join("hook-env").exists());
    Ok(())
}

#[test]
fn probes_never_read_the_users_stdin() -> Result<()> {
    // A probe that inherited stdin would consume it here.
    let reading = format!("cat > /dev/null\n{PROFILE}");

    // Local exec probes before the command starts.
    let f = fixture(LIFECYCLE, &json!({"image": "alpine"}))?;
    success(&mut command(&f, "local", "up"))?;
    fs::write(f.0.join("user-env-probe"), &reading)?;
    let input = "payload line\n".repeat(4000);
    let output = with_input(
        command(&f, "local", "exec").args(["--", "/bin/sh", "-c", "cat"]),
        input.clone().into_bytes(),
    )?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout)?, input);
    assert_eq!(probes(&f), 1);

    // An SSH session probes over SSH for postAttachCommand before its shell
    // reads the script on stdin.
    let f = fixture(
        LIFECYCLE,
        &json!({"image": "alpine", "postAttachCommand": "true"}),
    )?;
    success(&mut command(&f, "remote", "up"))?;
    fs::write(f.0.join("user-env-probe"), &reading)?;
    let shell_script = format!("echo first\n{}echo last\n", ": padding\n".repeat(4000));
    let output = with_input(&mut command(&f, "remote", "ssh"), shell_script.into_bytes())?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout)?, "first\nlast\n");
    assert_eq!(probes(&f), 1);
    Ok(())
}

#[test]
fn empty_parallel_hooks_launch_nothing_and_never_probe() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image": "alpine",
                "userEnvProbe": "loginShell",
                "onCreateCommand": {},
                "postCreateCommand": {},
                "postStartCommand": {},
                "postAttachCommand": {},
            }),
        )?;
        fs::write(f.0.join("user-env-probe"), FAILING)?;
        success(&mut command(&f, provider, "up"))?;
        assert!(!pending_hook(&f)?, "{provider}");
        assert_eq!(probes(&f), 0, "{provider}");
    }
    // An SSH session probes for a postAttachCommand only when it launches one.
    let f = fixture(
        LIFECYCLE,
        &json!({"image": "alpine", "userEnvProbe": "loginShell", "postAttachCommand": {}}),
    )?;
    success(&mut command(&f, "remote", "up"))?;
    fs::write(f.0.join("user-env-probe"), FAILING)?;
    success(&mut command(&f, "remote", "ssh"))?;
    assert_eq!(probes(&f), 0);
    Ok(())
}

#[test]
fn a_snapshot_too_large_for_ssh_transport_follows_the_probe_policy() -> Result<()> {
    // 31 values of 32,000 bytes fit the 1 MiB capture; with three such
    // remoteEnv values the hook's private environment no longer fits the
    // 1 MiB an SSH provider accepts, while remoteEnv alone does.
    let profile = r#"value=$(head -c 32000 /dev/zero | tr '\0' x)
printf 'SSHPOD_USER_ENV_BEGIN\000'
i=0
while [ "$i" -lt 31 ]; do printf 'BIG%s=%s\000' "$i" "$value"; i=$((i + 1)); done
printf 'SSHPOD_USER_ENV_END\000'
"#;
    let remote = "y".repeat(32_000);
    let hook = r#"printf '%s|%s\n' "${R1:+remote}" "${BIG0:+probe}" >> "$HOME/hook-env""#;
    for explicit in [false, true] {
        let project = with_mode(
            json!({
                "image": "alpine",
                "remoteEnv": {"R1": remote, "R2": remote, "R3": remote},
                "postCreateCommand": hook,
                "postStartCommand": hook,
                "postAttachCommand": hook,
            }),
            explicit.then_some("loginInteractiveShell"),
        );
        let f = fixture(LIFECYCLE, &project)?;
        fs::write(f.0.join("user-env-probe"), profile)?;
        let up = command(&f, "remote", "ssh").arg("--start").output()?;
        let stderr = String::from_utf8(up.stderr)?;
        assert!(
            stderr.contains("its variables would make the private environment of postCreateCommand larger than the 1 MiB an SSH provider accepts"),
            "{stderr}"
        );
        assert!(!stderr.contains("shorten remoteEnv"), "{stderr}");
        assert_eq!(up.status.success(), !explicit, "{stderr}");
        assert_eq!(pending_hook(&f)?, explicit, "{stderr}");
        if explicit {
            assert!(
                stderr.contains("; export less from shell startup or set userEnvProbe to none"),
                "{stderr}"
            );
            assert!(!f.0.join("hook-env").exists());
        } else {
            assert_eq!(stderr.matches(CONTINUING).count(), 1, "{stderr}");
            assert_eq!(hook_lines(&f)?, "remote|\n".repeat(3));
            let session = fs::read_to_string(f.0.join("exec-args"))?;
            assert!(session.ends_with("\nsh\n"), "{session}");
            assert_eq!(probes(&f), 1);
        }
    }
    Ok(())
}

/// A workspace on `provider` whose dotfiles installer replaces the probe
/// answer `old` with `new`.
fn dotfiles_fixture(provider: &str, project: &Value, old: &str, new: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    if provider == "remote" {
        f.configure_linux_ssh()?;
        // The installer resolves its checkout with a plain realpath.
        script(
            &f.0.join("realpath"),
            r#"#!/bin/sh
if [ "$#" -eq 3 ] && [ "$1" = -m ] && [ "$2" = -- ]; then printf '%s\n' "$3"; exit; fi
PATH=/usr/bin:/bin exec realpath "$@"
"#,
        )?;
    } else {
        f.configure_linux_move()?;
    }
    script(&f.0.join("custom podman"), LIFECYCLE)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(project)?,
    )?;
    fs::write(f.0.join("user-env-probe"), old)?;
    fs::write(f.0.join("new-profile"), new)?;
    let repo = f.0.join("personal");
    fs::create_dir(&repo)?;
    fixture_git(&repo, &["init", "-q"])?;
    fs::write(
        repo.join("bootstrap.sh"),
        "cp \"$HOME/new-profile\" \"$HOME/user-env-probe\"\n",
    )?;
    fixture_git(&repo, &["add", "bootstrap.sh"])?;
    fixture_git(
        &repo,
        &["commit", "--no-gpg-sign", "-qm", "Add personal setup"],
    )?;
    let settings = f.0.join("sshpod/config.yaml");
    let target = format!("      {provider}:\n        source:");
    let body = fs::read_to_string(&settings)?.replacen(
        &target,
        &format!("      {provider}:\n        dotfiles:\n          repository: https://example.invalid/personal.git\n          script: bootstrap.sh\n        source:"),
        1,
    );
    ensure!(
        body.contains("dotfiles:"),
        "no {provider} target in the settings"
    );
    fs::write(&settings, body)?;
    Ok(f)
}

fn start_with_dotfiles(f: &Fixture, provider: &str) -> Command {
    let mut start = command(f, provider, "ssh");
    start
        .arg("--start")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("personal").display()),
        )
        .env("GIT_CONFIG_VALUE_0", "https://example.invalid/personal.git");
    start
}

#[test]
fn hooks_after_the_dotfiles_installer_see_the_profile_it_rewrote() -> Result<()> {
    let f = dotfiles_fixture(
        "local",
        &json!({
            "image": "alpine",
            "postCreateCommand": "printf 'create %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
            "postStartCommand": "printf 'start %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
            "postAttachCommand": "printf 'attach %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
        }),
        &probed("old"),
        &probed("new"),
    )?;
    let start = start_with_dotfiles(&f, "local").output()?;
    ensure!(
        start.status.success(),
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    assert_eq!(
        fs::read_to_string(f.0.join("hook-env"))?,
        "create old\nstart new\nattach new\n"
    );
    assert_eq!(probes(&f), 2);
    Ok(())
}

#[test]
fn an_explicit_probe_failure_after_dotfiles_keeps_post_start_pending() -> Result<()> {
    let f = dotfiles_fixture(
        "local",
        &json!({
            "image": "alpine",
            "userEnvProbe": "loginShell",
            "postCreateCommand": "printf 'create %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
            "postStartCommand": "printf 'start %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
        }),
        &probed("old"),
        FAILING,
    )?;
    let failed = start_with_dotfiles(&f, "local").output()?;
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    assert!(
        stderr.contains("userEnvProbe loginShell failed"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(f.0.join("hook-env"))?, "create old\n");
    assert!(
        fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("pendingHook: postStart"),
        "{stderr}"
    );
    assert_eq!(probes(&f), 2);
    Ok(())
}

#[test]
fn a_default_probe_failure_before_dotfiles_holds_until_a_later_probe_succeeds() -> Result<()> {
    const HANGING: &str = "exec sleep 30\n";
    let recovered = probed("new");
    // The installer keeps the hanging profile and no later hook probes, or
    // it repairs the profile and postStartCommand probes it again.
    for (new, hook_env, shell_tail) in [
        (HANGING, None, "\nsh\n"),
        (recovered.as_str(), Some("start new\n"), "\nsh\n-l\n-i\n"),
    ] {
        let project = if hook_env.is_some() {
            json!({
                "image": "alpine",
                "postStartCommand": "printf 'start %s\\n' \"$PROBED\" >> \"$HOME/hook-env\"",
            })
        } else {
            json!({"image": "alpine"})
        };
        let f = dotfiles_fixture("remote", &project, HANGING, new)?;
        let start = start_with_dotfiles(&f, "remote")
            .env("SSHPOD_TEST_SHORT_USER_ENV_PROBE_TIMEOUT", "1")
            .output()?;
        let stderr = String::from_utf8_lossy(&start.stderr);
        ensure!(start.status.success(), "{stderr}");
        assert_eq!(stderr.matches(CONTINUING).count(), 1, "{stderr}");
        assert_eq!(
            fs::read_to_string(f.0.join("hook-env")).ok().as_deref(),
            hook_env
        );
        let session = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(session.ends_with(shell_tail), "{session}");
        assert_eq!(probes(&f), if hook_env.is_some() { 2 } else { 1 });
    }
    Ok(())
}

#[test]
fn an_ssh_disconnect_fails_an_explicit_probe_and_warns_for_the_default() -> Result<()> {
    for explicit in [true, false] {
        let project = if explicit {
            json!({
                "image": "alpine",
                "userEnvProbe": "loginInteractiveShell",
                "postCreateCommand": "echo ran >> \"$HOME/trace\"",
            })
        } else {
            json!({
                "image": "alpine",
                "postCreateCommand": "echo ran >> \"$HOME/trace\"",
            })
        };
        let f = fixture(LIFECYCLE, &project)?;
        // OpenSSH exits 255 when the connection drops.
        fs::write(f.0.join("user-env-probe"), "exit 255\n")?;
        let up = command(&f, "remote", "up").output()?;
        let stderr = String::from_utf8(up.stderr)?;
        assert!(
            stderr.contains("on provider \"remote\": the provider connection failed"),
            "{stderr}"
        );
        assert_eq!(up.status.success(), !explicit, "{stderr}");
        assert_eq!(f.0.join("trace").exists(), !explicit, "{stderr}");
        assert_eq!(pending_hook(&f)?, explicit, "{stderr}");
        if !explicit {
            assert_eq!(stderr.matches(CONTINUING).count(), 1, "{stderr}");
        }
    }
    Ok(())
}

#[test]
fn none_and_diagnostic_commands_never_probe() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image": "alpine", "initializeCommand": "true"}),
    )?;
    script(&f.0.join("socat"), "#!/bin/sh\nprintf relayed\n")?;
    success(&mut command(&f, "local", "up"))?;
    success(&mut command(&f, "local", "status"))?;
    success(&mut command(&f, "local", "down"))?;
    success(&mut command(&f, "local", "up"))?;
    success(
        f.command("local")
            .current_dir(f.0.join("project"))
            .arg("check"),
    )?;
    // Diagnostics may report fixture shortcomings; they must not probe.
    f.command("local")
        .args(["doctor", "--provider", "local"])
        .output()?;
    let relay = success(
        command(&f, "local", "ssh-proxy")
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"bridge"}"#)
            .args(["--port", "22"]),
    )?;
    assert_eq!(relay.stdout, b"relayed");
    success(&mut command(&f, "local", "delete"))?;
    assert_eq!(probes(&f), 0);

    let f = fixture(
        LIFECYCLE,
        &json!({"image": "alpine", "userEnvProbe": "none", "postCreateCommand": "true"}),
    )?;
    fs::write(f.0.join("user-env-probe"), PROFILE)?;
    success(&mut command(&f, "local", "up"))?;
    success(command(&f, "local", "exec").args(["--", "true"]))?;
    success(&mut command(&f, "local", "ssh"))?;
    assert_eq!(probes(&f), 0);
    Ok(())
}

#[test]
fn compose_and_rebuild_hooks_probe_once_per_operation() -> Result<()> {
    let f = super::compose::fixture()?;
    let up = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    assert_eq!(probes(&f), 1);
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "create\nstart\n"
    );

    let f = fixture(
        REBUILD,
        &json!({"image": "base", "postCreateCommand": ["true"], "postStartCommand": ["true"]}),
    )?;
    success(&mut command(&f, "local", "up"))?;
    assert_eq!(probes(&f), 1);
    success(&mut command(&f, "local", "rebuild"))?;
    assert_eq!(probes(&f), 2);
    Ok(())
}
