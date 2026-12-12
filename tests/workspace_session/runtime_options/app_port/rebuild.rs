//! Rebuilding a publishing workspace: success, rollback, and recovery.

use std::process::Output;

use super::*;

/// A running original created with `appPort` 8080.
fn published(provider: &str) -> Result<Fixture> {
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
    for log in ["operations", "engine-queries", "network-inspections"] {
        fs::write(f.0.join(log), "")?;
    }
    Ok(f)
}

fn rebuild(f: &Fixture, provider: &str, envs: &[(&str, &str)]) -> Result<Output> {
    Ok(f.command(provider)
        .env("NETWORK_MODE", "pasta")
        .envs(envs.iter().copied())
        .args(["rebuild", "demo", "--provider", provider])
        .output()?)
}

fn container(f: &Fixture, sequence: u32) -> std::path::PathBuf {
    f.0.join(format!("containers/{sequence:064x}"))
}

fn state(f: &Fixture, sequence: u32) -> Result<String> {
    Ok(fs::read_to_string(container(f, sequence).join("state"))?)
}

fn setup(f: &Fixture, provider: &str) -> Result<Value> {
    let output = f
        .command(provider)
        .args(["status", "demo", "--provider", provider, "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: Value = serde_json::from_slice(&output.stdout)?;
    status.get("setup").cloned().context("setup")
}

fn position(operations: &[String], matches: impl Fn(&str) -> bool) -> Option<usize> {
    operations.iter().position(|op| matches(op))
}

#[test]
fn a_successful_rebuild_verifies_before_stopping_and_reports_after_commit() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = published(provider)?;
        write_config(&f, &json!({"appPort":[8081]}))?;
        let output = rebuild(
            &f,
            provider,
            &[
                ("PORTS_CHECK_COMMIT", "1"),
                (
                    "PORTS_RESULT",
                    r#"{"8081/tcp":[{"HostIp":"127.0.0.1","HostPort":"8081"}]}"#,
                ),
            ],
        )?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{stderr}");
        // Before initialization, before image preparation, and right before create.
        assert_eq!(
            lines(&f.0.join("engine-queries"))?,
            ["info", "info", "info"]
        );
        let args = lines(&container(&f, 2).join("create-args"))?;
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--publish", "127.0.0.1:8081:8081/tcp"]),
            "{args:?}"
        );
        let operations = lines(&f.0.join("operations"))?;
        let verified = position(&operations, |op| {
            op.contains(r#"--format {"NetworkMode":{{json .HostConfig.NetworkMode}}} "#)
        })
        .context("network verification")?;
        let stopped = position(&operations, |op| op.starts_with("stop ")).context("stop")?;
        assert!(verified < stopped, "{operations:?}");
        let renamed = operations
            .iter()
            .rposition(|op| op.starts_with("rename "))
            .context("rename")?;
        let observed = position(&operations, |op| op.contains("NetworkSettings.Ports"))
            .context("observation")?;
        assert!(renamed < observed, "{operations:?}");
        assert!(
            stderr.contains(&format!(
                "Published on provider {provider:?}: 127.0.0.1:8081->8081/tcp"
            )),
            "{stderr}"
        );
        let committed = fs::read_to_string(f.0.join("at-port-observation.yaml"))?;
        assert!(committed.contains("committed: true"), "{committed}");
        assert_eq!(setup(&f, provider)?, json!("complete"));
    }
    Ok(())
}

#[test]
fn a_second_locality_failure_prevents_the_replacement() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = published(provider)?;
        let switch = format!("echo true > '{}'", f.0.join("engine-remote").display());
        write_config(
            &f,
            &json!({"appPort":[8081], "initializeCommand":["sh", "-c", switch]}),
        )?;
        let output = rebuild(&f, provider, &[])?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains("is a remote service"), "{stderr}");
        assert_eq!(lines(&f.0.join("engine-queries"))?, ["info", "info"]);
        assert!(
            !command_names(&lines(&f.0.join("operations"))?)
                .iter()
                .any(|op| matches!(*op, "create" | "stop" | "start")),
        );
        assert_eq!(state(&f, 1)?, "running\n");
        assert!(!container(&f, 2).exists());
    }
    Ok(())
}

#[test]
fn a_candidate_another_client_started_survives_rollback_and_recovery() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = published(provider)?;
        write_config(&f, &json!({"appPort":[8081]}))?;
        // The candidate starts just before its host network is observed.
        let output = rebuild(
            &f,
            provider,
            &[("NETWORK_MODE", "host"), ("NETWORK_STARTS", "1")],
        )?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains("was started by another client"), "{stderr}");
        let forced = |f: &Fixture| -> Result<bool> {
            Ok(lines(&f.0.join("operations"))?
                .iter()
                .any(|op| op.starts_with("rm --force") || op.starts_with("stop ")))
        };
        assert!(!forced(&f)?);
        assert_eq!(state(&f, 1)?, "running\n");
        assert_eq!(state(&f, 2)?, "running\n");
        assert_eq!(setup(&f, provider)?, json!("interrupted-rebuild"));
        // Recovery keeps both while the candidate runs.
        let recovery = rebuild(&f, provider, &[])?;
        assert!(!recovery.status.success());
        let stderr = String::from_utf8(recovery.stderr)?;
        assert!(stderr.contains("was started by another client"), "{stderr}");
        assert!(!forced(&f)?);
        assert_eq!(state(&f, 1)?, "running\n");
        assert_eq!(state(&f, 2)?, "running\n");
        // Once it is stopped, recovery removes it and keeps the original.
        fs::write(container(&f, 2).join("state"), "exited\n")?;
        let recovered = rebuild(&f, provider, &[])?;
        let stderr = String::from_utf8(recovered.stderr)?;
        ensure!(recovered.status.success(), "{stderr}");
        assert!(!container(&f, 2).exists());
        assert_eq!(state(&f, 1)?, "running\n");
        assert_eq!(setup(&f, provider)?, json!("complete"));
    }
    Ok(())
}

#[test]
fn a_replacement_that_cannot_bind_restores_the_original_listener() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = published(provider)?;
        let output = rebuild(&f, provider, &[("CANDIDATE_START_FAIL", "1")])?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("free it and run sshpod rebuild"),
            "{stderr}"
        );
        assert!(
            stderr.contains("restored original workspace container"),
            "{stderr}"
        );
        assert!(!container(&f, 2).exists());
        assert_eq!(state(&f, 1)?, "running\n");
        assert_eq!(lines(&container(&f, 1).join("starts"))?.len(), 2);
        // The restart checked where its ports land: one more locality query.
        assert_eq!(lines(&f.0.join("engine-queries"))?.len(), 4);
        // The journal is cleared; `up` runs the restarted original's hooks.
        assert_eq!(setup(&f, provider)?, json!("pending-hooks"));
    }
    Ok(())
}

#[test]
fn recovery_leaves_a_publishing_original_stopped_on_a_remote_engine() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = published(provider)?;
        write_config(&f, &json!({"appPort":[8081]}))?;
        // The replacement's start fails after the original stopped, and the
        // rollback is interrupted while removing it.
        fs::write(f.0.join("fail-rm"), "")?;
        let interrupted = rebuild(&f, provider, &[("CANDIDATE_START_FAIL", "1")])?;
        assert!(!interrupted.status.success());
        assert_eq!(setup(&f, provider)?, json!("interrupted-rebuild"));
        assert_eq!(state(&f, 1)?, "exited\n");
        fs::remove_file(f.0.join("fail-rm"))?;
        let recovery = rebuild(&f, provider, &[("ENGINE_REMOTE", "true")])?;
        assert!(!recovery.status.success());
        let stderr = String::from_utf8(recovery.stderr)?;
        assert!(stderr.contains("left it stopped"), "{stderr}");
        assert!(stderr.contains("is a remote service"), "{stderr}");
        assert!(stderr.contains("sshpod up demo"), "{stderr}");
        assert_eq!(state(&f, 1)?, "exited\n");
        assert_eq!(lines(&container(&f, 1).join("starts"))?.len(), 1);
        assert!(!container(&f, 2).exists());
        assert_eq!(setup(&f, provider)?, json!("complete"));
    }
    Ok(())
}

#[test]
fn recovery_requires_confirmed_creation_bindings_and_a_publishing_network() -> Result<()> {
    for provider in ["local", "remote"] {
        for (bindings, network, engine) in [
            ("null", "pasta", "true"),
            ("fail", "pasta", "false"),
            ("published", "", "false"),
            ("published", "host", "false"),
        ] {
            let f = published(provider)?;
            fs::write(f.0.join("fail-rm"), "")?;
            let interrupted = rebuild(&f, provider, &[("CANDIDATE_START_FAIL", "1")])?;
            assert!(!interrupted.status.success());
            assert_eq!(state(&f, 1)?, "exited\n");
            fs::remove_file(f.0.join("fail-rm"))?;
            let podman = f.0.join("custom podman");
            script(
                &podman,
                &fs::read_to_string(&podman)?.replace(
                    "case \"$4\" in *PortBindings*)",
                    r#"case "$4" in *PortBindings*)
                    case "$CREATION_BINDINGS" in
                        null) echo null; exit 0 ;;
                        fail) exit 125 ;;
                    esac"#,
                ),
            )?;
            fs::write(f.0.join("operations"), "")?;
            let recovery = rebuild(
                &f,
                provider,
                &[
                    ("CREATION_BINDINGS", bindings),
                    ("NETWORK_MODE", network),
                    ("ENGINE_REMOTE", engine),
                ],
            )?;
            let stderr = String::from_utf8(recovery.stderr)?;
            assert!(!recovery.status.success(), "{stderr}");
            assert!(stderr.contains("left it stopped"), "{stderr}");
            if network.is_empty() {
                assert!(
                    stderr.contains("did not report a verifiable network mode"),
                    "{stderr}"
                );
            }
            assert_eq!(state(&f, 1)?, "exited\n");
            assert!(!command_names(&lines(&f.0.join("operations"))?).contains(&"start"));
            assert_eq!(lines(&container(&f, 1).join("starts"))?.len(), 1);
        }
    }
    Ok(())
}
