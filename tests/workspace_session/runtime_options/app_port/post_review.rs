//! D115 regressions at initialization, observation, and failure boundaries.

use std::time::{Duration, Instant};

use super::*;

fn succeeded(output: &std::process::Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn failed(output: &std::process::Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr.clone())?;
    ensure!(!output.status.success(), "expected failure: {stderr}");
    Ok(stderr)
}

#[test]
fn regenerated_dockerfile_drift_is_refused_in_the_same_resume() -> Result<()> {
    for provider in ["local", "remote"] {
        for state in ["running\n", "exited\n"] {
            let f = fixture(&json!({
                "build":{"dockerfile":"Dockerfile"}, "appPort":[8080],
                "initializeCommand":["cp", "template", "Dockerfile"],
                "postStartCommand":"echo hook >> container-hooks",
            }))?;
            fs::write(f.0.join("project/template"), "FROM base\n")?;
            succeeded(&up(&f, provider).env("IMAGE_ID", crate::ID).output()?)?;
            fs::write(f.0.join("state"), state)?;
            fs::write(f.0.join("project/template"), "FROM changed\n")?;
            fs::write(f.0.join("operations"), "")?;
            let stderr = failed(&up(&f, provider).output()?)?;
            assert!(
                stderr.contains("configuration drift"),
                "{provider} {state}: {stderr}"
            );
            assert_eq!(
                fs::read_to_string(f.0.join("project/Dockerfile"))?,
                "FROM changed\n"
            );
            let operations = lines(&f.0.join("operations"))?;
            assert!(
                !command_names(&operations)
                    .iter()
                    .any(|op| matches!(*op, "start" | "exec")),
                "{operations:?}"
            );
            assert_eq!(fs::read_to_string(f.0.join("state"))?, state);
        }
    }
    Ok(())
}

#[test]
fn initialization_cannot_switch_engines_before_build_or_pull() -> Result<()> {
    for provider in ["local", "remote"] {
        for action in ["up", "rebuild"] {
            for dockerfile in [false, true] {
                let f = rebuild_fixture(&json!({"appPort":[8080]}))?;
                if action == "rebuild" {
                    succeeded(
                        &f.command(provider)
                            .env("NETWORK_MODE", "pasta")
                            .args(["up", "demo", "--provider", provider])
                            .output()?,
                    )?;
                }
                let mut settings = json!({
                    "appPort":[8080],
                    "initializeCommand":["sh", "-c", format!("echo true > '{}'", f.0.join("engine-remote").display())],
                });
                if dockerfile {
                    settings
                        .as_object_mut()
                        .context("settings")?
                        .insert("build".into(), json!({"dockerfile":"Dockerfile"}));
                    fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
                }
                write_config(&f, &settings)?;
                // If reached, registry preparation would need a pull.
                let podman = f.0.join("custom podman");
                script(
                    &podman,
                    &fs::read_to_string(&podman)?
                        .replace("    image) test", "    image) exit 125\n        test"),
                )?;
                fs::write(f.0.join("operations"), "")?;
                let stderr = failed(
                    &f.command(provider)
                        .env("NETWORK_MODE", "pasta")
                        .args([action, "demo", "--provider", provider])
                        .output()?,
                )?;
                assert!(stderr.contains("is a remote service"), "{stderr}");
                let operations = lines(&f.0.join("operations"))?;
                assert!(
                    !command_names(&operations)
                        .iter()
                        .any(|op| matches!(*op, "build" | "pull" | "create")),
                    "{operations:?}"
                );
                assert!(f.0.join("engine-remote").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn a_denied_marker_lookup_under_a_searchable_parent_refuses_before_hooks() -> Result<()> {
    let f = fixture(&json!({"appPort":[8080], "initializeCommand":"touch host-hook"}))?;
    redirect_machine_marker(&f, "podman-machine")?;
    fs::write(f.0.join("podman-machine"), "qemu\n")?;
    let ssh = f.0.join("ssh");
    // Simulate an LSM denying stat/lstat while the parent remains searchable
    // and listable: test reports 1, exactly as it does for an absent path.
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replace(
            "s#/etc/containers/podman-machine#",
            "s/test -e /false /g;s/test -L /false /g;s#/etc/containers/podman-machine#",
        ),
    )?;
    let stderr = failed(&up(&f, "remote").output()?)?;
    assert!(stderr.contains("could not confirm"), "{stderr}");
    assert!(!f.0.join("project/host-hook").exists());
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn unreadable_or_oversized_configuration_preserves_not_created_status() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    for provider in ["local", "remote"] {
        for failure in ["fail", "oversized", "invalid", "non-utf8"] {
            let f = fixture(&json!({"appPort":[8080]}))?;
            let path = f.0.join("project/.devcontainer.json");
            match failure {
                "invalid" => fs::write(&path, "{ invalid")?,
                "non-utf8" => fs::write(&path, [0xff])?,
                "oversized" => fs::write(&path, vec![b' '; 1024 * 1024 + 1])?,
                _ => fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?,
            }
            let began = Instant::now();
            let output = f
                .command(provider)
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            succeeded(&output)?;
            assert!(
                began.elapsed() < Duration::from_secs(15),
                "{provider} {failure}"
            );
            let status: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(status.get("state"), Some(&json!("not-created")));
            assert_eq!(
                status.get("requested_ports"),
                Some(&Value::Null),
                "{provider} {failure}"
            );
        }
    }
    Ok(())
}

#[test]
fn verified_configuration_read_failures_preserve_the_known_container_state() -> Result<()> {
    for failure in ["denied", "disconnect", "hang", "oversized"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        succeeded(&up(&f, "remote").output()?)?;
        let ssh = f.0.join("ssh");
        let shim = fs::read_to_string(&ssh)?;
        let prelude = r#"case "$6" in *sshpod-config*)
    echo read >> "$HOME/config-reads"
    case "$READ_FAILURE" in
        denied) exit 1 ;;
        disconnect) exit 255 ;;
        hang) exec sleep 30 ;;
        oversized) head -c 1060000 /dev/zero; exit 0 ;;
    esac ;;
esac
exec /bin/sh"#;
        let changed = shim.replacen("exec /bin/sh", prelude, 1);
        ensure!(changed != shim, "SSH fixture changed");
        script(&ssh, &changed)?;
        let began = Instant::now();
        let output = f
            .command("remote")
            .env("READ_FAILURE", failure)
            .args(["status", "demo", "--provider", "remote", "--output", "json"])
            .output()?;
        succeeded(&output)?;
        assert!(began.elapsed() < Duration::from_secs(25), "{failure}");
        let status: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(status.get("state"), Some(&json!("running")), "{failure}");
        assert_eq!(
            status.get("requested_ports"),
            Some(&Value::Null),
            "{failure}"
        );
        assert_eq!(lines(&f.0.join("config-reads"))?, ["read"]);
    }
    Ok(())
}

#[test]
fn oversized_successful_start_output_is_not_a_bind_refusal() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080], "overrideCommand":false}))?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?.replace(
                "echo running > state",
                "echo running > state\n                head -c 5000 /dev/zero",
            ),
        )?;
        let stderr = failed(&up(&f, provider).output()?)?;
        assert!(!stderr.contains("free it"), "{stderr}");
        assert!(stderr.contains("returned too much output"), "{stderr}");
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
    }
    Ok(())
}

#[test]
fn create_transport_and_wrapper_failures_keep_their_cause_without_port_advice() -> Result<()> {
    for failure in ["disconnect", "wrapper"] {
        let f = fixture(&json!({"appPort":[8080], "containerEnv":{"KEY":"value"}}))?;
        let mut command = up(&f, "remote");
        if failure == "disconnect" {
            command.env("CREATE_EXIT", "255");
        } else {
            script(
                &f.0.join("mktemp"),
                "#!/bin/sh\necho wrapper-setup-denied >&2\nexit 1\n",
            )?;
        }
        let stderr = failed(&command.output()?)?;
        assert!(!stderr.contains("free it"), "{stderr}");
        assert!(
            stderr.contains(if failure == "disconnect" {
                "unreachable"
            } else {
                "wrapper-setup-denied"
            }),
            "{stderr}"
        );
        if failure == "wrapper" {
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}
