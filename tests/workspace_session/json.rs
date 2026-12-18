//! Check the structured inspection contract through the binary.

use crate::Patch as _;
use std::{fs, os::unix::fs::symlink};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::Fixture;

#[test]
fn reports_remote_health_and_uptime_only_for_a_running_container() -> Result<()> {
    let f = Fixture::new()?;
    let podman = f.0.join("custom podman");
    let script = fs::read_to_string(&podman)?.patch(
        r#""State":{"Status":"%s"}"#,
        r#""State":{"Status":"%s","StartedAt":"2025-12-01T03:04:05Z","HealthStatus":"unhealthy"}"#,
    );
    super::script(&podman, &script)?;
    let status = |state| -> Result<Value> {
        let output = f
            .command("remote")
            .env("STATE", state)
            .args(["status", "demo", "--provider", "remote", "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let running = status("running")?;
    assert_eq!(
        running.get("started_at").and_then(Value::as_str),
        Some("2025-12-01T03:04:05Z")
    );
    assert_eq!(
        running.get("health").and_then(Value::as_str),
        Some("unhealthy")
    );
    assert!(
        running
            .get("uptime_seconds")
            .and_then(Value::as_i64)
            .is_some_and(|secs| secs > 0)
    );
    let stopped = status("exited")?;
    for key in ["started_at", "uptime_seconds", "health"] {
        assert_eq!(stopped.get(key), Some(&Value::Null));
    }
    Ok(())
}

#[test]
fn prints_structured_inspection_results_and_redacts_repository_credentials() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let (providers, _) = fs::read_to_string(&settings)?
        .split_once("workspaces:")
        .map(|(providers, rest)| (providers.to_owned(), rest.to_owned()))
        .context("missing workspace fixture")?;
    fs::write(
        &settings,
        format!(
            "{providers}workspaces:\n  demo:\n    targets:\n      local:\n        source: '{}/project'\n        pendingHook: postStart\n      remote:\n        source: 'https://user:fixture-secret@example.invalid/repo.git?token=fixture-secret'\n",
            f.0.display()
        ),
    )?;
    symlink(f.0.join("custom podman"), f.0.join("podman"))?;
    let read = |args: &[&str]| -> Result<Value> {
        let output = f
            .command("local")
            .args(args)
            .args(["--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture-secret"));
        Ok(serde_json::from_slice(&output.stdout)?)
    };

    let listing = read(&["list"])?;
    let rows = listing.as_array().context("expected workspace list")?;
    assert_eq!(rows.len(), 1);
    let row = rows.first().context("missing workspace")?;
    let targets = row["targets"].as_array().context("expected targets")?;
    assert_eq!(row["workspace"], "demo");
    assert_eq!(
        targets.first().context("missing local target")?["setup_pending"],
        true
    );
    assert_eq!(
        targets.get(1).context("missing SSH target")?["source"],
        "https://example.invalid/repo.git"
    );

    let status = read(&["status", "demo", "--provider", "local"])?;
    assert_eq!(status.get("security_options"), Some(&Value::Null));
    assert_eq!(
        status.get("observed_capability_additions"),
        Some(&Value::Null)
    );
    assert_eq!(
        status.get("setup").context("missing setup state")?,
        "pending-hooks"
    );
    assert_eq!(
        status.get("recovery").context("missing recovery")?,
        "sshpod up demo --provider local"
    );
    assert_eq!(
        status.get("state").context("missing runtime state")?,
        "running"
    );
    let saved = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        saved.patch("        pendingHook: postStart\n", ""),
    )?;
    let complete = read(&["status", "demo", "--provider", "local"])?;
    assert_eq!(complete.get("setup"), Some(&Value::from("complete")));
    assert_eq!(complete.get("recovery"), Some(&Value::Null));
    let providers = read(&["provider", "list"])?;
    assert_eq!(
        providers
            .as_array()
            .and_then(|items| items.get(1))
            .context("missing SSH provider")?["type"],
        "ssh"
    );
    assert_eq!(
        read(&["doctor"])?
            .get("podman_version")
            .context("missing Podman version")?,
        "podman version fixture"
    );
    Ok(())
}

#[test]
fn list_and_status_use_the_same_state_names() -> Result<()> {
    let f = Fixture::new()?;
    for (runtime, expected) in [("missing", "not-created"), ("exited", "stopped")] {
        let get = |args: &[&str]| -> Result<Value> {
            let result = f
                .command("local")
                .env("STATE", runtime)
                .args(args)
                .args(["--output", "json"])
                .output()?;
            assert!(result.status.success());
            Ok(serde_json::from_slice(&result.stdout)?)
        };
        let list = get(&["list"])?;
        let status = get(&["status", "demo", "--provider", "local"])?;
        assert_eq!(
            list.pointer("/0/targets/0/state").and_then(Value::as_str),
            Some(expected)
        );
        assert_eq!(status.get("state").and_then(Value::as_str), Some(expected));
    }
    Ok(())
}
