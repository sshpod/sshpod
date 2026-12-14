//! Publishing across creation, resume, rebuild, status, and forwarding.

use std::time::{Duration, Instant};

use super::*;

/// A configuration whose host and creation hooks leave a trace.
fn traced(f: &Fixture) -> Result<()> {
    let runs = f.0.join("init-runs");
    write_config(
        f,
        &json!({
            "appPort": [8080],
            "initializeCommand": ["sh", "-c", format!("echo init >> '{}'", runs.display())],
            "onCreateCommand": ["touch", f.0.join("on-create-ran")],
        }),
    )
}

fn count(f: &Fixture, file: &str) -> Result<usize> {
    Ok(lines(&f.0.join(file))?.len())
}

#[test]
fn rebuild_never_acts_on_a_created_id_the_staging_name_does_not_confirm() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = rebuild_fixture(&json!({"appPort":[8080]}))?;
        let created = f
            .command(provider)
            .env("NETWORK_MODE", "pasta")
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        write_config(&f, &json!({"appPort":[8081]}))?;
        fs::write(f.0.join("operations"), "")?;
        fs::write(f.0.join("network-inspections"), "")?;
        let original = format!("{:064x}", 1);
        // Create prints the running original's ID, while the staging name
        // holds the new container; the host network would fail verification.
        let output = f
            .command(provider)
            .env("NETWORK_MODE", "host")
            .env("CREATE_PRINTS", &original)
            .args(["rebuild", "demo", "--provider", provider])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("does not refer to the container"),
            "{stderr}"
        );
        let operations = lines(&f.0.join("operations"))?;
        assert!(
            !operations.iter().any(|op| op.starts_with("stop")
                || op.starts_with("start")
                || (op.starts_with("rm") && op.contains(&original))),
            "{operations:?}"
        );
        assert_eq!(count(&f, "network-inspections")?, 0);
        let container = f.0.join(format!("containers/{original}"));
        assert_eq!(fs::read_to_string(container.join("state"))?, "running\n");
    }
    Ok(())
}

#[test]
fn an_unverified_creation_is_kept_and_checked_again_before_it_starts() -> Result<()> {
    let f = fixture(&json!({}))?;
    traced(&f)?;
    // The first post-create inspection loses the SSH connection.
    let first = up(&f, "remote")
        .env("NETWORK_DISCONNECT_ONCE", "1")
        .output()?;
    assert!(!first.status.success());
    let stderr = String::from_utf8(first.stderr)?;
    assert!(stderr.contains("it has not been started"), "{stderr}");
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "created\n");
    assert_eq!(count(&f, "init-runs")?, 1);
    // The retry sees host networking: no initialization, start, or hook.
    let retry = up(&f, "remote")
        .env("RUNTIME_RESULT", r#"{"NetworkMode":"host"}"#)
        .output()?;
    assert!(!retry.status.success());
    let stderr = String::from_utf8(retry.stderr)?;
    assert!(stderr.contains("reports network mode host"), "{stderr}");
    assert!(stderr.contains("it was not started"), "{stderr}");
    assert_eq!(count(&f, "init-runs")?, 1);
    assert!(!f.0.join("starts").exists());
    assert!(!f.0.join("on-create-ran").exists());
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "created\n");
    let fixed = up(&f, "remote").output()?;
    ensure!(
        fixed.status.success(),
        "{}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert_eq!(count(&f, "starts")?, 1);
    assert!(f.0.join("on-create-ran").exists());
    Ok(())
}

#[test]
fn resuming_a_stopped_container_checks_locality_and_network_before_initialization() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({}))?;
        traced(&f)?;
        let created = up(&f, provider).output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        fs::write(f.0.join("state"), "exited\n")?;
        for (variable, value, message) in [
            ("ENGINE_REMOTE", "true", "is a remote service"),
            ("ENGINE_REMOTE", "null", "could not confirm"),
            (
                "RUNTIME_RESULT",
                r#"{"NetworkMode":"host"}"#,
                "network mode host",
            ),
            (
                "RUNTIME_RESULT",
                r#"{"NetworkMode":"none"}"#,
                "network mode none",
            ),
            ("RUNTIME_RESULT", "", "verifiable network mode"),
        ] {
            let output = up(&f, provider).env(variable, value).output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            assert!(stderr.contains(message), "{provider} {value}: {stderr}");
            assert_eq!(count(&f, "init-runs")?, 1, "{provider} {value}");
            assert_eq!(count(&f, "starts")?, 1, "{provider} {value}");
            assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
        }
        let resumed = up(&f, provider).output()?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        assert_eq!(count(&f, "starts")?, 2);
    }
    Ok(())
}

#[test]
fn resume_reports_elevated_settings_and_raw_options_once() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({
            "appPort":[8080],
            "capAdd":["NET_RAW"],
            "runArgs":["--shm-size=256m"],
            "initializeCommand":["true"],
            "shutdownAction":"none",
        }))?;
        let created = up(&f, provider)
            .args(["--allow", "cap-add:NET_RAW", "--allow", "raw-run-args"])
            .output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        for (state, action) in [("running", "up"), ("exited", "up"), ("exited", "ssh")] {
            fs::write(f.0.join("state"), format!("{state}\n"))?;
            let mut command = f.command(provider);
            command
                .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
                .env("PORTS_RESULT", BINDINGS)
                .args([action, "demo", "--provider", provider]);
            if action == "ssh" {
                command.arg("--start");
            }
            let output = command.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(
                output.status.success(),
                "{provider} {state} {action}: {stderr}"
            );
            for message in [
                "Elevated runtime settings in effect: cap-add:NET_RAW",
                "Raw runtime option: runArgs[0] --shm-size=256m",
                "Raw runtime options require trusted configuration",
            ] {
                assert_eq!(
                    stderr.matches(message).count(),
                    1,
                    "{provider} {state} {action}: {stderr}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn a_hung_network_inspection_fails_verification_and_releases_the_lock() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let started = Instant::now();
        let output = up(&f, provider)
            .env("NETWORK_HANG", "1")
            .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
            .output()?;
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("did not report a verifiable network mode"),
            "{stderr}"
        );
        assert!(stderr.contains("it was removed"), "{stderr}");
        assert!(!f.0.join("state").exists());
        assert!(!f.0.join("starts").exists());
        let retried = up(&f, provider).output()?;
        ensure!(
            retried.status.success(),
            "{}",
            String::from_utf8_lossy(&retried.stderr)
        );
    }
    Ok(())
}

#[test]
fn requested_mappings_are_reported_without_an_observation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let status = |f: &Fixture| -> Result<Value> {
            let output = f
                .command(provider)
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        // No container yet: the readable checkout still names the request.
        let missing = status(&f)?;
        assert_eq!(missing.get("state"), Some(&json!("not-created")));
        assert_eq!(
            missing.get("requested_ports"),
            Some(&json!(["127.0.0.1:8080:8080/tcp"]))
        );
        assert_eq!(missing.get("published_ports"), Some(&Value::Null));
        let created = up(&f, provider).output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        for state in ["exited\n", "running\n"] {
            fs::write(f.0.join("state"), state)?;
            let output = up(&f, provider).env("PORTS_EXIT", "125").output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(output.status.success(), "{stderr}");
            assert!(
                stderr.contains(&format!(
                    "Publishing appPort on provider {provider:?} loopback: 127.0.0.1:8080:8080/tcp"
                )),
                "{state}: {stderr}"
            );
            assert!(stderr.contains("Could not observe"), "{stderr}");
        }
    }
    Ok(())
}

#[test]
fn a_dockerfile_workspace_publishes_through_preparation_and_creation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({}))?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&json!({
                "build": {"dockerfile": "Dockerfile"},
                "workspaceMount": "type=bind,source=/src,target=/workspace",
                "appPort": ["9000:90"],
            }))?,
        )?;
        fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?.replace(
                "    create)",
                "    build) printf '%s\\n' \"$@\" > build-args; echo \"$CID\" ;;\n    create)",
            ),
        )?;
        let output = up(&f, provider).output()?;
        ensure!(
            output.status.success(),
            "{provider}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(f.0.join("build-args").exists());
        let args = lines(&f.0.join("create-args"))?;
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--publish", "127.0.0.1:9000:90/tcp"]),
            "{args:?}"
        );
        assert_eq!(
            lines(&f.0.join("engine-queries"))?,
            ["info", "info", "info"]
        );
    }
    Ok(())
}

#[test]
fn forward_never_queries_published_bindings() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let created = up(&f, provider).output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        fs::write(f.0.join("port-inspections"), "")?;
        fs::write(f.0.join("engine-queries"), "")?;
        fs::write(f.0.join("operations"), "")?;
        script(&f.0.join("socat"), "#!/bin/sh\nexit 0\n")?;
        // An occupied listener stops forwarding after its relay probe.
        let occupied = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let mapping = format!("{}:8080", occupied.local_addr()?.port());
        let output = f
            .command(provider)
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
            .args(["forward", "demo", "--provider", provider, &mapping])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains("bind"), "{stderr}");
        assert!(
            lines(&f.0.join("operations"))?
                .iter()
                .any(|op| op == "exec")
        );
        assert_eq!(count(&f, "port-inspections")?, 0);
        assert_eq!(count(&f, "engine-queries")?, 0);
    }
    Ok(())
}

#[test]
fn compose_rejects_app_port_through_the_cli() -> Result<()> {
    let f = crate::compose::fixture()?;
    let path = f.0.join("project/.devcontainer/devcontainer.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config
        .as_object_mut()
        .context("config")?
        .insert("appPort".into(), json!([8080]));
    fs::write(&path, serde_json::to_vec(&config)?)?;
    for args in [["check"].as_slice(), &["up", "demo", "--provider", "local"]] {
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(args)
            .output()?;
        assert!(!output.status.success(), "{args:?}");
        let text = format!(
            "{}{}",
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?
        );
        assert!(
            text.contains("`appPort` is only valid for image or Dockerfile configurations"),
            "{args:?}: {text}"
        );
    }
    Ok(())
}
