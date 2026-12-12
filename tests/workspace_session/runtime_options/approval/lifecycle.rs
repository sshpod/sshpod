use super::*;

#[test]
fn forbidden_checkout_changes_never_restart_a_stopped_container() -> Result<()> {
    for provider in ["local", "remote"] {
        for (property, value, setting) in [
            ("privileged", json!(true), "privileged"),
            ("capAdd", json!(["SYS_ADMIN"]), "cap-add:SYS_ADMIN"),
        ] {
            for action in ["up", "ssh"] {
                let f = namespace_fixture(json!([]))?;
                for command in ["up", "down"] {
                    let output = f
                        .command(provider)
                        .args([command, "demo", "--provider", provider])
                        .output()?;
                    ensure!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
                let mut document: Value =
                    serde_json::from_slice(&fs::read(f.0.join("project/.devcontainer.json"))?)?;
                document
                    .as_object_mut()
                    .context("document")?
                    .insert(property.into(), value.clone());
                fs::write(
                    f.0.join("project/.devcontainer.json"),
                    serde_json::to_vec(&document)?,
                )?;
                fs::write(f.0.join("operations"), "")?;
                let mut command = f.command(provider);
                command
                    .env("SHELL", "/bin/true")
                    .args([action, "demo", "--provider", provider]);
                if action == "ssh" {
                    command.arg("--start");
                }
                let output = command.output()?;
                assert!(!output.status.success(), "{provider} {action} {property}");
                let stderr = String::from_utf8(output.stderr)?;
                assert!(
                    stderr.contains(&format!(
                        "runtime setting {setting:?} is always rejected; approval cannot enable it."
                    )),
                    "{stderr}"
                );
                assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
                assert!(
                    !fs::read_to_string(f.0.join("operations"))?
                        .lines()
                        .any(|operation| operation == "start"),
                    "{provider} {action} {property} started the stopped container"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn creation_and_rebuild_checkpoints_preserve_grants_and_temporary_grants_expire() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!([]))?;
        let settings = f.0.join("sshpod/config.yaml");
        fs::write(
            &settings,
            fs::read_to_string(&settings)?
                .replace("type: local", "type: local\n    allow: [host-network]")
                .replace("type: ssh", "type: ssh\n    allow: [selinux-label-disable]"),
        )?;
        let initial: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
        let providers = initial.get("providers").context("providers")?;
        script(
            &f.0.join("custom podman"),
            &include_str!("../../../fixtures/podman-rebuild.sh").replace(
                "mkdir -p containers",
                "mkdir -p containers checkpoints\ncount=$(find checkpoints -type f | wc -l)\ncp \"$XDG_CONFIG_HOME/sshpod/config.yaml\" \"checkpoints/$count.yaml\"",
            ),
        )?;
        let ready = f.0.join("ready");
        let mut document: Value =
            serde_json::from_slice(&fs::read(f.0.join("project/.devcontainer.json"))?)?;
        document
            .as_object_mut()
            .context("document")?
            .insert("postCreateCommand".into(), json!(["test", "-f", ready]));
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&document)?,
        )?;
        let failed = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!failed.status.success());
        assert!(String::from_utf8(failed.stderr)?.contains("postCreateCommand"));
        let pending: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
        assert_eq!(pending.get("providers"), Some(providers));
        assert_eq!(
            pending.pointer(&format!("/workspaces/demo/targets/{provider}/pendingHook")),
            Some(&json!("postCreate"))
        );
        fs::write(ready, "")?;
        for command in ["up", "rebuild"] {
            let mut invocation = f.command(provider);
            invocation.args([command, "demo", "--provider", provider]);
            if command == "rebuild" {
                invocation.args(["--allow", "cap-add:NET_RAW"]);
            }
            let output = invocation.output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let saved: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
            assert_eq!(saved.get("providers"), Some(providers));
        }
        assert!(!f.0.join(format!("containers/{:064x}", 1)).exists());
        assert_eq!(
            fs::read_to_string(f.0.join(format!("containers/{:064x}/state", 2)))?,
            "running\n"
        );
        let mut saw_creation_checkpoint = false;
        let mut saw_rebuild_checkpoint = false;
        for snapshot in fs::read_dir(f.0.join("checkpoints"))? {
            let saved: Value = serde_saphyr::from_str(&fs::read_to_string(snapshot?.path())?)?;
            assert_eq!(saved.get("providers"), Some(providers));
            let target = saved
                .pointer(&format!("/workspaces/demo/targets/{provider}"))
                .context("target")?;
            saw_creation_checkpoint |= target.get("pendingHook").is_some();
            saw_rebuild_checkpoint |= target.get("rebuild").is_some();
        }
        assert!(
            saw_creation_checkpoint,
            "creation checkpoint was not observed"
        );
        assert!(
            saw_rebuild_checkpoint,
            "rebuild checkpoint was not observed"
        );
    }
    Ok(())
}
