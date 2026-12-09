//! Verify Compose lifecycle and workspace service configuration at the CLI boundary.

use std::{fs, process::Output};

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{Fixture, script};

const CONFIG: &str = r#"{
  "dockerComposeFile": "../compose.yaml", "service": "app", "runServices": ["db"],
  "workspaceFolder": "/works", "containerEnv": {"COST": "$42"},
  "postCreateCommand": "echo create >> trace", "postStartCommand": "echo start >> trace"
}"#;
const SERVICES: &str = "services:\n  app: {image: alpine}\n  db: {image: alpine}\n";

fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-compose.sh"),
    )?;
    fs::remove_file(f.0.join("project/.devcontainer.json"))?;
    fs::create_dir(f.0.join("project/.devcontainer"))?;
    fs::write(f.0.join("project/.devcontainer/devcontainer.json"), CONFIG)?;
    fs::write(f.0.join("project/compose.yaml"), SERVICES)?;
    // Model the Linux provider utility even when a macOS host runs the test.
    script(
        &f.0.join("realpath"),
        "#!/bin/sh\n[ \"$1\" = -- ] || exit 1\nif [ -d \"$2\" ]; then cd \"$2\" && pwd -P; else cd \"$(dirname \"$2\")\" && printf '%s/%s\\n' \"$(pwd -P)\" \"$(basename \"$2\")\"; fi\n",
    )?;
    Ok(f)
}

fn workspace_command(f: &Fixture, target: &str, command: &str, args: &[&str]) -> Result<Output> {
    Ok(f.command(target)
        .current_dir(f.0.join("project"))
        .args([command, "demo", "--provider", target])
        .args(args)
        .output()?)
}

fn succeeded(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn starts_stops_and_deletes_the_stack_on_both_providers() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture()?;
        assert!(
            succeeded(workspace_command(&f, target, "up", &[])?)?.contains("created and started")
        );
        let contents: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
        let check = |pointer, expected: &str| {
            assert_eq!(
                contents.pointer(pointer).and_then(Value::as_str),
                Some(expected)
            );
        };
        check("/services/app/working_dir", "/works");
        check(
            "/services/app/container_name",
            &format!("sshpod-demo-{target}"),
        );
        check("/services/app/environment/COST", "$$42");
        check("/services/app/environment/SSHPOD_WORKSPACE_ID", "demo");
        check("/services/app/volumes/0/target", "/works");
        assert!(
            succeeded(workspace_command(&f, target, "status", &[])?)?.contains("State: running")
        );
        assert_eq!(
            succeeded(workspace_command(
                &f,
                target,
                "exec",
                &["--", "cat", "trace"]
            )?)?,
            "create\nstart\n"
        );

        assert!(succeeded(workspace_command(&f, target, "up", &[])?)?.contains("reused"));
        let rebuild = workspace_command(&f, target, "rebuild", &[])?;
        assert!(!rebuild.status.success());
        assert!(
            String::from_utf8_lossy(&rebuild.stderr).contains("rebuild does not support Compose")
        );
        succeeded(workspace_command(&f, target, "down", &[])?)?;
        assert!(
            succeeded(workspace_command(&f, target, "status", &[])?)?.contains("State: exited")
        );
        assert!(succeeded(workspace_command(&f, target, "up", &[])?)?.contains("started"));
        assert_eq!(
            fs::read_to_string(f.0.join("project/trace"))?,
            "create\nstart\nstart\n"
        );
        succeeded(workspace_command(&f, target, "delete", &[])?)?;
        assert!(!f.0.join("compose-state").exists());
        assert!(f.0.join("project/trace").exists());
        assert_eq!(
            fs::read_to_string(f.0.join("compose-events"))?,
            "-- app db\n-- app db\nstop\n-- app db\ndown\n"
        );
    }
    Ok(())
}

#[test]
fn rejects_foreign_or_changed_stack_and_invalid_service_selection() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("project/.devcontainer/devcontainer.json");
    let compose = f.0.join("project/compose.yaml");
    fs::write(&config, CONFIG.replace("\"db\"", "\"-db\""))?;
    let invalid = workspace_command(&f, "local", "up", &[])?;
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("invalid or undefined Compose service")
    );

    fs::write(
        &config,
        CONFIG.replace("../compose.yaml", "../../outside.yaml"),
    )?;
    fs::write(f.0.join("outside.yaml"), SERVICES)?;
    let outside = workspace_command(&f, "local", "up", &[])?;
    assert!(!outside.status.success());
    assert!(String::from_utf8_lossy(&outside.stderr).contains("within the workspace checkout"));
    assert!(!f.0.join("compose-events").exists());

    fs::write(&config, CONFIG)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    fs::write(&compose, SERVICES.replace("alpine", "busybox"))?;
    let drift = workspace_command(&f, "local", "up", &[])?;
    assert!(!drift.status.success());
    assert!(String::from_utf8_lossy(&drift.stderr).contains("Compose configuration drift"));
    let log = succeeded(workspace_command(&f, "local", "logs", &[])?)?;
    assert!(log.contains("Compose configuration drift blocked workspace startup"));

    fs::write(f.0.join("compose-project"), "unrelated-project")?;
    for action in ["down", "delete"] {
        let denied = workspace_command(&f, "local", action, &[])?;
        assert!(!denied.status.success());
        assert!(
            String::from_utf8_lossy(&denied.stderr)
                .contains("does not match the saved Compose project")
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn resumes_a_failed_creation_hook_in_the_existing_compose_service() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("project/.devcontainer/devcontainer.json");
    let setup = CONFIG
        .replace(
            "\"postCreateCommand\"",
            "\"onCreateCommand\": \"echo on-create >> trace\", \"postCreateCommand\"",
        )
        .replace(
            "echo create >> trace",
            "test -f ready && echo create >> trace",
        );
    fs::write(&config, setup)?;
    let failed = workspace_command(&f, "local", "up", &[])?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("postCreateCommand failed"));
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "on-create\n"
    );
    fs::write(f.0.join("project/ready"), "")?;
    assert!(succeeded(workspace_command(&f, "local", "up", &[])?)?.contains("reused"));
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "on-create\ncreate\nstart\n"
    );
    Ok(())
}

#[test]
fn stack_cleanup_and_replacement_preserve_its_namespace_without_the_compose_file() -> Result<()> {
    let f = fixture()?;
    let path = f.0.join("project/compose.yaml");
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let project = fs::read_to_string(f.0.join("compose-project"))?;
    fs::remove_file(&path)?;
    succeeded(workspace_command(&f, "local", "down", &[])?)?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    fs::write(path, SERVICES)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, project);
    Ok(())
}

#[test]
fn detects_resolved_environment_drift_before_reusing_the_stack() -> Result<()> {
    let f = fixture()?;
    let path = f.0.join("project/.env");
    fs::write(&path, r#"{"MODE":"initial"}"#)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    fs::write(&path, r#"{"MODE":"changed"}"#)?;
    let drift = workspace_command(&f, "local", "up", &[])?;
    assert!(!drift.status.success());
    assert!(String::from_utf8_lossy(&drift.stderr).contains("Compose configuration drift"));
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn retries_changed_compose_configuration_if_no_service_was_created() -> Result<()> {
    let f = fixture()?;
    let failed = f
        .command("local")
        .current_dir(f.0.join("project"))
        .env("COMPOSE_FAIL_START", "1")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!failed.status.success());
    assert!(!f.0.join("compose-state").exists());
    let project = fs::read_to_string(f.0.join("compose-project"))?;
    fs::write(
        f.0.join("project/compose.yaml"),
        SERVICES.replace("alpine", "busybox"),
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, project);
    Ok(())
}

#[test]
fn selects_a_profiled_primary_with_the_default_services() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        CONFIG.replace(r#", "runServices": ["db"]"#, ""),
    )?;
    fs::write(
        f.0.join("project/compose.yaml"),
        SERVICES.replace(
            "app: {image: alpine}",
            "app: {image: alpine, profiles: [dev]}",
        ),
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn retains_compose_namespace_if_a_symlinked_checkout_is_removed_before_delete() -> Result<()> {
    let f = fixture()?;
    let project = f.0.join("project");
    let link = f.0.join("project-link");
    std::os::unix::fs::symlink(&project, &link)?;
    let config = f.0.join("sshpod/config.yaml");
    let bindings = fs::read_to_string(&config)?;
    let aliased = bindings.replacen(
        &format!("source: '{}'", project.display()),
        &format!("source: '{}'", link.display()),
        1,
    );
    assert_ne!(aliased, bindings);
    fs::write(config, aliased)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let original = fs::read_to_string(f.0.join("compose-project"))?;
    let saved = f.0.join("saved-checkout");
    fs::rename(&project, &saved)?;
    succeeded(
        f.command("local")
            .args(["delete", "demo", "--provider", "local"])
            .output()?,
    )?;
    fs::rename(saved, &project)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, original);
    Ok(())
}
