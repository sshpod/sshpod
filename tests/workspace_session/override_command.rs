//! `overrideCommand: false` through the CLI with fake Podman runtimes.

use std::{fs, path::Path, process::Output};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{Fixture, ID, script};

const LIFECYCLE: &str = include_str!("../fixtures/podman-lifecycle.sh");
const REBUILD: &str = include_str!("../fixtures/podman-rebuild.sh");
/// Printed only by the fake `podman logs`, standing in for a secret that a
/// failed entrypoint wrote to its output.
const SENTINEL: &str = "sentinel-secret-5f2e";

fn fixture(podman: &str, config: &Value) -> Result<Fixture> {
    let f = Fixture::new()?;
    script(&f.0.join("custom podman"), podman)?;
    configure(&f, config)?;
    Ok(f)
}

fn configure(f: &Fixture, config: &Value) -> Result<()> {
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(config)?,
    )?;
    Ok(())
}

fn run(f: &Fixture, provider: &str, action: &str, environment: &[(&str, &str)]) -> Result<Output> {
    Ok(f.command(provider)
        .env("SECRET_SENTINEL", SENTINEL)
        .envs(environment.iter().copied())
        .args([action, "demo", "--provider", provider])
        .output()?)
}

/// Both streams of a command, which must never contain the sentinel.
fn text(output: &Output) -> Result<String> {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(!text.contains(SENTINEL), "container output leaked: {text}");
    Ok(text)
}

fn success(output: &Output) -> Result<String> {
    let text = text(output)?;
    ensure!(output.status.success(), "{text}");
    Ok(text)
}

fn failure(output: &Output) -> Result<String> {
    let text = text(output)?;
    ensure!(!output.status.success(), "expected a failure: {text}");
    Ok(text)
}

fn lines(path: &Path) -> Result<usize> {
    Ok(fs::read_to_string(path)?.lines().count())
}

fn pending_hook(f: &Fixture) -> Result<Option<String>> {
    Ok(fs::read_to_string(f.0.join("sshpod/config.yaml"))?
        .lines()
        .find_map(|line| line.trim().strip_prefix("pendingHook: ").map(str::to_owned)))
}

/// The startup log must not hold container output either.
fn assert_log_withholds_output(f: &Fixture, provider: &str) -> Result<()> {
    success(&run(f, provider, "logs", &[])?)?;
    assert!(!f.0.join("logs-called").exists());
    Ok(())
}

#[test]
fn keeps_the_image_command_and_confirms_each_start() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false,
                "onCreateCommand":"echo create >> hooks","postStartCommand":"echo start >> hooks"}),
        )?;
        success(&run(&f, provider, "up", &[])?)?;
        let arguments = fs::read_to_string(f.0.join("create-args"))?;
        let arguments = arguments.lines().collect::<Vec<_>>();
        assert!(arguments.ends_with(&["--", ID]), "{arguments:?}");
        assert!(!arguments.contains(&"--entrypoint"), "{arguments:?}");
        // Two probes bracket the window and one follows the hooks.
        assert_eq!(lines(&f.0.join("probes"))?, 3, "{provider}");

        // A reused container's ownership inspection is its first sample.
        fs::remove_file(f.0.join("probes"))?;
        success(&run(&f, provider, "up", &[])?)?;
        assert_eq!(lines(&f.0.join("probes"))?, 2, "{provider}");

        success(&run(&f, provider, "down", &[])?)?;
        success(&run(&f, provider, "up", &[])?)?;
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\nstart\nstart\n"
        );
        assert_eq!(lines(&f.0.join("starts"))?, 2);
    }
    Ok(())
}

#[test]
fn runs_post_start_once_after_a_start_outside_sshpod() -> Result<()> {
    for (provider, override_command) in [("local", true), ("remote", false)] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":override_command,
                "onCreateCommand":"echo create >> hooks",
                "postStartCommand":"test ! -f fail-post-start && echo start >> hooks"}),
        )?;
        let config = f.0.join("sshpod/config.yaml");
        fs::write(
            &config,
            fs::read_to_string(&config)?
                .replace("type: local", "type: local\n    restart: unless-stopped")
                .replace("type: ssh", "type: ssh\n    restart: unless-stopped"),
        )?;
        success(&run(&f, provider, "up", &[])?)?;
        success(&run(&f, provider, "up", &[])?)?;
        assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "create\nstart\n");

        // The engine already has a running container with a new start time.
        fs::write(f.0.join("started-at"), "2026-01-02T00:00:00Z")?;
        let fail = f.0.join("fail-post-start");
        fs::write(&fail, "")?;
        assert!(failure(&run(&f, provider, "up", &[])?)?.contains("postStartCommand"));
        assert_eq!(pending_hook(&f)?.as_deref(), Some("postStart"));
        assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "create\nstart\n");
        fs::remove_file(fail)?;
        for _ in 0..2 {
            success(&run(&f, provider, "up", &[])?)?;
        }
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\nstart\nstart\n"
        );
        assert_eq!(lines(&f.0.join("starts"))?, 1);
    }
    Ok(())
}

#[test]
fn an_exiting_entrypoint_fails_before_hooks_and_keeps_the_checkpoint() -> Result<()> {
    for provider in ["local", "remote"] {
        for (liveness, code) in [("immediate", "0"), ("immediate", "42"), ("window", "42")] {
            let f = fixture(
                LIFECYCLE,
                &json!({"image":"alpine","overrideCommand":false,"onCreateCommand":"echo create >> hooks"}),
            )?;
            let error = failure(&run(
                &f,
                provider,
                "up",
                &[("LIVENESS", liveness), ("LIVENESS_EXIT", code)],
            )?)?;
            assert!(
                error.contains(&format!("exited during startup (exit code {code})")),
                "{error}"
            );
            assert!(error.contains(&format!("logs --tail 20 {ID}")), "{error}");
            let place = if provider == "remote" {
                "on the provider host"
            } else {
                "as the same user"
            };
            assert!(error.contains(place), "{error}");
            assert!(!f.0.join("hooks").exists());
            assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));
            assert_log_withholds_output(&f, provider)?;

            // A later up starts the container again and resumes the hook.
            success(&run(&f, provider, "up", &[])?)?;
            assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "create\n");
            assert_eq!(pending_hook(&f)?, None);
        }
    }
    Ok(())
}

#[test]
fn restarts_start_failures_and_disconnects_are_distinct_and_never_retried() -> Result<()> {
    for (provider, setting, expected) in [
        (
            "local",
            ("LIVENESS", "restart"),
            "was restarted during startup",
        ),
        (
            "remote",
            ("LIVENESS", "restart"),
            "was restarted during startup",
        ),
        ("local", ("START_FAIL", "1"), "its entrypoint never ran"),
        ("remote", ("START_FAIL", "1"), "its entrypoint never ran"),
        // Podman started the container, then its client was killed.
        ("local", ("START_SIGNAL", "1"), "podman start failed"),
        ("remote", ("START_SIGNAL", "1"), "podman start failed"),
        // The remote started it, then the SSH connection dropped.
        (
            "remote",
            ("START_DISCONNECT", "1"),
            "became unreachable while starting",
        ),
        (
            "remote",
            ("LIVENESS", "disconnect"),
            "startup outcome is unknown",
        ),
    ] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false,"onCreateCommand":"echo create >> hooks"}),
        )?;
        let error = failure(&run(&f, provider, "up", &[setting])?)?;
        assert!(error.contains(expected), "{provider} {setting:?}: {error}");
        if setting.0 != "LIVENESS" || setting.1 == "disconnect" {
            assert_eq!(
                error.contains("never ran"),
                setting.0 == "START_FAIL",
                "{error}"
            );
            assert_eq!(
                error.contains("startup outcome is unknown"),
                setting.0 != "START_FAIL",
                "{error}"
            );
        }
        // Podman's and OpenSSH's diagnostics never reach the message.
        for diagnostic in ["executable file not found", "ssh-sentinel", "\u{1b}"] {
            assert!(!error.contains(diagnostic), "{error:?}");
        }
        assert_eq!(lines(&f.0.join("starts"))?, 1);
        assert!(!f.0.join("hooks").exists());
        assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));
    }
    Ok(())
}

#[test]
fn container_death_keeps_the_hook_checkpoint() -> Result<()> {
    // Death during a hook leaves that hook pending and keeps its error.
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false,"onCreateCommand":"echo 3 > dead; exit 1"}),
    )?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(error.contains("exit code 3"), "{error}");
    assert!(error.contains("onCreateCommand"), "{error}");
    assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));

    // Death after the last hook keeps the post-hook checkpoint, so no
    // completed hook runs again.
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false,"onCreateCommand":"echo create >> hooks",
            "postCreateCommand":"echo post >> hooks; echo 5 > dead"}),
    )?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(
        error.contains("exited during startup (exit code 5)"),
        "{error}"
    );
    assert_eq!(pending_hook(&f)?, None);
    success(&run(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "create\npost\n");

    // The same holds after a successful final postStartCommand.
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false,
            "postStartCommand":"echo start >> hooks; echo 5 > dead"}),
    )?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(
        error.contains("exited during startup (exit code 5)"),
        "{error}"
    );
    assert!(error.contains("set overrideCommand to true"), "{error}");
    assert_eq!(pending_hook(&f)?, None);
    assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "start\n");
    Ok(())
}

#[test]
fn a_reused_container_is_confirmed_from_its_ownership_sample() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false,"postStartCommand":"echo start >> hooks"}),
    )?;
    success(&run(&f, "local", "up", &[])?)?;
    // Without a start marker the ownership inspection is no sample, so the
    // confirmation takes two probes of its own before the final recheck.
    fs::remove_file(f.0.join("probes"))?;
    success(&run(&f, "local", "up", &[("OWNERSHIP_STARTED", "omit")])?)?;
    assert_eq!(lines(&f.0.join("probes"))?, 3);

    // Dead between the ownership inspection and the confirming probe.
    let error = failure(&run(&f, "local", "up", &[("LIVENESS", "immediate")])?)?;
    assert!(
        error.contains("exited during startup (exit code 0)"),
        "{error}"
    );
    assert!(error.contains("set overrideCommand to true"), "{error}");
    assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "start\n");
    assert_eq!(lines(&f.0.join("starts"))?, 1);
    Ok(())
}

#[test]
fn legacy_and_mode_switched_containers_require_rebuild() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"image":"alpine"}))?;
    let marker = f.0.join("initialized");
    configure(
        &f,
        &json!({"image":"alpine","overrideCommand":false,"initializeCommand":["touch", marker]}),
    )?;
    // A container without a fingerprint predates overrideCommand support.
    fs::write(f.0.join("state"), "running\n")?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(
        error.contains("without a configuration fingerprint"),
        "{error}"
    );
    assert!(
        error.contains("sshpod rebuild demo --provider local"),
        "{error}"
    );
    assert!(!marker.exists());

    for (before, after) in [(None, false), (Some(true), false), (Some(false), true)] {
        let config = before.map_or_else(
            || json!({"image":"alpine"}),
            |value| json!({"image":"alpine","overrideCommand":value}),
        );
        let f = fixture(LIFECYCLE, &config)?;
        success(&run(&f, "local", "up", &[])?)?;
        configure(&f, &json!({"image":"alpine","overrideCommand":after}))?;
        let error = failure(&run(&f, "local", "up", &[])?)?;
        assert!(error.contains("configuration drift"), "{before:?}: {error}");
    }
    Ok(())
}

#[path = "override_command/rebuild.rs"]
mod rebuild;

#[path = "override_command/bounds.rs"]
mod bounds;
