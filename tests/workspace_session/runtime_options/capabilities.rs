use super::*;

pub(super) fn write_config(f: &Fixture, settings: &Value) -> Result<()> {
    let mut document = json!({
        "image":"base", "workspaceFolder":"/workspace",
        "workspaceMount":"type=bind,source=/src,target=/workspace",
    });
    document
        .as_object_mut()
        .context("document")?
        .extend(settings.as_object().context("settings")?.clone());
    if document.get("build").is_some() {
        document
            .as_object_mut()
            .context("document")?
            .remove("image");
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&document)?,
    )?;
    Ok(())
}

pub(super) fn grant(f: &Fixture, provider: &str, entries: Value) -> Result<()> {
    let path = f.0.join("sshpod/config.yaml");
    let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&path)?)?;
    config
        .pointer_mut(&format!("/providers/{provider}"))
        .context("provider")?
        .as_object_mut()
        .context("provider object")?
        .insert("allow".into(), entries);
    fs::write(path, serde_saphyr::to_string(&config)?)?;
    Ok(())
}

#[test]
fn sole_interpolated_argument_cannot_select_capability_or_privileged_options() -> Result<()> {
    for provider in ["local", "remote"] {
        for value in ["--cap-add=NET_RAW", "--privileged"] {
            let f = namespace_fixture(json!(["${localEnv:X}"]))?;
            grant(&f, provider, json!(["cap-add:NET_RAW"]))?;
            let output = f
                .command(provider)
                .env("X", value)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert!(!output.status.success(), "{provider} {value}: {stderr}");
            assert!(stderr.contains("runArgs[0]"), "{stderr}");
            assert!(stderr.contains("invalid resolved value"), "{stderr}");
            assert!(!f.0.join("create-args").exists());
            assert!(!f.0.join("state").exists());
        }
    }
    Ok(())
}

#[test]
fn approved_capability_does_not_allow_management_arguments_or_option_misspellings() -> Result<()> {
    for provider in ["local", "remote"] {
        for extra in [
            vec!["--name=x"],
            vec!["--name", "x"],
            vec!["--rm"],
            vec!["--rm=true"],
            vec!["-d"],
            vec!["--detach"],
            vec!["--detach=true"],
            vec!["--entrypoint=/bin/sh"],
            vec!["--entrypoint", "/bin/sh"],
            vec!["--user=root"],
            vec!["--user", "root"],
            vec!["-u", "root"],
            vec!["-uroot"],
            vec!["--label=sshpod.workspace=x"],
            vec!["--label", "sshpod.workspace=x"],
            vec!["-l", "sshpod.workspace=x"],
            vec!["-lsshpod.workspace=x"],
            vec!["--privileged=true"],
            vec!["--privileged", "true"],
            vec!["--networking=host"],
            vec!["--networking", "host"],
            vec!["-v", "/:/host"],
            vec!["-v/:/host"],
            vec!["-dv", "/:/host"],
            vec!["--mount=type=bind,source=/,target=/host"],
            vec!["--mount", "type=bind,source=/,target=/host"],
            vec!["--Cap-Add=NET_RAW"],
            vec!["--cap-addNET_RAW"],
            vec!["-cap-add=NET_RAW"],
        ] {
            let mut args = vec!["--cap-add=NET_RAW"];
            args.extend_from_slice(&extra);
            let f = namespace_fixture(json!(args))?;
            grant(&f, provider, json!(["cap-add:NET_RAW"]))?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert!(!output.status.success(), "{provider} {extra:?}: {stderr}");
            assert!(stderr.contains("runArgs[1]"), "{extra:?}: {stderr}");
            assert!(
                stderr.contains(
                    if extra
                        .first()
                        .context("runtime argument")?
                        .starts_with("--privileged")
                    {
                        "always rejected; approval cannot enable it."
                    } else {
                        "unknown runtime option"
                    }
                ),
                "{extra:?}: {stderr}"
            );
            assert!(!f.0.join("create-args").exists(), "{extra:?}");
            assert!(!f.0.join("state").exists(), "{extra:?}");
        }
    }
    Ok(())
}

#[test]
fn creation_authorizes_each_explicit_capability_before_hooks_build_or_create() -> Result<()> {
    for provider in ["local", "remote"] {
        for source in ["missing", "provider", "one-run"] {
            let f = namespace_fixture(Value::Null)?;
            let marker = f.0.join("initialize-ran");
            write_config(
                &f,
                &json!({
                    "build":{"dockerfile":"Dockerfile"}, "capAdd":["net_raw","CAP_CHOWN"],
                    "runArgs":["--cap-add=CAP_NET_RAW", "--cap-add","chown"],
                    "allow":["cap-add:NET_RAW","cap-add:CHOWN"],
                    "initializeCommand":["touch",marker],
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
            if source == "provider" {
                grant(&f, provider, json!(["cap-add:NET_RAW", "cap-add:CHOWN"]))?;
            }
            let config = f.0.join("sshpod/config.yaml");
            let before = fs::read(&config)?;
            let mut command = f.command(provider);
            command.args(["up", "demo", "--provider", provider]);
            if source == "one-run" {
                command.args(["--allow", "cap-add:NET_RAW", "--allow", "cap-add:CHOWN"]);
            }
            let output = command.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(
                output.status.success(),
                source != "missing",
                "{provider} {source}: {stderr}"
            );
            if source == "missing" {
                assert!(stderr.contains("--allow cap-add:NET_RAW"), "{stderr}");
                assert!(stderr.contains("--allow cap-add:CHOWN"), "{stderr}");
                assert!(stderr.contains(&format!("providers.{provider}.allow")));
                assert!(!marker.exists());
                assert!(!f.0.join("create-args").exists());
                assert!(!f.0.join("build-args").exists());
                assert_eq!(fs::read(config)?, before);
            } else {
                assert!(marker.exists());
                assert!(f.0.join("build-args").exists());
                let args = fs::read_to_string(f.0.join("create-args"))?;
                let args: Vec<_> = args.lines().collect();
                let capabilities: Vec<_> = args
                    .windows(2)
                    .take_while(|pair| pair.first() != Some(&"--entrypoint"))
                    .filter(|pair| pair.first() == Some(&"--cap-add"))
                    .filter_map(|pair| pair.get(1).copied())
                    .collect();
                assert_eq!(capabilities, ["CHOWN", "NET_RAW"]);
                assert_eq!(args.iter().filter(|arg| **arg == "--cap-add").count(), 2);
                assert!(stderr.contains("Approved runtime setting"));
            }
        }
    }
    Ok(())
}

#[test]
fn ssh_start_uses_provider_grants_and_attach_specific_approval_message() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        let marker = f.0.join("initialize-ran");
        write_config(
            &f,
            &json!({"capAdd":["NET_RAW"], "initializeCommand":["touch",marker]}),
        )?;
        let path = f.0.join("sshpod/config.yaml");
        let before = fs::read(&path)?;
        let denied = f
            .command(provider)
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        assert!(!denied.status.success());
        let stderr = String::from_utf8(denied.stderr)?;
        assert!(
            stderr.contains("rerun with sshpod up ... --allow cap-add:NET_RAW"),
            "{stderr}"
        );
        assert!(!marker.exists());
        assert!(!f.0.join("create-args").exists());
        assert_eq!(fs::read(&path)?, before);
        grant(&f, provider, json!(["cap-add:NET_RAW"]))?;
        let created = f
            .command(provider)
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        assert!(marker.exists());
        assert!(
            fs::read_to_string(f.0.join("create-args"))?
                .lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| pair == ["--cap-add", "NET_RAW"])
        );
    }
    Ok(())
}

fn created_fixture(provider: &str) -> Result<Fixture> {
    let f = namespace_fixture(Value::Null)?;
    script(
        &f.0.join("custom podman"),
        &include_str!("../../fixtures/podman-rebuild.sh").replace(
            "case \"$1\" in",
            "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in",
        ),
    )?;
    write_config(&f, &json!({"capAdd":["NET_RAW"]}))?;
    grant(&f, provider, json!(["cap-add:NET_RAW"]))?;
    let created = f
        .command(provider)
        .args(["up", "demo", "--provider", provider])
        .output()?;
    ensure!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    grant(&f, provider, json!([]))?;
    Ok(f)
}

#[test]
fn revocation_preserves_reuse_of_equivalent_capability_requests() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = created_fixture(provider)?;
        let old = f.0.join(format!("containers/{:064x}", 1));
        let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
        write_config(
            &f,
            &json!({"capAdd":["cap_net_raw"],"runArgs":["--cap-add","net_raw"]}),
        )?;
        for state in ["running", "exited"] {
            fs::write(old.join("state"), state)?;
            fs::write(f.0.join("operations"), "")?;
            let reused = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(reused.stderr)?;
            ensure!(reused.status.success(), "{stderr}");
            assert!(stderr.contains("Elevated runtime settings in effect: cap-add:NET_RAW"));
            assert!(
                !fs::read_to_string(f.0.join("operations"))?
                    .lines()
                    .any(|op| op == "create")
            );
            assert_eq!(fs::read_to_string(old.join("fingerprint"))?, fingerprint);
        }
    }
    Ok(())
}

#[test]
fn removing_the_last_capability_reports_drift_without_replacing_the_container() -> Result<()> {
    for provider in ["local", "remote"] {
        for settings in [json!({"capAdd":[]}), json!({})] {
            let f = created_fixture(provider)?;
            let old = f.0.join(format!("containers/{:064x}", 1));
            let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
            write_config(&f, &settings)?;
            fs::write(f.0.join("operations"), "")?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert!(!output.status.success(), "{provider} {settings}: {stderr}");
            assert!(stderr.contains("configuration drift"), "{stderr}");
            assert_eq!(fs::read_to_string(old.join("fingerprint"))?, fingerprint);
            assert_eq!(fs::read_dir(f.0.join("containers"))?.count(), 1);
            assert!(
                !fs::read_to_string(f.0.join("operations"))?
                    .lines()
                    .any(|op| matches!(op, "create" | "start" | "stop" | "rename" | "rm"))
            );
        }
    }
    Ok(())
}

#[test]
fn capability_set_changes_require_approved_rebuild() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = created_fixture(provider)?;
        let old = f.0.join(format!("containers/{:064x}", 1));
        let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
        write_config(&f, &json!({"capAdd":["NET_RAW","CHOWN"]}))?;
        let drift = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!drift.status.success());
        assert!(String::from_utf8(drift.stderr)?.contains("configuration drift"));
        let marker = f.0.join("initialize-ran");
        write_config(
            &f,
            &json!({"capAdd":["NET_RAW","CHOWN"],"initializeCommand":["touch",marker]}),
        )?;
        let path = f.0.join("sshpod/config.yaml");
        let before = fs::read(&path)?;
        fs::write(f.0.join("operations"), "")?;
        let denied = f
            .command(provider)
            .args([
                "rebuild",
                "demo",
                "--provider",
                provider,
                "--allow",
                "cap-add:NET_RAW",
            ])
            .output()?;
        assert!(!denied.status.success());
        assert!(String::from_utf8(denied.stderr)?.contains("--allow cap-add:CHOWN"));
        assert!(!marker.exists());
        assert_eq!(fs::read(path)?, before);
        assert!(
            !fs::read_to_string(f.0.join("operations"))?
                .lines()
                .any(|op| matches!(op, "create" | "build" | "start" | "stop" | "rename" | "rm"))
        );
        let rebuilt = f
            .command(provider)
            .args([
                "rebuild",
                "demo",
                "--provider",
                provider,
                "--allow",
                "cap-add:NET_RAW",
                "--allow",
                "cap-add:CHOWN",
            ])
            .output()?;
        ensure!(
            rebuilt.status.success(),
            "{}",
            String::from_utf8_lossy(&rebuilt.stderr)
        );
        assert!(marker.exists());
        assert!(!old.exists());
        assert_ne!(
            fs::read_to_string(f.0.join(format!("containers/{:064x}/fingerprint", 2)))?,
            fingerprint
        );
        write_config(&f, &json!({"capAdd":[]}))?;
        let removed = f
            .command(provider)
            .args(["rebuild", "demo", "--provider", provider])
            .output()?;
        ensure!(
            removed.status.success(),
            "{}",
            String::from_utf8_lossy(&removed.stderr)
        );
        assert!(
            !fs::read_to_string(f.0.join("create-args"))?
                .lines()
                .any(|arg| arg == "--cap-add")
        );
    }
    Ok(())
}

#[test]
fn compose_with_only_forbidden_capabilities_reports_exact_check_output() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace","capAdd":["SYS_ADMIN"]}"#,
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)?,
        concat!(
            "Dev Container: \".devcontainer.json\"\n",
            "Unsupported: /capAdd/0 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.\n",
            "userEnvProbe: loginInteractiveShell (default)\n",
            "Image metadata is not applied to Compose workspaces.\n",
            "automatic user mapping is not applied to Compose workspaces yet\n",
            "Not covered: Compose service settings are not checked by the runtime approval policy\n",
            "Needs provider: Compose files, resolved services, and Podman Compose backend\n",
        )
    );
    assert_eq!(
        String::from_utf8(output.stderr)?,
        "Error: unsupported Dev Container settings\n"
    );
    Ok(())
}

#[test]
fn check_reports_pending_capabilities_and_compose_excludes_approval() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    write_config(
        &f,
        &json!({
            "capAdd":["NET_RAW","CHOWN"], "securityOpt":["label=disable"],
            "runArgs":["--userns=${localEnv:NS}"],
        }),
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    for setting in ["cap-add:CHOWN", "cap-add:NET_RAW", "selinux-label-disable"] {
        assert!(
            stdout.contains(&format!("Requires approval: {setting}")),
            "{stdout}"
        );
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace","capAdd":["NET_RAW"]}"#,
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?
    );
    assert!(text.contains("Unsupported: capAdd"), "{text}");
    assert!(!text.contains("Requires approval: cap-add:NET_RAW"));
    Ok(())
}
