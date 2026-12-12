//! Regression coverage for binding checkpoints and provider path verification.
use super::*;

#[test]
fn ancestor_links_are_allowed_and_mounts_use_the_physical_anchor() -> Result<()> {
    for ancestor in [".local/share", ".local/share/sshpod/workspaces"] {
        let f = monorepo(&[], &[])?;
        let link = f.0.join(ancestor);
        fs::create_dir_all(link.parent().context("parent")?)?;
        let real = f.0.join("physical-storage");
        fs::create_dir(&real)?;
        symlink(&real, &link)?;
        success(up(&f, "current")?)?;
        // Reusing the checkout must also accept its physical Git top level.
        success(up(&f, "current")?)?;
        success(sshpod(
            &f,
            &["exec", "demo", "--provider", "remote", "--", "true"],
        )?)?;
        let mount = fs::read_to_string(f.0.join("runtime/create-args"))?;
        assert!(
            mount.contains(&format!("source={},", physical(&f, "services/api")?)),
            "{mount}"
        );
    }
    Ok(())
}

#[test]
fn starting_directories_that_differ_by_a_trailing_space_stay_distinct() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let ssh = f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?.replace("cd \"$HOME\"", "cd \"$START_DIRECTORY\"");
    script(&ssh, &shim)?;
    for (directory, name) in [("start", "first"), ("start ", "second")] {
        let start = f.0.join(directory);
        fs::create_dir(&start)?;
        success(
            command(&f)
                .env("START_DIRECTORY", &start)
                .args([
                    "up",
                    URL,
                    "--name",
                    name,
                    "--provider",
                    "remote",
                    "--subdir",
                    "current",
                ])
                .output()?,
        )?;
        let mount = fs::read_to_string(f.0.join("runtime/create-args"))?;
        assert!(
            mount.contains(&format!(
                "source={}/.local/",
                start.canonicalize()?.display()
            )),
            "{mount}"
        );
        success(
            command(&f)
                .env("START_DIRECTORY", &start)
                .args(["exec", name, "--provider", "remote", "--", "true"])
                .output()?,
        )?;
    }
    Ok(())
}

#[test]
fn replacing_the_physical_directory_during_mount_planning_or_preparation_never_creates()
-> Result<()> {
    for boundary in ["*sshpod-directory-context*", "*image*inspect*"] {
        let f = monorepo(&[], &[])?;
        let outside = f.0.join("outside");
        fs::create_dir(&outside)?;
        let ssh = f.0.join("ssh");
        let shim = fs::read_to_string(&ssh)?.replace("exec /bin/sh", &format!(r#"
case "$6" in
    {boundary})
        if [ -f "$HOME/init" ] && [ ! -f "$HOME/attacked" ]; then
            /bin/mv "$HOME/.local/share/sshpod/workspaces/{DEMO_REMOTE_CHECKOUT}/services/api" "$HOME/original-api"
            ln -s "$HOME/outside" "$HOME/.local/share/sshpod/workspaces/{DEMO_REMOTE_CHECKOUT}/services/api"
            touch "$HOME/attacked"
        fi ;;
esac
exec /bin/sh"#));
        script(&ssh, &shim)?;
        let error = failure(up(&f, "current")?)?;
        assert!(
            error.contains("physical workspace root changed")
                || error.contains("outside the checkout"),
            "{boundary}: {error}"
        );
        assert!(f.0.join("attacked").exists());
        assert!(!f.0.join("runtime/create-args").exists());
        assert!(!f.0.join("runtime/sequence").exists());
    }
    Ok(())
}

#[test]
fn an_existing_container_does_not_approve_a_new_binding() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    success(up(&f, "current")?)?;
    fs::write(f.0.join("sshpod/config.yaml"), &unbound)?;
    fs::remove_file(f.0.join("init"))?;
    fs::write(
        checkout(&f).join("services/api/.devcontainer/devcontainer.json"),
        r#"{"image":"alpine","runArgs":["--network=host"],"initializeCommand":"touch \"$HOME/init\""}"#,
    )?;
    let error = failure(up(&f, "current")?)?;
    assert!(error.contains("not approved"), "{error}");
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    Ok(())
}

#[test]
fn failed_initialize_keeps_the_selected_profile_and_subdirectory() -> Result<()> {
    for selected in [
        ".devcontainer.json",
        ".devcontainer/chosen/devcontainer.json",
    ] {
        let config = r#"{"image":"alpine","initializeCommand":"if [ ! -f \"$HOME/failed-once\" ]; then touch \"$HOME/failed-once\"; exit 1; fi; touch \"$HOME/selected-hook\""}"#;
        let relative = format!("profiles/{selected}");
        let f = monorepo(&[(&relative, config)], &[])?;
        let mut args = vec!["up", URL, "--provider", "remote", "--subdir", "profiles"];
        if selected != ".devcontainer.json" {
            args.extend(["--config", selected]);
        }
        let error = failure(sshpod(&f, &args)?)?;
        assert!(error.contains("initializeCommand"), "{error}");
        let saved = settings(&f)?;
        assert!(
            saved.contains(&format!("devcontainer: {selected}")),
            "{saved}"
        );
        assert!(saved.contains("subdir: profiles"), "{saved}");
        assert!(saved.contains("physicalSubdir: profiles"), "{saved}");
        assert!(!f.0.join("runtime/create-args").exists());
        assert!(failure(up(&f, "current")?)?.contains("already uses subdirectory"));
        assert_eq!(settings(&f)?, saved);
        // Make a different default available: retry must retain the chosen profile.
        if selected != ".devcontainer.json" {
            fs::write(
                checkout(&f).join("profiles/.devcontainer.json"),
                ROOT_CONFIG,
            )?;
        }
        success(sshpod(&f, &["up", "demo", "--provider", "remote"])?)?;
        assert!(f.0.join("selected-hook").exists());
        assert!(!f.0.join("init").exists());
        success(up(&f, "profiles")?)?;
    }
    Ok(())
}

#[test]
fn a_configuration_symlink_outside_the_workspace_saves_nothing() -> Result<()> {
    // A sibling inside the checkout is refused like a file outside it.
    let f = monorepo(
        &[("linked/keep", "")],
        &[(
            "linked/.devcontainer.json",
            "../services/other/.devcontainer.json",
        )],
    )?;
    fs::write(f.0.join("outside.json"), API_CONFIG)?;
    let unbound = settings(&f)?;
    let outside = f.0.join("outside.json");
    for destination in [None, Some(outside.to_str().context("path")?)] {
        if let Some(destination) = destination {
            retarget(&checkout(&f).join("linked/.devcontainer.json"), destination)?;
        }
        let error = failure(up(&f, "linked")?)?;
        assert!(
            error.contains(
                "Dev Container configuration \".devcontainer.json\" resolves outside the workspace subdirectory"
            ),
            "{destination:?}: {error}"
        );
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
    }
    success(up(&f, "current")?)?;
    Ok(())
}

#[test]
fn status_keeps_container_observations_and_reports_resolution_failures() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    retarget(&checkout(&f).join("current"), "services/other")?;
    for state in ["running", "missing"] {
        if state == "missing" {
            fs::remove_dir_all(f.0.join("runtime/containers"))?;
        }
        let text = success(sshpod(&f, &["status", "demo", "--provider", "remote"])?)?;
        assert!(text.contains(&format!("State: {state}")), "{text}");
        assert!(
            text.contains("Subdirectory verification:") && text.contains("now leads to"),
            "{text}"
        );
        let json: serde_json::Value = serde_json::from_str(&success(sshpod(
            &f,
            &["status", "demo", "--provider", "remote", "--output", "json"],
        )?)?)?;
        assert_eq!(
            json.get("state").context("state")?,
            if state == "missing" {
                "not-created"
            } else {
                state
            }
        );
        assert!(
            json.get("subdir_error")
                .context("subdir_error")?
                .as_str()
                .context("verification error")?
                .contains("now leads to")
        );
    }
    Ok(())
}

#[test]
fn status_treats_resolution_exit_255_as_transport_failure() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replace(
            "exec /bin/sh",
            "case \"$6\" in *sshpod-subdir*) exit 255 ;; esac\nexec /bin/sh",
        ),
    )?;
    for state in ["running", "missing"] {
        if state == "missing" {
            fs::remove_dir_all(f.0.join("runtime/containers"))?;
        }
        let json: serde_json::Value = serde_json::from_str(&success(sshpod(
            &f,
            &["status", "demo", "--provider", "remote", "--output", "json"],
        )?)?)?;
        assert_eq!(json.get("state").context("state")?, "unreachable");
        assert!(json.get("subdir_error").context("subdir_error")?.is_null());
    }
    Ok(())
}

#[test]
fn the_resolver_supports_deep_and_maximum_selectors_without_expanding_its_output() -> Result<()> {
    for (components, bytes) in [(256, 511), (512, 1024)] {
        let mut selector = std::iter::repeat_n("a", components)
            .collect::<Vec<_>>()
            .join("/");
        if components == 512 {
            selector.push('a');
        }
        assert_eq!(selector.len(), bytes);
        // Darwin's PATH_MAX is smaller than the maximum selector plus the
        // checkout prefix. Keep the full 1024-byte selector there by walking
        // a self-link after 256 real levels; Linux also covers 512 real levels.
        let compact = cfg!(target_os = "macos") && components == 512;
        let physical = if compact {
            format!(
                "{}/aa",
                std::iter::repeat_n("a", 256).collect::<Vec<_>>().join("/")
            )
        } else {
            selector.clone()
        };
        let path = format!("{physical}/.devcontainer.json");
        let link = format!("{}/a", physical.strip_suffix("/aa").unwrap_or(&physical));
        let links = if compact {
            vec![(link.as_str(), ".")]
        } else {
            Vec::new()
        };
        let f = monorepo(&[(&path, PLAIN_CONFIG)], &links)?;
        success(up(&f, &selector)?)?;
        success(sshpod(
            &f,
            &["exec", "demo", "--provider", "remote", "--", "true"],
        )?)?;
    }
    Ok(())
}

#[test]
#[cfg(target_os = "linux")] // macOS rejects paths this long before sshpod can validate them.
fn a_long_physical_path_has_a_specific_error() -> Result<()> {
    let path = std::iter::repeat_n("abcdefghij", 100)
        .collect::<Vec<_>>()
        .join("/");
    let config = format!("{path}/.devcontainer.json");
    let halfway = std::iter::repeat_n("abcdefghij", 50)
        .collect::<Vec<_>>()
        .join("/");
    let f = monorepo(&[(&config, PLAIN_CONFIG)], &[("long", &halfway)])?;
    let original = settings(&f)?;
    let error = failure(up(&f, &format!("long/{halfway}"))?)?;
    assert!(
        error.contains("physical subdirectory path is longer than"),
        "{error}"
    );
    assert!(!error.contains("noncanonical"), "{error}");
    assert_eq!(settings(&f)?, original);
    Ok(())
}

#[test]
fn an_existing_directory_without_configuration_leaves_no_binding() -> Result<()> {
    let f = monorepo(&[("empty/keep", "")], &[])?;
    let unbound = settings(&f)?;
    let error = failure(up(&f, "empty")?)?;
    assert!(error.contains("no Dev Container configuration"), "{error}");
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    success(up(&f, "current")?)?;
    Ok(())
}

#[test]
fn retargeting_during_initialize_prevents_first_create_and_rebuild() -> Result<()> {
    for rebuild in [false, true] {
        let f = monorepo(&[], &[])?;
        if rebuild {
            success(up(&f, "current")?)?;
        }
        fs::write(f.0.join("retarget"), "")?;
        let before = settings(&f)?;
        let error = failure(if rebuild {
            sshpod(&f, &["rebuild", "demo", "--provider", "remote"])?
        } else {
            up(&f, "current")?
        })?;
        assert!(error.contains("now leads to"), "{error}");
        if rebuild {
            assert_eq!(settings(&f)?, before);
            assert_eq!(fs::read_to_string(f.0.join("runtime/sequence"))?, "1\n");
        } else {
            assert!(!f.0.join("runtime/create-args").exists());
            assert!(settings(&f)?.contains("physicalSubdir: services/api"));
        }
    }
    Ok(())
}

#[test]
fn approval_denial_then_capability_approval_preserves_the_checkpoint_contract() -> Result<()> {
    let f = monorepo(
        &[(
            "cap/.devcontainer.json",
            r#"{"image":"alpine","capAdd":["NET_RAW"],"initializeCommand":"touch \"$HOME/init\""}"#,
        )],
        &[],
    )?;
    let unbound = settings(&f)?;
    assert!(failure(up(&f, "cap")?)?.contains("not approved"));
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    success(sshpod(
        &f,
        &[
            "up",
            URL,
            "--provider",
            "remote",
            "--subdir",
            "cap",
            "--allow",
            "cap-add:NET_RAW",
        ],
    )?)?;
    assert!(f.0.join("init").exists());
    assert!(settings(&f)?.contains("subdir: cap"));
    Ok(())
}

#[test]
fn explicit_repo_and_inferred_origin_create_subdirectory_targets() -> Result<()> {
    for explicit in [false, true] {
        let f = monorepo(&[], &[])?;
        fixture_git(&f.0.join("project"), &["remote", "add", "origin", URL])?;
        let mut command = command(&f);
        command.current_dir(f.0.join("project")).args([
            "up",
            "demo",
            "--provider",
            "remote",
            "--subdir",
            "current",
        ]);
        if explicit {
            command.args(["--repo", URL]);
        }
        success(command.output()?)?;
        assert!(settings(&f)?.contains("subdir: current"));
    }
    Ok(())
}

#[test]
fn interrupted_rebuild_recovers_without_a_valid_subdirectory() -> Result<()> {
    for missing in [false, true] {
        let f = monorepo(&[], &[])?;
        success(up(&f, "current")?)?;
        let config = f.0.join("sshpod/config.yaml");
        let mut saved: serde_json::Value = serde_saphyr::from_str(&settings(&f)?)?;
        saved
            .pointer_mut("/workspaces/demo/targets/remote")
            .and_then(serde_json::Value::as_object_mut)
            .context("target")?
            .insert(
                "rebuild".into(),
                serde_json::json!({
                    "token":"0123456789abcdef0123456789abcdef",
                    "original":format!("{:064x}", 1), "wasRunning":true, "committed":false,
                    "containerName":super::super::DEMO_REMOTE,
                }),
            );
        fs::write(&config, serde_saphyr::to_string(&saved)?)?;
        if missing {
            fs::remove_dir_all(checkout(&f).join("services/api"))?;
        } else {
            retarget(&checkout(&f).join("current"), "services/other")?;
        }
        fs::remove_file(f.0.join("init"))?;
        let recovered = success(sshpod(&f, &["rebuild", "demo", "--provider", "remote"])?)?;
        assert!(
            recovered.contains("restored original container"),
            "{recovered}"
        );
        assert!(!settings(&f)?.contains("rebuild:"));
        assert!(!f.0.join("init").exists());
        assert_eq!(fs::read_to_string(f.0.join("runtime/sequence"))?, "1\n");
    }
    Ok(())
}

#[test]
fn shell_sensitive_selectors_use_the_equals_form() -> Result<()> {
    for name in ["with space", "single'quote", "semi;$(false)", "-lead"] {
        let relative = format!("{name}/.devcontainer.json");
        let f = monorepo(&[(&relative, PLAIN_CONFIG)], &[])?;
        success(sshpod(
            &f,
            &[
                "up",
                URL,
                "--provider",
                "remote",
                &format!("--subdir={name}"),
            ],
        )?)?;
        let mount = fs::read_to_string(f.0.join("runtime/create-args"))?;
        assert!(
            mount.contains(&format!("source={},", physical(&f, name)?)),
            "{mount}"
        );
    }
    Ok(())
}

#[test]
fn check_rejects_compose_in_a_cloned_subdirectory_on_ssh() -> Result<()> {
    let f = monorepo(
        &[
            (
                "compose/.devcontainer.json",
                r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/app"}"#,
            ),
            (
                "compose/compose.yaml",
                "services:\n  app:\n    image: alpine\n",
            ),
        ],
        &[],
    )?;
    let output = command(&f)
        .current_dir(f.0.join("project/compose"))
        .args(["check", "--provider", "remote"])
        .output()?;
    assert!(!output.status.success());
    let report = String::from_utf8(output.stdout)?;
    assert!(
        report.contains("Unsupported: Compose in a cloned workspace subdirectory"),
        "{report}"
    );
    assert!(
        !report.contains("Static compatibility checks passed."),
        "{report}"
    );
    Ok(())
}

#[test]
fn intermediate_control_paths_are_rejected_even_if_the_final_path_is_safe() -> Result<()> {
    for name in ["line\nbreak", "control\u{85}"] {
        let keep = format!("{name}/keep");
        let back = format!("{name}/back");
        let f = monorepo(
            &[(&keep, "")],
            &[("alias", name), (&back, "../services/api")],
        )?;
        let unbound = settings(&f)?;
        let error = failure(up(&f, "alias/back")?)?;
        assert!(error.contains("control characters"), "{error}");
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
    }
    Ok(())
}
