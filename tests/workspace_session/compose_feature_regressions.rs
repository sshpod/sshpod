//! Regressions for the saved binding, builder boundary, and failure cleanup.
use super::*;

pub(super) fn configuration(f: &Fixture) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        f.0.join("project/.devcontainer/devcontainer.json"),
    )?)?)
}

pub(super) fn set(value: &mut Value, field: &str, replacement: Value) -> Result<()> {
    value
        .as_object_mut()
        .context("object")?
        .insert(field.into(), replacement);
    Ok(())
}

pub(super) fn clear_execution(f: &Fixture) -> Result<()> {
    for name in [
        "project/trace",
        "compose-up-args",
        "exec-args",
        "compose-exec-args",
        "user-env-probes",
    ] {
        let path = f.0.join(name);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[test]
fn removing_features_from_a_saved_binding_blocks_container_hooks_and_compose_up() -> Result<()> {
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "initializeCommand",
        json!("echo host >> initialized"),
    )?;
    configure(&f, &config)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    clear_execution(&f)?;
    set(&mut config, "features", json!({}))?;
    configure(&f, &config)?;
    denied(&f, "configuration drift")?;
    assert_eq!(
        fs::read_to_string(f.0.join("project/initialized"))?,
        "host\nhost\n"
    );
    Ok(())
}

#[test]
fn initialize_can_generate_inputs_before_model_resolution_and_build() -> Result<()> {
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "initializeCommand",
        json!("echo generated > initialized"),
    )?;
    configure(&f, &config)?;
    model(&f, &json!({"image":"alpine"}))?;
    fs::write(
        f.0.join("compose-model-script"),
        "test -f \"$HOME/project/initialized\" || exit 98\ncat \"$HOME/compose-model\"\n",
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert!(f.0.join("feature-build-config").exists());
    Ok(())
}

#[test]
fn inconsistent_feature_bindings_fail_before_any_probe_hook_or_exec() -> Result<()> {
    for image in [None, Some(json!("short")), Some(json!("A".repeat(64)))] {
        let f = fixture()?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        clear_execution(&f)?;
        let path = f.0.join("sshpod/config.yaml");
        let mut settings: Value = serde_saphyr::from_str(&fs::read_to_string(&path)?)?;
        let state = settings
            .pointer_mut("/targetOptions/demo/local/compose")
            .and_then(Value::as_object_mut)
            .context("saved state")?;
        if let Some(image) = image {
            state.insert("feature_image".into(), image);
        } else {
            state.remove("feature_image");
        }
        fs::write(path, serde_saphyr::to_string(&settings)?)?;
        script(
            &f.0.join("custom podman"),
            "#!/bin/sh\necho probe > \"$HOME/unexpected-probe\"\nexit 96\n",
        )?;
        for command in ["ssh", "exec", "up"] {
            let output = workspace_command(
                &f,
                "local",
                command,
                if command == "exec" {
                    &["--", "true"]
                } else {
                    &[]
                },
            )?;
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("invalid Compose state"));
        }
        assert!(!f.0.join("unexpected-probe").exists());
        assert!(!f.0.join("project/trace").exists());
    }
    Ok(())
}

#[test]
fn all_container_transports_fail_before_inspect_pull_or_build() -> Result<()> {
    for transport in [
        "docker",
        "docker-archive",
        "docker-daemon",
        "oci",
        "oci-archive",
        "dir",
        "containers-storage",
        "sif",
        "ostree",
        "atomic",
        "tarball",
    ] {
        for suffix in ["tag", "/tmp/image", "//registry.example/app"] {
            // `docker:<tag>` names the Docker Hub image `docker`, not a transport.
            if (transport, suffix) == ("docker", "tag") {
                continue;
            }
            let f = fixture()?;
            model(
                &f,
                &json!({"image":format!("{transport}:{suffix}"), "pull_policy":"always"}),
            )?;
            denied(&f, "image reference")?;
            assert!(!f.0.join("feature-events").exists());
        }
    }
    for (reference, accepted) in [
        ("REGISTRY.Example:5000/team/app:Tag", true),
        ("docker:27-dind", true),
        ("REGISTRY.Example/Team/app", false),
        ("team/App", false),
    ] {
        let f = fixture()?;
        model(&f, &json!({"image":reference}))?;
        if accepted {
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
        } else {
            denied(&f, "image reference")?;
        }
    }
    Ok(())
}

#[test]
fn quoted_feature_metadata_preserves_session_user_and_overrides_across_up() -> Result<()> {
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(&mut config, "remoteUser", json!("dev"))?;
    configure(&f, &config)?;
    let note = "Dev's \"guide\" at C:\\docs\ncafé";
    let feature = json!({"id":FEATURE,"customizations":{"example":{"note":note}}});
    let selectors = json!({"containerUser":"root","remoteUser":"dev"});
    installed(&f, &[feature, selectors])?;

    for restart in [false, false, true] {
        if restart {
            succeeded(workspace_command(&f, "local", "down", &[])?)?;
        }
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        let overlay: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
        assert_eq!(
            overlay.pointer("/services/app/environment/COST"),
            Some(&json!("$$42"))
        );
        fs::write(f.0.join("compose-exec-args"), "")?;
        succeeded(workspace_command(&f, "local", "exec", &["--", "true"])?)?;
        let args = fs::read_to_string(f.0.join("compose-exec-args"))?;
        assert!(args.contains("\n--user\ndev\n"), "{args}");
    }
    Ok(())
}

#[test]
fn truncated_feature_label_stops_compose_before_startup() -> Result<()> {
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(&mut config, "remoteUser", json!("dev"))?;
    configure(&f, &config)?;
    let label = format!(r#"[{{"id":"{FEATURE}","customizations":{{"note":"Dev's guide"#);
    fs::write(
        f.0.join("feature-inspection"),
        json!([BUILT, label, "root"]).to_string(),
    )?;
    denied(
        &f,
        "malformed devcontainer.metadata in Compose Feature image",
    )
}

#[test]
fn explicit_installation_selectors_override_inherited_metadata_and_image_groups() -> Result<()> {
    for (compose_user, explicit, expected) in [
        (None, None, "1234"),
        (Some("2345:3456"), None, "2345"),
        (Some("ignored"), Some("chosen:group"), "chosen"),
    ] {
        let f = fixture()?;
        let inherited = json!({"containerUser":"inherited", "remoteUser":"inherited"});
        fs::write(
            f.0.join("base-inspection"),
            serde_json::to_vec(&json!([BASE, inherited.to_string(), "1234:4567"]))?,
        )?;
        // The builder restores the base image's process user after installing.
        fs::write(
            f.0.join("feature-inspection"),
            serde_json::to_vec(&json!([
                BUILT,
                json!([inherited,{"id":FEATURE}]).to_string(),
                "1234:4567"
            ]))?,
        )?;
        let mut service = json!({"image":"alpine"});
        if let Some(user) = compose_user {
            set(&mut service, "user", json!(user))?;
        }
        model(&f, &service)?;
        let mut config = configuration(&f)?;
        if let Some(user) = explicit {
            set(&mut config, "containerUser", json!(user))?;
        }
        configure(&f, &config)?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        let build: Value = serde_json::from_slice(&fs::read(f.0.join("feature-build-config"))?)?;
        assert_eq!(build.get("containerUser"), Some(&json!(expected)));
        assert_eq!(build.get("remoteUser"), Some(&json!(expected)));
        if let Some(user) = explicit {
            let override_file: Value =
                serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
            assert_eq!(
                override_file.pointer("/services/app/user"),
                Some(&json!(user))
            );
        }
    }
    Ok(())
}

#[test]
fn a_build_that_changes_the_image_process_user_fails_before_startup() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("base-inspection"),
        serde_json::to_vec(&json!([BASE, null, "1234"]))?,
    )?;
    denied(&f, "changed the image process user")?;
    Ok(())
}

#[test]
fn accepted_options_reach_the_actual_installer_literally() -> Result<()> {
    for value in [
        "",
        "plain",
        "spaces and 'single quotes'; & | < > ( ) * ? ~ # !",
        "café ☃",
    ] {
        let f = fixture()?;
        let mut config = configuration(&f)?;
        set(&mut config, "features", json!({FEATURE:{"choice":value}}))?;
        set(&mut config, "containerUser", json!("user.name:group"))?;
        set(&mut config, "remoteUser", json!("remote-user"))?;
        configure(&f, &config)?;
        fs::write(
            f.0.join("install.sh"),
            "printf '%s' \"$CHOICE\" > \"$HOME/installed-value\"\nprintf '%s\\n' \"$_CONTAINER_USER\" \"$_REMOTE_USER\" > \"$HOME/installed-users\"\n",
        )?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        assert_eq!(fs::read_to_string(f.0.join("installed-value"))?, value);
        assert_eq!(
            fs::read_to_string(f.0.join("installed-users"))?,
            "user.name\nremote-user\n"
        );
    }
    Ok(())
}

#[test]
fn rejected_options_and_users_never_reach_the_builder() -> Result<()> {
    for value in [
        "bad$VALUE",
        "bad`id`",
        "bad\"quote",
        "bad\\slash",
        "bad\nline",
        "bad\tcontrol",
        "bad\u{7f}",
        "bad\u{85}",
    ] {
        for field in ["choice", "containerUser", "remoteUser", "Compose user"] {
            let f = fixture()?;
            let mut config = configuration(&f)?;
            match field {
                "choice" => set(&mut config, "features", json!({FEATURE:{"choice":value}}))?,
                "Compose user" => model(&f, &json!({"image":"alpine", "user":value}))?,
                _ => set(&mut config, field, json!(value))?,
            }
            configure(&f, &config)?;
            denied(&f, field)?;
            assert!(!f.0.join("feature-build-config").exists());
            assert!(!f.0.join("feature-events").exists());
        }
    }
    Ok(())
}

#[test]
fn attach_mismatch_and_restart_post_start_mismatch_run_no_container_hooks() -> Result<()> {
    for restart in [false, true] {
        let f = fixture()?;
        let mut config = configuration(&f)?;
        set(
            &mut config,
            "postAttachCommand",
            json!("echo attach >> trace"),
        )?;
        configure(&f, &config)?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        if restart {
            succeeded(workspace_command(&f, "local", "down", &[])?)?;
        }
        clear_execution(&f)?;
        fs::write(
            f.0.join(if restart {
                "wrong-after-start"
            } else {
                "wrong-container-image"
            }),
            serde_json::to_vec(BASE)?,
        )?;
        let output = workspace_command(&f, "local", if restart { "up" } else { "ssh" }, &[])?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("differs from the recorded Feature image")
        );
        assert!(!f.0.join("project/trace").exists());
        assert!(!f.0.join("user-env-probes").exists());
        assert!(!f.0.join("exec-args").exists());
        assert_eq!(f.0.join("compose-up-args").exists(), restart);
    }
    Ok(())
}

#[test]
fn pruned_restart_image_fails_tag_restoration_without_starting() -> Result<()> {
    let f = fixture()?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    succeeded(workspace_command(&f, "local", "down", &[])?)?;
    clear_execution(&f)?;
    fs::remove_file(f.0.join("feature-present"))?;
    fs::write(f.0.join("feature-tags"), "")?;
    denied(&f, "private Compose Feature image tag")?;
    Ok(())
}

#[test]
fn failed_pre_start_tag_and_replaced_fingerprint_leave_no_private_tags() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("changed-model"),
        serde_json::to_vec(&json!({"services":{"app":{"image":"changed"},"db":{}}}))?,
    )?;
    denied(&f, "model changed")?;
    assert_eq!(fs::read_to_string(f.0.join("feature-tags"))?, "");
    fs::remove_file(f.0.join("changed-model"))?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    // Simulate resources removed independently; the saved fingerprint still owns its tag.
    fs::remove_file(f.0.join("compose-state"))?;
    clear_execution(&f)?;
    let mut config = configuration(&f)?;
    set(&mut config, "features", json!({FEATURE:{"choice":"new"}}))?;
    configure(&f, &config)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let tags = fs::read_to_string(f.0.join("feature-tags"))?;
    assert_eq!(
        tags.lines()
            .filter(|tag| tag.starts_with("localhost/sshpod-compose-"))
            .count(),
        1
    );
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("feature-tags"))?, "");
    Ok(())
}

#[test]
fn delete_accepts_absent_tag_and_retains_state_on_untag_failure() -> Result<()> {
    for failure in [false, true] {
        let f = fixture()?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        if failure {
            fs::write(f.0.join("fail-untag"), "")?;
        } else {
            fs::write(f.0.join("feature-tags"), "")?;
        }
        let output = workspace_command(&f, "local", "delete", &[])?;
        assert_eq!(output.status.success(), !failure);
        if failure {
            let saved: Value =
                serde_saphyr::from_str(&fs::read_to_string(f.0.join("sshpod/config.yaml"))?)?;
            assert!(
                saved
                    .pointer("/targetOptions/demo/local/compose")
                    .is_some_and(Value::is_object)
            );
            fs::remove_file(f.0.join("fail-untag"))?;
            succeeded(workspace_command(&f, "local", "delete", &[])?)?;
        }
    }
    Ok(())
}

#[test]
fn model_failures_withhold_output_and_start_nothing() -> Result<()> {
    for body in [
        "echo private-property-value; echo private-property-value >&2; exit 9",
        "echo private-property-value",
        "printf '%16777217s' x",
        "printf '%16777217s' x >&2",
    ] {
        let f = fixture()?;
        fs::write(f.0.join("compose-model-script"), body)?;
        let output = workspace_command(&f, "local", "up", &[])?;
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(SECRET));
        assert!(!String::from_utf8_lossy(&output.stdout).contains(SECRET));
        assert!(!f.0.join("compose-up-args").exists());
        assert!(!f.0.join("feature-events").exists());
        assert!(!f.0.join("project/trace").exists());
    }
    Ok(())
}

#[test]
fn runtime_metadata_is_rejected_even_with_invocation_approvals() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("feature-inspection"),
        serde_json::to_vec(&json!([
            BUILT,
            json!([{"id":FEATURE,"capAdd":["NET_RAW"]}]).to_string(),
            "root"
        ]))?,
    )?;
    let output = workspace_command(&f, "local", "up", &["--allow", "cap-add:NET_RAW"])?;
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("unsupported runtime metadata property capAdd")
    );
    assert!(!f.0.join("compose-up-args").exists());
    Ok(())
}

#[test]
fn attach_after_a_branch_drops_features_detects_drift_before_hooks() -> Result<()> {
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "postAttachCommand",
        json!("echo attach >> trace"),
    )?;
    configure(&f, &config)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    clear_execution(&f)?;
    set(&mut config, "features", json!({}))?;
    configure(&f, &config)?;
    let output = workspace_command(&f, "local", "ssh", &[])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("configuration drift"));
    assert!(!f.0.join("project/trace").exists());
    assert!(!f.0.join("exec-args").exists());
    assert!(!f.0.join("compose-up-args").exists());
    Ok(())
}

#[test]
fn staged_local_manifests_reject_runtime_requests_before_the_builder() -> Result<()> {
    for (manifest, expected) in [
        (
            r#"{/* comment */ "id": }"#.to_owned(),
            Some("malformed devcontainer-feature.json manifest"),
        ),
        (
            "not JSON".to_owned(),
            Some("malformed devcontainer-feature.json manifest"),
        ),
        (
            "x".repeat(65537),
            Some("devcontainer-feature.json manifest exceeds 64 KiB"),
        ),
        (
            "{ /* comment */ \"id\":\"local\", \"init\":false, }".into(),
            Some("unsupported runtime metadata property init"),
        ),
        ("{ /* comment */ \"id\":\"local\", }".into(), None),
    ] {
        let f = fixture()?;
        let local = f.0.join("project/.devcontainer/local");
        fs::create_dir(&local)?;
        fs::write(local.join("devcontainer-feature.json"), manifest)?;
        fs::write(local.join("install.sh"), "exit 0\n")?;
        let mut config = configuration(&f)?;
        set(&mut config, "features", json!({"./local":{}}))?;
        configure(&f, &config)?;
        inventory_for(&f, &["./local"])?;
        let output = workspace_command(&f, "local", "up", &[])?;
        if let Some(expected) = expected {
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(error.contains(expected), "{error}");
            assert!(!f.0.join("feature-build-config").exists());
            assert!(!f.0.join("compose-up-args").exists());
        } else {
            succeeded(output)?;
        }
    }
    Ok(())
}

#[test]
fn resolution_failure_withholds_output_and_empty_inherited_records_are_normalized() -> Result<()> {
    let f = fixture()?;
    script(
        &f.0.join("devcontainer"),
        &include_str!("../fixtures/compose-feature-builder.sh").replace(
            "cat \"$HOME/manifests/${4##*@sha256:}\"",
            "echo private-property-value; exit 9",
        ),
    )?;
    denied(&f, "cannot read locked Feature manifest")?;
    assert!(!f.0.join("feature-build-config").exists());
    script(
        &f.0.join("devcontainer"),
        include_str!("../fixtures/compose-feature-builder.sh"),
    )?;
    fs::write(
        f.0.join("base-inspection"),
        serde_json::to_vec(&json!([BASE, "[{},{}]", "root"]))?,
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    Ok(())
}

#[test]
fn inspection_failures_name_the_stage_and_withhold_backend_diagnostics() -> Result<()> {
    for (stage, expected) in [
        ("base", "base image"),
        ("built", "built Compose Feature image"),
        ("tag", "verify the private"),
    ] {
        for body in [
            "echo private-property-value; exit 9",
            "echo '[\"private-property-value\",1,{}]'",
            "printf '%262145s' x",
            "echo private-property-value >&2; printf '%262145s' x >&2",
        ] {
            let f = fixture()?;
            model(&f, &json!({"image":"alpine","pull_policy":"missing"}))?;
            let pattern = match stage {
                "base" => "alpine",
                "built" => "localhost/sshpod-feature-*",
                _ => "localhost/sshpod-compose-*",
            };
            let source = include_str!("../fixtures/compose-features.sh").replacen(
                "case \"$reference\" in",
                &format!("case \"$reference\" in\n            {pattern}) {body}; exit 0 ;;"),
                1,
            );
            script(&f.0.join("custom podman"), &source)?;
            let output = workspace_command(&f, "local", "up", &[])?;
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains(SECRET), "{error}");
            assert!(!error.contains("pull_policy never"), "{error}");
            assert!(!f.0.join("compose-up-args").exists());
        }
    }
    Ok(())
}
