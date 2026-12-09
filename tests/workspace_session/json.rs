//! Check the structured inspection contract through the binary.

use std::{fs, os::unix::fs::symlink};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::Fixture;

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
    assert_eq!(
        status.get("setup").context("missing setup state")?,
        "pending-hooks"
    );
    assert_eq!(
        status.get("state").context("missing runtime state")?,
        "running"
    );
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
