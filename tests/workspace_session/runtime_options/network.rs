use super::security_options::write_config;
use super::*;

#[path = "network/relays.rs"]
mod relays;
#[path = "network/status.rs"]
mod status;

fn grant_provider(f: &Fixture, provider: &str) -> Result<()> {
    let path = f.0.join("sshpod/config.yaml");
    let transport = if provider == "local" { "local" } else { "ssh" };
    fs::write(
        &path,
        fs::read_to_string(&path)?.replace(
            &format!("type: {transport}"),
            &format!("type: {transport}\n    allow: [host-network]"),
        ),
    )?;
    Ok(())
}

#[test]
fn check_with_provider_reports_approved_host_network() -> Result<()> {
    let f = Fixture::new()?;
    grant_provider(&f, "local")?;
    write_config(&f, &json!({"runArgs":["--network=host"]}))?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.replace("'--version ')", "'info ') exit 0;;\n'--version ')"),
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check", "--provider", "local"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("Approved by provider \"local\": host-network"),
        "{text}"
    );
    assert!(!text.contains("Requires approval: host-network"), "{text}");
    Ok(())
}

#[test]
fn host_network_forward_ports_stop_up_and_rebuild_before_side_effects() -> Result<()> {
    for provider in ["local", "remote"] {
        for action in ["up", "rebuild"] {
            let f = namespace_fixture(Value::Null)?;
            let marker = f.0.join("initialize-ran");
            write_config(
                &f,
                &json!({
                    "runArgs":["--network=host"],
                    "forwardPorts":[8080],
                    "initializeCommand":["touch", marker],
                }),
            )?;
            if action == "rebuild" {
                fs::write(f.0.join("state"), "running\n")?;
                fs::write(f.0.join("fingerprint"), "v1:original")?;
            }
            let settings = f.0.join("sshpod/config.yaml");
            let before = fs::read(&settings)?;
            let output = f
                .command(provider)
                .args([
                    action,
                    "demo",
                    "--provider",
                    provider,
                    "--allow",
                    "host-network",
                ])
                .output()?;
            assert!(!output.status.success());
            let error = String::from_utf8(output.stderr)?;
            assert!(
                error.contains("/forwardPorts"),
                "{provider} {action}: {error}"
            );
            assert!(error.contains("host-network"), "{error}");
            assert!(!marker.exists());
            assert!(!f.0.join("create-args").exists());
            let operations = f.0.join("operations");
            if operations.exists() {
                assert!(
                    !fs::read_to_string(operations)?
                        .lines()
                        .any(|op| matches!(op, "create" | "rename" | "stop" | "start" | "rm"))
                );
            }
            assert_eq!(
                fs::read(settings)?,
                before,
                "must not save a rebuild journal"
            );
        }
    }
    Ok(())
}

#[test]
fn host_network_approval_precedes_initialization_build_create_and_journal() -> Result<()> {
    for provider in ["local", "remote"] {
        for grant in ["missing", "provider", "one-run"] {
            let f = namespace_fixture(Value::Null)?;
            let marker = f.0.join("initialize-ran");
            write_config(
                &f,
                &json!({
                    "build":{"dockerfile":"Dockerfile"}, "runArgs":["--network=host"],
                    "allow":["host-network"], "initializeCommand":["touch",marker]
                }),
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
            if grant == "provider" {
                grant_provider(&f, provider)?;
            }
            let path = f.0.join("sshpod/config.yaml");
            let before = fs::read(&path)?;
            let mut command = f.command(provider);
            command.args(["up", "demo", "--provider", provider]);
            if grant == "one-run" {
                command.args(["--allow", "host-network"]);
            }
            let output = command.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(
                output.status.success(),
                grant != "missing",
                "{provider} {grant}: {stderr}"
            );
            if grant == "missing" {
                assert!(stderr.contains("--allow host-network"), "{stderr}");
                assert!(
                    stderr.contains(&format!("providers.{provider}.allow")),
                    "{stderr}"
                );
                assert!(!marker.exists());
                assert!(!f.0.join("build-args").exists());
                assert!(!f.0.join("create-args").exists());
                assert_eq!(fs::read(&path)?, before);
            } else {
                assert!(marker.exists());
                assert!(f.0.join("build-args").exists());
                let args = fs::read_to_string(f.0.join("create-args"))?;
                assert_eq!(args.lines().filter(|arg| *arg == "--network").count(), 1);
                assert!(
                    args.lines()
                        .collect::<Vec<_>>()
                        .windows(3)
                        .any(|args| args == ["--network", "host", "--entrypoint"])
                );
                assert!(
                    !args
                        .lines()
                        .any(|arg| matches!(arg, "-p" | "--publish" | "-P" | "--publish-all"))
                );
                assert!(
                    stderr.contains(&format!(
                        "Approved runtime setting for provider {provider:?}: host-network"
                    )),
                    "{stderr}"
                );
                if grant == "one-run" {
                    assert!(!fs::read_to_string(path)?.contains("allow:"));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn ssh_start_requires_provider_grant_and_reuse_survives_revocation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--network=host"]))?;
        let denied = f
            .command(provider)
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        assert!(!denied.status.success());
        assert!(
            String::from_utf8(denied.stderr)?
                .contains("rerun with sshpod up ... --allow host-network")
        );
        assert!(!f.0.join("create-args").exists());
        grant_provider(&f, provider)?;
        let output = f
            .command(provider)
            .env("SHELL", "/bin/true")
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let fingerprint = fs::read_to_string(f.0.join("fingerprint"))?;
        let settings = f.0.join("sshpod/config.yaml");
        // Lifecycle persistence formats the provider grants as a YAML list.
        let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
        config
            .get_mut("providers")
            .and_then(|p| p.get_mut(provider))
            .and_then(Value::as_object_mut)
            .context("provider")?
            .remove("allow");
        fs::write(settings, serde_saphyr::to_string(&config)?)?;
        write_namespace(&f, json!(["--network", "host"]))?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            fs::write(f.0.join("operations"), "")?;
            let resumed = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                resumed.status.success(),
                "{}",
                String::from_utf8_lossy(&resumed.stderr)
            );
            assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
            assert!(
                !fs::read_to_string(f.0.join("operations"))?
                    .lines()
                    .any(|op| op == "create")
            );
        }
    }
    Ok(())
}

#[test]
fn network_drift_both_ways_requires_rebuild_and_denial_has_no_side_effects() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        script(
            &f.0.join("custom podman"),
            &include_str!("../../fixtures/podman-rebuild.sh").replace(
                "case \"$1\" in",
                "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in",
            ),
        )?;
        let mut fingerprints = Vec::new();
        for (sequence, args) in [
            (1, json!([])),
            (2, json!(["--network=host"])),
            (3, json!([])),
        ] {
            write_config(&f, &json!({"runArgs":args}))?;
            if sequence > 1 {
                let drift = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                assert!(!drift.status.success());
                assert!(String::from_utf8(drift.stderr)?.contains("configuration drift"));
            }
            if sequence == 2 {
                let path = f.0.join("sshpod/config.yaml");
                let before = fs::read(&path)?;
                let marker = f.0.join("initialize-ran");
                write_config(
                    &f,
                    &json!({
                        "runArgs":args, "initializeCommand":["touch",marker]
                    }),
                )?;
                fs::write(f.0.join("operations"), "")?;
                let denied = f
                    .command(provider)
                    .args(["rebuild", "demo", "--provider", provider])
                    .output()?;
                assert!(!denied.status.success());
                assert!(String::from_utf8(denied.stderr)?.contains("--allow host-network"));
                assert_eq!(fs::read(path)?, before);
                assert!(!marker.exists());
                assert!(
                    !fs::read_to_string(f.0.join("operations"))?
                        .lines()
                        .any(|op| matches!(
                            op,
                            "build" | "create" | "rename" | "stop" | "start" | "rm"
                        ))
                );
            }
            let action = if sequence == 1 { "up" } else { "rebuild" };
            let mut command = f.command(provider);
            command.args([action, "demo", "--provider", provider]);
            if sequence == 2 {
                command.args(["--allow", "host-network"]);
            }
            let output = command.output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let container = f.0.join(format!("containers/{sequence:064x}"));
            fingerprints.push(fs::read_to_string(container.join("fingerprint"))?);
            let argv = fs::read_to_string(container.join("create-args"))?;
            assert_eq!(argv.lines().any(|arg| arg == "--network"), sequence == 2);
        }
        assert_eq!(fingerprints.first(), fingerprints.get(2));
        assert_ne!(fingerprints.first(), fingerprints.get(1));
    }
    Ok(())
}

#[test]
fn legacy_fingerprintless_container_is_reused_without_applying_host_mode() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--network=host"]))?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?
                .replace(r#","sshpod.fingerprint":"%s""#, "")
                .replace(r#" "$(cat fingerprint)""#, ""),
        )?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8(output.stderr)?.contains("compatibility could not be verified")
            );
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn check_reports_host_with_pending_namespace_and_port_conflicts() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    for (ports, valid) in [(json!([]), true), (json!([8080]), false)] {
        write_config(
            &f,
            &json!({
                "runArgs":["--network=host","--userns=${localEnv:NS}"], "forwardPorts":ports
            }),
        )?;
        let checked = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["check"])
            .output()?;
        assert_eq!(checked.status.success(), valid);
        let text = format!(
            "{}{}",
            String::from_utf8(checked.stdout)?,
            String::from_utf8(checked.stderr)?
        );
        assert!(
            text.contains(if valid {
                "Requires approval: host-network"
            } else {
                "/forwardPorts"
            }),
            "{text}"
        );
    }
    write_config(&f, &json!({"runArgs":["--network=host"],"appPort":[8080]}))?;
    let output = f
        .command("local")
        .args([
            "up",
            "demo",
            "--provider",
            "local",
            "--allow",
            "host-network",
        ])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("appPort"));
    assert!(!f.0.join("create-args").exists());
    Ok(())
}
