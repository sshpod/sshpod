//! Creation policy exercised entirely through provider fixtures.

use super::*;

#[path = "approval/diagnostics.rs"]
mod diagnostics;
#[path = "approval/lifecycle.rs"]
mod lifecycle;

#[test]
fn forbidden_requests_stop_before_hooks_builds_creation_and_journaling() -> Result<()> {
    for provider in ["local", "remote"] {
        for (field, value, canonical) in [
            ("privileged", json!(true), "privileged"),
            ("capAdd", json!(["cap_all"]), "cap-add:ALL"),
            ("capAdd", json!(["SYS_ADMIN"]), "cap-add:SYS_ADMIN"),
            ("runArgs", json!(["--privileged=false"]), "privileged"),
            (
                "runArgs",
                json!(["--cap-add", "CAP_SYS_ADMIN"]),
                "cap-add:SYS_ADMIN",
            ),
        ] {
            for action in ["up", "rebuild", "ssh"] {
                let f = namespace_fixture(json!([]))?;
                let marker = f.0.join("initialize-ran");
                let mut document = json!({
                    "build":{"dockerfile":"Dockerfile"},
                    "initializeCommand":["touch", marker],
                });
                document
                    .as_object_mut()
                    .context("document")?
                    .insert(field.into(), value.clone());
                fs::write(
                    f.0.join("project/.devcontainer.json"),
                    serde_json::to_vec(&document)?,
                )?;
                if action == "rebuild" {
                    fs::write(f.0.join("state"), "running\n")?;
                    fs::write(f.0.join("fingerprint"), "v1:original")?;
                }
                let settings = f.0.join("sshpod/config.yaml");
                let before = fs::read(&settings)?;
                let mut command = f.command(provider);
                command.args([action, "demo", "--provider", provider]);
                if action == "ssh" {
                    command.arg("--start");
                }
                let output = command.output()?;
                assert!(!output.status.success());
                let text = String::from_utf8(output.stderr)?;
                assert!(
                    text.contains(&format!(
                    "runtime setting {canonical:?} is always rejected; approval cannot enable it."
                )),
                    "{provider} {action}: {text}"
                );
                assert!(!marker.exists());
                assert!(!f.0.join("create-args").exists());
                assert!(!f.0.join("build-args").exists());
                assert_eq!(
                    fs::read(settings)?,
                    before,
                    "must not save a replacement journal"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn one_run_grants_expire_without_changing_fingerprints_or_saved_state() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--userns=keep-id"]))?;
        let output = f
            .command(provider)
            .args([
                "up",
                "demo",
                "--provider",
                provider,
                "--allow",
                "host-network",
                "--allow",
                "cap-add:NET_RAW",
                "--allow",
                "cap-add:cap_net_raw",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(f.0.join("fingerprint"))?,
            "v1:07b167deed874068653fe26e2aa1b110bac434d987f490aa6a4fe2484c4190d0"
        );
        let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
        for grant in ["allow:", "host-network", "cap-add:NET_RAW"] {
            assert!(!saved.contains(grant), "{saved}");
        }
        for action in ["up", "down", "up"] {
            let output = f
                .command(provider)
                .args([action, "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let listed = f
            .command(provider)
            .args(["provider", "list", "--output", "json"])
            .output()?;
        let providers: Value = serde_json::from_slice(&listed.stdout)?;
        for item in providers.as_array().context("provider list")? {
            assert_eq!(item.get("allow"), Some(&json!([])));
        }
    }
    Ok(())
}

#[test]
fn unsupported_requests_are_not_enabled_or_reported_as_approved() -> Result<()> {
    let f = namespace_fixture(json!(["--network=bridge"]))?;
    let settings = f.0.join("sshpod/config.yaml");
    let configured = fs::read_to_string(&settings)?
        .replace("type: local", "type: local\n    allow: [host-network]");
    fs::write(settings, configured)?;
    for args in [
        vec!["check"],
        vec!["check", "--provider", "local"],
        vec![
            "up",
            "demo",
            "--provider",
            "local",
            "--allow",
            "host-network",
        ],
    ] {
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(&args)
            .output()?;
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?
        );
        assert!(
            text.contains("unsupported network mode; only literal host is supported"),
            "{text}"
        );
        assert!(!text.contains("Approved"), "{text}");
        assert!(!text.contains("Requires approval"), "{text}");
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn check_reports_literal_security_approval_with_deferred_namespace_and_compose_coverage()
-> Result<()> {
    let f = namespace_fixture(json!([
        "--userns=${localEnv:NS}",
        "--security-opt=label=disable"
    ]))?;
    let check = || -> Result<String> {
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["check"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let text = check()?;
    assert!(
        text.contains("Needs provider: runArgs variable resolution"),
        "{text}"
    );
    assert!(
        text.contains("Requires approval: selinux-label-disable"),
        "{text}"
    );
    assert!(!text.contains("Approved"));
    assert!(!f.0.join("operations").exists());
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace"}"#,
    )?;
    let text = check()?;
    assert!(
        text.contains(
            "Not covered: Compose service settings are not checked by the runtime approval policy"
        ),
        "{text}"
    );
    assert!(!f.0.join("operations").exists());
    Ok(())
}

#[test]
fn provider_listing_reports_only_each_providers_configured_grants() -> Result<()> {
    let f = namespace_fixture(json!([]))?;
    let path = f.0.join("sshpod/config.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path)?
            .replace(
                "type: local",
                "type: local\n    allow: [host-network, 'cap-add:cap_net_raw']",
            )
            .replace("type: ssh", "type: ssh\n    allow: [selinux-label-disable]"),
    )?;
    let text = f.command("local").args(["provider", "list"]).output()?;
    ensure!(text.status.success());
    let text = String::from_utf8(text.stdout)?;
    let local = text
        .lines()
        .find(|line| line.starts_with("local "))
        .context("local row")?;
    let remote = text
        .lines()
        .find(|line| line.starts_with("remote "))
        .context("remote row")?;
    assert!(local.contains("cap-add:NET_RAW, host-network"), "{local}");
    assert!(!local.contains("selinux-label-disable"));
    assert!(remote.contains("selinux-label-disable"), "{remote}");
    assert!(!remote.contains("host-network"));
    let json = f
        .command("local")
        .args(["provider", "list", "--output", "json"])
        .output()?;
    ensure!(json.status.success());
    let providers: Value = serde_json::from_slice(&json.stdout)?;
    assert_eq!(
        providers.pointer("/0/allow"),
        Some(&json!(["cap-add:NET_RAW", "host-network"]))
    );
    assert_eq!(
        providers.pointer("/1/allow"),
        Some(&json!(["selinux-label-disable"]))
    );
    Ok(())
}

#[test]
fn existing_workspace_operations_do_not_authorize_the_changed_checkout() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!([]))?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?
                .replace("    start|stop)", "    rm) rm state ;;\n    start|stop)"),
        )?;
        let created = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        let marker = f.0.join("initialize-ran");
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&json!({
                "image":"base",
                "privileged":true,
                "initializeCommand":["touch", marker],
            }))?,
        )?;
        for (action, arguments) in [
            ("status", vec![]),
            ("status", vec!["--output", "json"]),
            ("exec", vec!["--", "/bin/echo", "session-opened"]),
            ("ssh", vec![]),
            ("ssh", vec!["--start"]),
            ("down", vec![]),
            ("delete", vec![]),
        ] {
            let output = f
                .command(provider)
                .args([action, "demo", "--provider", provider])
                .args(arguments)
                .output()?;
            ensure!(
                output.status.success(),
                "{provider} {action}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if action == "exec" {
                assert_eq!(String::from_utf8(output.stdout)?, "session-opened\n");
            }
        }
        assert!(!marker.exists());
        assert!(!f.0.join("state").exists());
        let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
        assert!(!saved.contains("allow:"));
    }
    Ok(())
}
