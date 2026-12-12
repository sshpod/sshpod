//! The publishing checks of `up`: before host hooks, before a retained
//! container starts, around creation, and their bounds.

use std::{
    fmt::Write as _,
    os::unix::fs::PermissionsExt,
    process::Output,
    time::{Duration, Instant},
};

use super::*;

fn count(f: &Fixture, file: &str) -> Result<usize> {
    Ok(lines(&f.0.join(file))?.len())
}

/// A configuration whose initialization leaves a trace and, with `switch`,
/// makes the provider's engine remote for every later query.
fn initialized(f: &Fixture, switch: bool) -> Result<()> {
    let mut command = format!("echo init >> '{}'", f.0.join("init-runs").display());
    if switch {
        write!(
            command,
            "; echo true > '{}'",
            f.0.join("engine-remote").display()
        )?;
    }
    write_config(
        f,
        &json!({
            "appPort": [8080],
            "initializeCommand": ["sh", "-c", command],
            "onCreateCommand": ["touch", f.0.join("on-create-ran")],
        }),
    )
}

fn failed(output: &Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr.clone())?;
    ensure!(!output.status.success(), "expected a failure: {stderr}");
    Ok(stderr)
}

fn succeeded(output: &Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr.clone())?;
    ensure!(output.status.success(), "{stderr}");
    Ok(stderr)
}

#[test]
fn a_running_container_is_not_reused_through_a_remote_engine() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({}))?;
        initialized(&f, false)?;
        succeeded(&up(&f, provider).output()?)?;
        let stderr = failed(&up(&f, provider).env("ENGINE_REMOTE", "true").output()?)?;
        assert!(stderr.contains("is a remote service"), "{stderr}");
        assert!(!stderr.contains("Publishing appPort"), "{stderr}");
        assert_eq!(count(&f, "init-runs")?, 1, "{provider}");
        assert_eq!(count(&f, "starts")?, 1, "{provider}");
    }
    Ok(())
}

#[test]
fn a_stopped_container_is_not_started_after_initialization_switches_the_engine() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({}))?;
        initialized(&f, false)?;
        succeeded(&up(&f, provider).output()?)?;
        fs::write(f.0.join("state"), "exited\n")?;
        initialized(&f, true)?;
        fs::write(f.0.join("engine-queries"), "")?;
        let stderr = failed(&up(&f, provider).output()?)?;
        assert!(stderr.contains("is a remote service"), "{stderr}");
        // Local before initialization, remote right before the start.
        assert_eq!(lines(&f.0.join("engine-queries"))?, ["info", "info"]);
        assert_eq!(count(&f, "init-runs")?, 2, "{provider}");
        assert_eq!(count(&f, "starts")?, 1, "{provider}");
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
    }
    Ok(())
}

#[test]
fn a_second_locality_failure_prevents_creation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({}))?;
        initialized(&f, true)?;
        let stderr = failed(&up(&f, provider).output()?)?;
        assert!(stderr.contains("is a remote service"), "{stderr}");
        assert_eq!(lines(&f.0.join("engine-queries"))?, ["info", "info"]);
        assert_eq!(count(&f, "init-runs")?, 1);
        assert!(!f.0.join("create-args").exists());
        assert!(!f.0.join("state").exists());
    }
    Ok(())
}

#[test]
fn a_container_without_a_fingerprint_must_be_rebuilt_to_publish() -> Result<()> {
    for provider in ["local", "remote"] {
        for state in ["running\n", "exited\n"] {
            let f = fixture(&json!({}))?;
            initialized(&f, false)?;
            succeeded(&up(&f, provider).output()?)?;
            // Containers from releases before fingerprints carry no label.
            fs::remove_file(f.0.join("fingerprint"))?;
            fs::write(f.0.join("state"), state)?;
            for log in ["engine-queries", "network-inspections"] {
                fs::write(f.0.join(log), "")?;
            }
            let stderr = failed(&up(&f, provider).output()?)?;
            assert!(
                stderr.contains("created without a configuration fingerprint"),
                "{stderr}"
            );
            assert!(
                stderr.contains(&format!("run sshpod rebuild demo --provider {provider}")),
                "{stderr}"
            );
            assert!(!stderr.contains("Publishing appPort"), "{stderr}");
            // Refused before any publishing check, hook, or start.
            assert_eq!(count(&f, "engine-queries")?, 0);
            assert_eq!(count(&f, "network-inspections")?, 0);
            assert_eq!(count(&f, "init-runs")?, 1);
            assert_eq!(count(&f, "starts")?, 1);
            assert_eq!(fs::read_to_string(f.0.join("state"))?, state);
        }
    }
    Ok(())
}

#[test]
fn bounded_verification_failures_release_the_lock() -> Result<()> {
    for provider in ["local", "remote"] {
        for (failure, outcome) in [
            (
                [("NETWORK_HANG", "1"), ("RM_HANG", "1")].as_slice(),
                "did not finish in time",
            ),
            (&[("NETWORK_OVERSIZE", "1")], "it was removed"),
        ] {
            let f = fixture(&json!({"appPort":[8080]}))?;
            let started = Instant::now();
            let output = up(&f, provider)
                .envs(failure.iter().copied())
                .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
                .output()?;
            assert!(started.elapsed() < Duration::from_secs(20));
            let stderr = failed(&output)?;
            assert!(
                stderr.contains("did not report a verifiable network mode"),
                "{stderr}"
            );
            assert!(stderr.contains(outcome), "{failure:?}: {stderr}");
            if outcome == "did not finish in time" {
                assert!(stderr.contains(crate::ID), "{stderr}");
            }
            assert!(!f.0.join("starts").exists());
            // Another command takes the workspace lock and finishes the setup.
            succeeded(&up(&f, provider).output()?)?;
            assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
        }
    }
    Ok(())
}

#[test]
fn a_dropped_connection_while_checking_a_stopped_container_changes_nothing() -> Result<()> {
    let f = fixture(&json!({}))?;
    initialized(&f, false)?;
    succeeded(&up(&f, "remote").output()?)?;
    fs::write(f.0.join("state"), "exited\n")?;
    let stderr = failed(
        &up(&f, "remote")
            .env("NETWORK_DISCONNECT_ONCE", "1")
            .output()?,
    )?;
    assert!(
        stderr.contains("provider \"remote\" is unreachable"),
        "{stderr}"
    );
    assert_eq!(count(&f, "init-runs")?, 1);
    assert_eq!(count(&f, "starts")?, 1);
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
    Ok(())
}

#[test]
fn up_never_acts_on_a_printed_id_its_name_does_not_confirm() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = rebuild_fixture(&json!({"appPort":[8080]}))?;
        let unrelated_id = "f".repeat(64);
        let unrelated = f.0.join(format!("containers/{unrelated_id}"));
        fs::create_dir_all(&unrelated)?;
        for (file, contents) in [
            ("name", "unrelated\n"),
            ("state", "running\n"),
            ("token", ""),
            ("metadata-record", ""),
            ("mapping-record", ""),
            ("workspace", "other"),
        ] {
            fs::write(unrelated.join(file), contents)?;
        }
        let stderr = failed(
            &f.command(provider)
                .env("NETWORK_MODE", "pasta")
                .env("CREATE_PRINTS", &unrelated_id)
                .args(["up", "demo", "--provider", provider])
                .output()?,
        )?;
        assert!(
            stderr.contains("does not refer to the container"),
            "{stderr}"
        );
        let operations = lines(&f.0.join("operations"))?;
        assert!(
            !command_names(&operations)
                .iter()
                .any(|op| matches!(*op, "start" | "stop" | "rm")),
            "{operations:?}"
        );
        assert_eq!(count(&f, "network-inspections")?, 0);
        assert_eq!(fs::read_to_string(unrelated.join("state"))?, "running\n");
        let created = f.0.join(format!("containers/{:064x}", 1));
        assert_eq!(fs::read_to_string(created.join("state"))?, "created\n");
    }
    Ok(())
}

#[test]
fn busy_port_advice_is_absent_from_verification_failures() -> Result<()> {
    for provider in ["local", "remote"] {
        // Create succeeded, but its printed ID is invalid.
        let f = fixture(&json!({"appPort":[8080]}))?;
        let stderr = failed(
            &up(&f, provider)
                .env("CREATE_PRINTS", "not-an-id")
                .output()?,
        )?;
        assert!(stderr.contains("invalid container ID"), "{stderr}");
        assert!(!stderr.contains("free it"), "{stderr}");
        // Start succeeded, but the image's entrypoint then exited.
        let f = fixture(&json!({"appPort":[8080], "overrideCommand": false}))?;
        let stderr = failed(&up(&f, provider).env("LIVENESS", "immediate").output()?)?;
        assert!(stderr.contains("exited during startup"), "{stderr}");
        assert!(!stderr.contains("free it"), "{stderr}");
        assert_eq!(count(&f, "starts")?, 1);
    }
    Ok(())
}

#[test]
fn an_unsearchable_machine_marker_parent_refuses_publishing() -> Result<()> {
    let f = fixture(&json!({}))?;
    initialized(&f, false)?;
    redirect_machine_marker(&f, "locked/podman-machine")?;
    let locked = f.0.join("locked");
    fs::create_dir(&locked)?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let lookup = fs::symlink_metadata(locked.join("podman-machine"))
        .err()
        .map(|error| error.kind());
    let output = up(&f, "remote").output();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700))?;
    // Root searches any directory, which makes its lookup definite.
    if lookup != Some(std::io::ErrorKind::PermissionDenied) {
        return Ok(());
    }
    let stderr = failed(&output?)?;
    assert!(stderr.contains("could not confirm"), "{stderr}");
    assert_eq!(count(&f, "init-runs")?, 0);
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn drift_is_reported_before_retained_network_checks_or_host_hooks() -> Result<()> {
    for provider in ["local", "remote"] {
        for state in ["running\n", "exited\n"] {
            let f = fixture(&json!({}))?;
            initialized(&f, false)?;
            succeeded(&up(&f, provider).output()?)?;
            fs::write(f.0.join("state"), state)?;
            let hook = format!("echo init >> '{}'", f.0.join("init-runs").display());
            write_config(
                &f,
                &json!({"appPort":[8081], "initializeCommand":["sh", "-c", hook]}),
            )?;
            for log in ["engine-queries", "network-inspections"] {
                fs::write(f.0.join(log), "")?;
            }
            let stderr = failed(&up(&f, provider).env("ENGINE_REMOTE", "true").output()?)?;
            assert!(stderr.contains("configuration drift"), "{stderr}");
            assert!(!stderr.contains("Publishing appPort"), "{stderr}");
            assert_eq!(count(&f, "engine-queries")?, 0);
            assert_eq!(count(&f, "network-inspections")?, 0);
            assert_eq!(count(&f, "init-runs")?, 1);
            assert_eq!(count(&f, "starts")?, 1);
            assert_eq!(fs::read_to_string(f.0.join("state"))?, state);
        }
    }
    Ok(())
}

#[test]
fn warm_start_attachment_checks_published_ports_before_entering() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080],"shutdownAction":"none"}))?;
        succeeded(&up(&f, provider).output()?)?;
        let output = f
            .command(provider)
            .env("ENGINE_REMOTE", "true")
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        assert!(failed(&output)?.contains("is a remote service"));
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
        assert_eq!(count(&f, "starts")?, 1);
    }
    Ok(())
}
