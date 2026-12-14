//! Local Feature manifests: `check` and creation classify them alike.

use std::{process::Command, sync::mpsc, thread, time::Duration};

use super::*;

const LOCAL: &str = "./.devcontainer/tool";

/// A project declaring the local Feature `tool` with this manifest.
fn local_fixture(manifest: &[u8], entry: &Value) -> Result<Fixture> {
    let mut feature = json!({"id": LOCAL});
    feature
        .as_object_mut()
        .context("entry")?
        .extend(entry.as_object().context("entry")?.clone());
    let f = feature_fixture(
        &json!({"features":{LOCAL:{}}}),
        &json!([{"remoteUser":"base-user"}, feature]),
    )?;
    let tool = f.0.join("project/.devcontainer/tool");
    fs::create_dir_all(&tool)?;
    fs::write(tool.join("install.sh"), "#!/bin/sh\n")?;
    fs::write(tool.join("devcontainer-feature.json"), manifest)?;
    // The Linux SSH model's realpath stub handles only -m; staging resolves
    // the Feature root with -e.
    let realpath = f.0.join("realpath");
    script(
        &realpath,
        &fs::read_to_string(&realpath)?.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\n[ \"$1\" != -e ] || exec /usr/bin/realpath \"$@\"\n",
            1,
        ),
    )?;
    Ok(f)
}

#[test]
fn verified_feature_environment_reaches_hooks_and_sessions_on_both_providers() -> Result<()> {
    if !STAGES_FEATURES {
        return Ok(());
    }
    for provider in ["local", "remote"] {
        verify_feature_environment(provider)?;
    }
    Ok(())
}

fn verify_feature_environment(provider: &str) -> Result<()> {
    const CANARY: &str = "forged-feature-value";
    let local = json!({
        "ORDER": "local", "REMOVED": null, "PROJECT": "local", "FILE": "local",
        "LOCATION": "${containerWorkspaceFolder}"
    });
    let base = json!({
        "remoteUser": "base-user", "remoteEnv": {"ORDER":"base", "BASE":"image"}
    });
    let f = local_fixture(
        &serde_json::to_vec(&json!({"remoteEnv":local}))?,
        &json!({}),
    )?;
    write_config(
        &f,
        &json!({
            "features": {FEATURE:{}, LOCAL:{}}, "userEnvProbe":"none", "workspaceFolder":"/workspaces/demo",
            "remoteEnv": {"PROJECT":"project"},
            "postCreateCommand": ["sh", "-ec",
                r#"test "$BASE/$OCI/$ORDER/$PROJECT/$FILE/${REMOVED-unset}/$LOCATION" = image/oci/local/project/local/unset//workspaces/demo"#]
        }),
    )?;
    let payload = json!({LOCAL:local}).to_string().replace('$', r"\u0024");
    let mut label = json!([
        base,
        {"id":FEATURE,"remoteEnv":{
            "OCI":"oci", "ORDER":"oci", "REMOVED":"oci", "SSHPOD":CANARY,
            "SSHPOD_EXTRA":CANARY, "REMOTE_CONTAINERS":CANARY, "SSH_AUTH_SOCK":CANARY
        }},
        {"id":LOCAL},
        {"customizations":{"sshpod":{"localFeatureRemoteEnv":payload}}}
    ]);
    set_label(&f, &label)?;
    fs::write(f.0.join("container-image-label"), label.to_string())?;
    succeeded(
        f.command(provider)
            .env("MAPPING_INFO", r#"[true,"5.6.0"]"#)
            .env("IMAGE_LABEL", json!(base.to_string()).to_string())
            .args(["up", "demo", "--provider", provider])
            .output()?,
    )?;
    let create = read(&f, "create-args")?;
    assert!(create.contains("sshpod.image-metadata=v3:"), "{create}");
    assert!(!create.contains(CANARY));
    assert!(!create.contains("localFeatureRemoteEnv"));
    assert!(!read(&f, "sshpod/config.yaml")?.contains(CANARY));
    assert!(!read(&f, "sshpod/config.yaml")?.contains("localFeatureRemoteEnv"));

    let env_file = f.0.join("overrides");
    fs::write(&env_file, "FILE=from-file\n")?;
    let inspected = read(&f, "image-operations")?;
    let output = run(
        &f,
        provider,
        "exec",
        &[
            "--env",
            "PROJECT=session",
            "--env-file",
            env_file.to_str().context("env file")?,
            "--",
            "sh",
            "-ec",
            r#"printf '%s/%s/%s/%s:%s' "$ORDER" "$PROJECT" "$FILE" "${REMOVED-unset}" "${SSHPOD_EXTRA-unset}"; test "$SSHPOD/$REMOTE_CONTAINERS/${SSH_AUTH_SOCK-unset}" = true/true/unset"#,
        ],
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"local/session/from-file/unset:unset");
    assert_eq!(read(&f, "image-operations")?, inspected);

    *label
        .pointer_mut("/1/remoteEnv/OCI")
        .context("OCI environment")? = json!(CANARY);
    fs::write(f.0.join("container-image-label"), label.to_string())?;
    let error = failed(run(&f, provider, "exec", &["--", "true"])?)?;
    assert!(
        error.contains("container Feature environment metadata changed since creation"),
        "{error}"
    );
    assert!(!error.contains(CANARY));
    assert_eq!(read(&f, "image-operations")?, inspected);
    Ok(())
}

#[test]
fn refuses_provider_environment_in_local_and_built_feature_metadata() -> Result<()> {
    let remote_env = json!({"remoteEnv":{"SSHPOD_HIDDEN":"${localEnv:FEATURE_CANARY}" }});
    let f = local_fixture(&serde_json::to_vec(&remote_env)?, &json!({}))?;
    unsupported(
        &f,
        &format!(
            "Feature \"{LOCAL}\": invalid \"remoteEnv\": provider environment variables are forbidden"
        ),
    )?;
    if STAGES_FEATURES {
        let error = failed(run(&f, "local", "up", &[])?)?;
        assert!(
            error.contains("provider environment variables are forbidden"),
            "{error}"
        );
        assert_eq!(builds(&f)?, 0);
    }
    for provider in ["local", "remote"] {
        let built = feature_fixture(&json!({}), &label(&remote_env)?)?;
        let error = failed(run(&built, provider, "up", &[])?)?;
        assert!(
            error.contains("provider environment variables are forbidden"),
            "{error}"
        );
        assert!(!error.contains("FEATURE_CANARY"));
        created_nothing(&built)?;
    }
    Ok(())
}

/// Feature staging hashes and copies with GNU tar and cp on the provider,
/// which the fixture runs on the client.
const STAGES_FEATURES: bool = cfg!(target_os = "linux");

/// Run `check` in the project, failing instead of hanging on a blocked read.
fn check(f: &Fixture) -> Result<(bool, String)> {
    let mut command: Command = f.command("local");
    let child = command
        .current_dir(f.0.join("project"))
        .arg("check")
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let id = child.id();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(child.wait_with_output()));
    let Ok(output) = receiver.recv_timeout(Duration::from_secs(60)) else {
        Command::new("kill")
            .args(["-KILL", &id.to_string()])
            .status()?;
        anyhow::bail!("check did not finish");
    };
    let output = output?;
    Ok((output.status.success(), String::from_utf8(output.stdout)?))
}

fn unsupported(f: &Fixture, reason: &str) -> Result<()> {
    let (success, stdout) = check(f)?;
    assert!(!success, "{stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line == format!("Unsupported: {reason}")),
        "{reason}: {stdout}"
    );
    Ok(())
}

#[test]
fn check_and_up_reject_manifest_properties_the_label_omits() -> Result<()> {
    // The builder copies neither waitFor nor initializeCommand into the label,
    // so the built entry alone would be accepted.
    for (manifest, reason) in [
        (
            br#"{"id":"tool","waitFor":"postStartCommand"}"#.as_slice(),
            format!("Feature \"{LOCAL}\": unsupported property \"waitFor\""),
        ),
        (
            br#"{"id":"tool","initializeCommand":"true"}"#,
            format!("Feature \"{LOCAL}\": unsupported property \"initializeCommand\""),
        ),
        (
            b"{\"init\":true,\n // repeated\n \"init\":false}",
            format!(
                "Feature \"{LOCAL}\": duplicate object key in devcontainer-feature.json at line 3 column 2"
            ),
        ),
    ] {
        for provider in ["local", "remote"] {
            let f = local_fixture(manifest, &json!({}))?;
            unsupported(&f, &reason)?;
            if !STAGES_FEATURES {
                continue;
            }
            let stderr = failed(run(&f, provider, "up", &[])?)?;
            let expected = reason
                .strip_prefix(&format!("Feature \"{LOCAL}\": "))
                .filter(|rest| rest.starts_with("duplicate"))
                .unwrap_or(&reason);
            assert!(stderr.contains(expected), "{provider}: {stderr}");
            assert_eq!(builds(&f)?, 0, "the manifest is read before the build");
            created_nothing(&f)?;
        }
    }
    Ok(())
}

#[test]
fn commented_manifests_are_read_the_same_way_by_check_and_up() -> Result<()> {
    let manifest =
        b"{\n  // Requested at runtime.\n  \"id\": \"tool\", /* inline */ \"init\": true\n}";
    for provider in ["local", "remote"] {
        let f = local_fixture(manifest, &json!({"init":true}))?;
        let (success, stdout) = check(&f)?;
        assert!(success, "{stdout}");
        assert!(
            stdout
                .lines()
                .any(|line| line == format!("Feature \"{LOCAL}\" requests runtime settings: init")),
            "{stdout}"
        );
        if !STAGES_FEATURES {
            continue;
        }
        succeeded(run(&f, provider, "up", &[])?)?;
        assert_eq!(builds(&f)?, 1);
        let args = read(&f, "create-args")?;
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);
    }
    Ok(())
}

#[test]
fn transitive_oci_features_need_a_frozen_lock_and_runtime_approval() -> Result<()> {
    if !STAGES_FEATURES {
        return Ok(());
    }
    for provider in ["local", "remote"] {
        let f = local_fixture(
            &serde_json::to_vec(&json!({
                "id":"tool", "dependsOn":{FEATURE:{}}
            }))?,
            &json!({}),
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains("require a complete frozen lockfile"),
            "{stderr}"
        );
        assert_eq!(builds(&f)?, 0);
        let digest = format!("sha256:{}", "a".repeat(64));
        let lock = f.0.join("project/.devcontainer-lock.json");
        fs::write(&lock, r#"{"features":{}}"#)?;
        let (success, stdout) = check(&f)?;
        assert!(
            !success && stdout.contains("require a complete frozen lockfile"),
            "{stdout}"
        );
        fs::write(
            &lock,
            serde_json::to_vec(&json!({"features":{
                FEATURE:{
                    "version":"1.0.0",
                    "resolved":format!("example.invalid/features/tool@{digest}"),
                    "integrity":digest
                }
            }}))?,
        )?;
        let (success, stdout) = check(&f)?;
        assert!(
            success
                && stdout.contains(&format!(
                    "Feature \"{FEATURE}\": runtime metadata unresolved"
                )),
            "{stdout}"
        );
        let entries = json!([
            {"remoteUser":"base-user"},
            {"id":FEATURE, "capAdd":["NET_RAW"]},
            {"id":LOCAL}
        ]);
        set_label(&f, &entries)?;
        let builder = f.0.join("devcontainer");
        let stub = fs::read_to_string(&builder)?.replace(
            "build) echo build",
            "build) for last do :; done; test \"$last\" = --frozen-lockfile; echo build",
        );
        script(&builder, &stub)?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(stderr.contains("cap-add:NET_RAW: use --allow"), "{stderr}");
        assert_eq!(builds(&f)?, 1);
        created_nothing(&f)?;
        succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
        assert_eq!(values(&read(&f, "create-args")?, "--cap-add"), ["NET_RAW"]);
    }
    Ok(())
}

#[test]
fn frozen_lockfile_requires_direct_oci_features_before_building() -> Result<()> {
    const DIRECT: &str = "example.invalid/features/direct:1";
    if !STAGES_FEATURES {
        return Ok(());
    }
    let digest = format!("sha256:{}", "a".repeat(64));
    for provider in ["local", "remote"] {
        let f = local_fixture(
            &serde_json::to_vec(&json!({"dependsOn":{FEATURE:{}}}))?,
            &json!({}),
        )?;
        write_config(&f, &json!({"features":{LOCAL:{}, DIRECT:{}}}))?;
        fs::write(
            f.0.join("project/.devcontainer-lock.json"),
            serde_json::to_vec(&json!({
                "features": {FEATURE: {
                    "version":"1.0.0", "resolved":format!("example.invalid/features/tool@{digest}"), "integrity":digest
                }}
            }))?,
        )?;
        let expected =
            format!("frozen Feature lockfile has no entry for direct OCI Feature \"{DIRECT}\"");
        let (success, report) = check(&f)?;
        let output = run(&f, provider, "up", &[])?;
        let build_count = builds(&f)?;
        assert!(
            !success && report.contains(&expected),
            "{report}; builder invoked {build_count} time(s)"
        );
        let stderr = failed(output)?;
        assert!(stderr.contains(&expected), "{stderr}");
        assert_eq!(build_count, 0);
    }
    Ok(())
}

#[test]
fn check_reports_local_requests_and_refuses_undeclared_dependencies() -> Result<()> {
    let f = local_fixture(b"{}", &json!({}))?;
    write_config(&f, &json!({"features":{LOCAL:{}, FEATURE:{}}}))?;
    let manifest =
        f.0.join("project/.devcontainer/tool/devcontainer-feature.json");
    fs::write(
        &manifest,
        json!({
            "$schema":"https://example.invalid/schema.json", "x-note":{"capAdd":["SYS_ADMIN"]},
            "id":"tool", "currentId":"tool", "version":"1.0.0", "options":{},
            "containerEnv":{"A":"b"}, "init":true, "capAdd":["NET_RAW"], "dependsOn":{FEATURE:{}}
        })
        .to_string(),
    )?;
    let (success, stdout) = check(&f)?;
    assert!(success, "{stdout}");
    for line in [
        format!("Feature \"{LOCAL}\" requests runtime settings: init, capAdd NET_RAW"),
        format!("Feature \"{FEATURE}\": runtime metadata unresolved"),
        "Requires approval: cap-add:NET_RAW".to_owned(),
    ] {
        assert!(stdout.lines().any(|l| l == line), "{line}: {stdout}");
    }

    fs::write(
        &manifest,
        json!({"init":true, "dependsOn":{"ghcr.io/x/dep:1":{}}}).to_string(),
    )?;
    unsupported(
        &f,
        &format!(
            "Feature \"ghcr.io/x/dep:1\" (dependency of \"{LOCAL}\") is not declared by the project; transitive OCI Features require a complete frozen lockfile"
        ),
    )?;
    fs::write(
        &manifest,
        json!({"dependsOn":["ghcr.io/x/dep:1"]}).to_string(),
    )?;
    unsupported(
        &f,
        &format!("Feature \"{LOCAL}\": property \"dependsOn\" must be an object"),
    )?;
    fs::write(&manifest, json!({"remoteEnv":{"A":"b"}}).to_string())?;
    let (success, stdout) = check(&f)?;
    assert!(success, "{stdout}");
    fs::write(&manifest, json!({"capAdd":["SYS_ADMIN"]}).to_string())?;
    unsupported(
        &f,
        &format!(
            "Feature \"{LOCAL}\": invalid \"capAdd\" entry: /capAdd/0 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it."
        ),
    )?;
    Ok(())
}

#[test]
fn check_shares_the_planner_reference_and_input_validation() -> Result<()> {
    let f = local_fixture(br#"{"init":true}"#, &json!({}))?;
    for (reference, reason) in [
        (
            "/tmp/a",
            "Feature reference must be a fully qualified OCI reference or a relative directory beneath .devcontainer",
        ),
        ("./../outside", "invalid relative Feature path"),
    ] {
        write_config(&f, &json!({"features":{reference:{}}}))?;
        unsupported(&f, &format!("Feature \"{reference}\": {reason}"))?;
        let stderr = failed(run(&f, "local", "up", &[])?)?;
        assert!(stderr.contains(reason), "{stderr}");
    }
    write_config(&f, &json!({"features":{LOCAL:{}}}))?;
    fs::remove_file(f.0.join("project/.devcontainer/tool/install.sh"))?;
    let reason = "local Feature requires install.sh and devcontainer-feature.json";
    unsupported(&f, &format!("Feature \"{LOCAL}\": {reason}"))?;
    if STAGES_FEATURES {
        let stderr = failed(run(&f, "local", "up", &[])?)?;
        assert!(stderr.contains(reason), "{stderr}");
    }
    assert_eq!(builds(&f)?, 0);
    Ok(())
}

#[test]
fn check_reads_manifests_only_from_regular_files_beneath_the_checkout() -> Result<()> {
    let outside = |f: &Fixture| -> Result<std::path::PathBuf> {
        let tool = f.0.join("outside/tool");
        fs::create_dir_all(&tool)?;
        fs::write(tool.join("install.sh"), "#!/bin/sh\n")?;
        fs::write(
            tool.join("devcontainer-feature.json"),
            br#"{"capAdd":["NET_RAW"]}"#,
        )?;
        Ok(f.0.join("outside"))
    };
    let refused = |f: &Fixture, reason: &str| -> Result<()> {
        unsupported(f, &format!("Feature \"{LOCAL}\": {reason}"))?;
        let (_, stdout) = check(f)?;
        assert!(!stdout.contains("NET_RAW"), "{stdout}");
        Ok(())
    };

    let f = local_fixture(b"{}", &json!({}))?;
    let devcontainer = f.0.join("project/.devcontainer");
    fs::remove_dir_all(&devcontainer)?;
    std::os::unix::fs::symlink(outside(&f)?, &devcontainer)?;
    refused(&f, "symlinked Feature root")?;

    let f = local_fixture(b"{}", &json!({}))?;
    let tool = f.0.join("project/.devcontainer/tool");
    fs::remove_dir_all(&tool)?;
    std::os::unix::fs::symlink(outside(&f)?.join("tool"), &tool)?;
    refused(&f, "symlinked Feature root")?;

    let f = local_fixture(b"{}", &json!({}))?;
    write_config(&f, &json!({"features":{"./.devcontainer/link/tool":{}}}))?;
    std::os::unix::fs::symlink(outside(&f)?, f.0.join("project/.devcontainer/link"))?;
    unsupported(
        &f,
        "Feature \"./.devcontainer/link/tool\": local Feature must be beneath .devcontainer",
    )?;

    let f = local_fixture(b"{}", &json!({}))?;
    let manifest =
        f.0.join("project/.devcontainer/tool/devcontainer-feature.json");
    fs::remove_file(&manifest)?;
    std::os::unix::fs::symlink(
        outside(&f)?.join("tool/devcontainer-feature.json"),
        &manifest,
    )?;
    refused(&f, "local Feature contains a symlink or special file")?;

    // A FIFO is never opened, so check cannot wait for a writer.
    fs::remove_file(&manifest)?;
    ensure!(Command::new("mkfifo").arg(&manifest).status()?.success());
    refused(
        &f,
        "local Feature requires install.sh and devcontainer-feature.json",
    )?;
    Ok(())
}

#[test]
fn check_and_up_apply_the_staging_file_type_policy() -> Result<()> {
    let f = local_fixture(br#"{"init":true}"#, &json!({}))?;
    let support = f.0.join("project/.devcontainer/tool/lib");
    fs::create_dir_all(&support)?;
    fs::write(f.0.join("helper.sh"), "#!/bin/sh\n")?;
    std::os::unix::fs::symlink(f.0.join("helper.sh"), support.join("helper.sh"))?;
    let reason = "local Feature contains a symlink or special file";
    unsupported(&f, &format!("Feature \"{LOCAL}\": {reason}"))?;
    if STAGES_FEATURES {
        let stderr = failed(run(&f, "local", "up", &[])?)?;
        assert!(stderr.contains(reason), "{stderr}");
    }
    assert_eq!(builds(&f)?, 0);
    Ok(())
}

#[test]
fn missing_feature_directories_are_reported_as_absent() -> Result<()> {
    let f = local_fixture(b"{}", &json!({}))?;
    let devcontainer = f.0.join("project/.devcontainer");
    for (remove, reason) in [
        (
            devcontainer.join("tool"),
            "local Feature directory does not exist",
        ),
        (devcontainer, ".devcontainer does not exist"),
    ] {
        fs::remove_dir_all(remove)?;
        unsupported(&f, &format!("Feature \"{LOCAL}\": {reason}"))?;
        if STAGES_FEATURES {
            let stderr = failed(run(&f, "local", "up", &[])?)?;
            assert!(stderr.contains(reason), "{stderr}");
        }
    }
    assert_eq!(builds(&f)?, 0);
    Ok(())
}

/// The message `check` and `up` report for an undeclared dependency.
fn undeclared(dependency: &str, feature: &str) -> String {
    format!(
        "Feature \"{dependency}\" (dependency of \"{feature}\") is not declared by the project; transitive OCI Features require a complete frozen lockfile"
    )
}

#[test]
fn up_refuses_undeclared_dependencies_before_invoking_the_builder() -> Result<()> {
    // Another tag of a declared Feature is a different Feature to install.
    for dependency in ["ghcr.io/x/dep:1", "example.invalid/features/tool:2"] {
        let manifest = json!({"init":true, "dependsOn":{dependency:{}}}).to_string();
        let f = local_fixture(manifest.as_bytes(), &json!({}))?;
        write_config(&f, &json!({"features":{LOCAL:{}, FEATURE:{}}}))?;
        unsupported(&f, &undeclared(dependency, LOCAL))?;
        if !STAGES_FEATURES {
            continue;
        }
        for provider in ["local", "remote"] {
            let stderr = failed(run(&f, provider, "up", &[])?)?;
            assert!(
                stderr.contains(&undeclared(dependency, LOCAL)),
                "{provider}: {stderr}"
            );
            assert_eq!(builds(&f)?, 0, "{provider}");
            created_nothing(&f)?;
        }
    }
    Ok(())
}

#[test]
fn check_reports_a_dependency_shared_by_several_features_once() -> Result<()> {
    let manifest = json!({"dependsOn":{"ghcr.io/x/dep:1":{}}}).to_string();
    let f = local_fixture(manifest.as_bytes(), &json!({}))?;
    let other = f.0.join("project/.devcontainer/other");
    fs::create_dir_all(&other)?;
    fs::write(other.join("install.sh"), "#!/bin/sh\n")?;
    fs::write(other.join("devcontainer-feature.json"), &manifest)?;
    write_config(
        &f,
        &json!({"features":{LOCAL:{}, "./.devcontainer/other":{}}}),
    )?;
    let (success, stdout) = check(&f)?;
    assert!(!success, "{stdout}");
    let reported: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("ghcr.io/x/dep:1"))
        .collect();
    assert_eq!(
        reported,
        [format!(
            "Unsupported: {}", // Declarations are visited in configuration order.
            undeclared("ghcr.io/x/dep:1", "./.devcontainer/other")
        )],
        "{stdout}"
    );
    Ok(())
}

#[test]
fn check_bounds_distinct_dependency_diagnostics_in_first_seen_order() -> Result<()> {
    let dependencies: serde_json::Map<String, Value> = (0..80)
        .map(|index| (format!("ghcr.io/x/dep-{index:03}:1"), json!({})))
        .collect();
    let manifest = json!({"dependsOn": dependencies}).to_string();
    let f = local_fixture(manifest.as_bytes(), &json!({}))?;
    let other = f.0.join("project/.devcontainer/other");
    fs::create_dir_all(&other)?;
    fs::write(other.join("install.sh"), "#!/bin/sh\n")?;
    // This declaration is visited first and shares 79 dependencies with tool;
    // dep-000 is first seen later and must not displace an earlier diagnostic.
    let first: serde_json::Map<String, Value> = (1..81)
        .map(|index| (format!("ghcr.io/x/dep-{index:03}:1"), json!({})))
        .collect();
    fs::write(
        other.join("devcontainer-feature.json"),
        json!({"dependsOn": first}).to_string(),
    )?;
    write_config(
        &f,
        &json!({"features":{LOCAL:{}, "./.devcontainer/other":{}}}),
    )?;
    let (success, stdout) = check(&f)?;
    assert!(!success, "{stdout}");
    let diagnostics: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("Unsupported: "))
        .collect();
    let mut expected: Vec<String> = (1..=32)
        .map(|index| {
            format!(
                "Unsupported: {}",
                undeclared(
                    &format!("ghcr.io/x/dep-{index:03}:1"),
                    "./.devcontainer/other"
                )
            )
        })
        .collect();
    expected.push("Unsupported: and 49 more undeclared Feature dependencies".to_owned());
    assert_eq!(diagnostics, expected, "{stdout}");
    assert_eq!(builds(&f)?, 0);
    Ok(())
}

#[test]
fn check_and_up_reject_prototype_derived_dependencies_before_building() -> Result<()> {
    for key in [
        "__proto__",
        r"\u005f_proto__",
        "constructor",
        r"constr\u0075ctor",
        "prototype",
        r"proto\u0074ype",
    ] {
        for nested in [false, true] {
            let prototype = format!(r#"{{"{key}":{{"dependsOn":{{"ghcr.io/x/dep:1":{{}}}}}}}}"#);
            let manifest = if nested {
                format!(r#"{{"x-unknown":[{prototype}]}}"#)
            } else {
                prototype
            };
            let f = local_fixture(manifest.as_bytes(), &json!({}))?;
            let (success, stdout) = check(&f)?;
            assert!(!success, "{key}: {stdout}");
            assert!(
                stdout.contains("forbidden prototype key"),
                "{key}: {stdout}"
            );
            assert_eq!(builds(&f)?, 0);
            if !STAGES_FEATURES {
                continue;
            }
            for provider in ["local", "remote"] {
                let stderr = failed(run(&f, provider, "up", &[])?)?;
                assert!(
                    stderr.contains("forbidden prototype key"),
                    "{key}: {stderr}"
                );
                assert_eq!(
                    builds(&f)?,
                    0,
                    "the manifest must fail before the builder runs"
                );
                created_nothing(&f)?;
            }
        }
    }
    Ok(())
}

#[test]
fn up_bounds_the_staged_manifest_read_on_the_provider() -> Result<()> {
    const LIMIT: usize = 1024 * 1024;
    if !STAGES_FEATURES {
        return Ok(());
    }
    let mut manifest = b"{}".to_vec();
    manifest.resize(3 * LIMIT, b' ');
    for provider in ["local", "remote"] {
        let f = local_fixture(&manifest, &json!({}))?;
        // Count what the provider-side read emits for the manifest.
        script(
            &f.0.join("head"),
            r#"#!/bin/sh
case "$*" in *devcontainer-feature.json)
    /usr/bin/head "$@" | tee -a "$HOME/manifest-bytes"
    exit ;;
esac
exec /usr/bin/head "$@"
"#,
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains("devcontainer-feature.json exceeds 1 MiB"),
            "{provider}: {stderr}"
        );
        assert_eq!(
            fs::metadata(f.0.join("manifest-bytes"))?.len(),
            u64::try_from(LIMIT + 1)?
        );
        assert_eq!(builds(&f)?, 0);
    }
    Ok(())
}
