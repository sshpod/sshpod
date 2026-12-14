//! Feature runtime metadata at creation: attribution, merge and approval.

#[path = "features/approval.rs"]
mod approval;
#[path = "features/manifests.rs"]
mod manifests;
#[path = "features/publishing.rs"]
mod publishing;

use std::process::Output;

use super::{
    capabilities::{grant, write_config},
    *,
};

const FEATURE: &str = "example.invalid/features/tool:1";
const BUILT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The base image's entry, then the declared Feature's entry.
fn label(feature: &Value) -> Result<Value> {
    let mut entry = json!({"id": FEATURE});
    entry
        .as_object_mut()
        .context("entry")?
        .extend(feature.as_object().context("feature")?.clone());
    Ok(json!([{"remoteUser":"base-user"}, entry]))
}

fn set_label(f: &Fixture, entries: &Value) -> Result<()> {
    fs::write(
        f.0.join("feature-inspection"),
        json!([BUILT, entries.to_string(), "17:18"]).to_string(),
    )?;
    Ok(())
}

fn feature_fixture(project: &Value, entries: &Value) -> Result<Fixture> {
    const IMAGE: &str = "    image) test \"$2\" = inspect\n        printf 'inspect %s\\n' \"$5\" >> image-operations\n";
    let f = namespace_fixture(Value::Null)?;
    let podman = include_str!("../../fixtures/podman-rebuild.sh");
    ensure!(podman.contains(IMAGE), "rebuild fixture changed");
    script(
        &f.0.join("custom podman"),
        &podman
            .replacen(
                "case \"$1\" in\n",
                "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in\n",
                1,
            )
            .replace(
                IMAGE,
                r#"    buildx) echo fixture ;;
    build) echo "$CID" ;;
    untag) rm feature-built ;;
    image)
        case "$2" in
            exists) test -f feature-built; exit ;;
            inspect) ;;
            *) exit 96 ;;
        esac
        printf 'inspect %s\n' "$5" >> image-operations
        if [ -f feature-built ]; then cat feature-inspection; exit 0; fi
"#,
            ),
    )?;
    script(
        &f.0.join("devcontainer"),
        r#"#!/bin/sh
set -eu
case "$1" in
    --version) echo 0.92.0 ;;
    build) echo build >> "$HOME/feature-builds"; touch "$HOME/feature-built" ;;
    *) exit 96 ;;
esac
"#,
    )?;
    let mut settings = json!({"features":{FEATURE:{}}});
    settings
        .as_object_mut()
        .context("settings")?
        .extend(project.as_object().context("project")?.clone());
    write_config(&f, &settings)?;
    set_label(&f, entries)?;
    fs::write(f.0.join("passwd"), "base-user:x:9:10::/:/bin/sh\n")?;
    Ok(f)
}

fn run(f: &Fixture, provider: &str, command: &str, extra: &[&str]) -> Result<Output> {
    Ok(f.command(provider)
        .env("MAPPING_INFO", r#"[true,"5.6.0"]"#)
        .env("IMAGE_LABEL", r#""{\"remoteUser\":\"base-user\"}""#)
        .args([command, "demo", "--provider", provider])
        .args(extra)
        .output()?)
}

fn succeeded(output: Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    Ok(stderr)
}

fn failed(output: Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(!output.status.success(), "the command must fail");
    Ok(stderr)
}

fn read(f: &Fixture, name: &str) -> Result<String> {
    match fs::read_to_string(f.0.join(name)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        result => Ok(result?),
    }
}

fn builds(f: &Fixture) -> Result<usize> {
    Ok(read(f, "feature-builds")?.lines().count())
}

fn values<'a>(args: &'a str, option: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = args.lines().collect();
    lines
        .windows(2)
        .filter(|pair| pair.first() == Some(&option))
        .filter_map(|pair| pair.last().copied())
        .collect()
}

fn container(f: &Fixture, sequence: u32, name: &str) -> Result<String> {
    read(f, &format!("containers/{sequence:064x}/{name}"))
}

fn created_nothing(f: &Fixture) -> Result<()> {
    assert_eq!(read(f, "probe-create")?, "");
    assert_eq!(read(f, "create-args")?, "");
    assert!(!f.0.join("feature-built").exists());
    assert!(
        !read(f, "operations")?
            .lines()
            .any(|op| matches!(op, "create" | "start" | "stop" | "rename" | "rm"))
    );
    Ok(())
}

#[test]
fn feature_build_failure_reports_the_declared_reference_without_child_output() -> Result<()> {
    for (provider, level) in [("local", "info"), ("remote", "debug")] {
        let f = feature_fixture(&json!({}), &label(&json!({}))?)?;
        script(
            &f.0.join("devcontainer"),
            r#"#!/bin/sh
case "$1" in
    --version) echo 0.92.0 ;;
    build)
        echo 'builder-private-stdout'
        printf '%s\n' 'ERROR: Feature "builder-private-name" (example.invalid/features/tool) failed to install! builder-private-stderr' >&2
        exit 17
        ;;
    *) exit 96 ;;
esac
"#,
        )?;
        let command = f
            .command(provider)
            .env("SSHPOD_LOG_LEVEL", level)
            .env("IMAGE_LABEL", r#""{\"remoteUser\":\"base-user\"}""#)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!String::from_utf8(command.stdout.clone())?.contains("builder-private"));
        let stderr = failed(command)?;
        let detail = format!("Feature \"{FEATURE}\" failed to install");
        assert!(
            stderr.contains(&detail) && stderr.contains("17"),
            "{stderr}"
        );
        assert!(!stderr.contains("builder-private"), "{stderr}");
        let logs = f
            .command(provider)
            .args(["logs", "demo", "--provider", provider])
            .output()?;
        assert!(
            logs.status.success(),
            "{}",
            String::from_utf8_lossy(&logs.stderr)
        );
        let logs = String::from_utf8(logs.stdout)?;
        assert!(logs.contains(&detail), "{logs}");
        assert!(!logs.contains("builder-private"), "{logs}");
        created_nothing(&f)?;
    }
    Ok(())
}

#[test]
fn feature_workspaces_can_mount_a_sticky_tmpfs_at_runtime() -> Result<()> {
    let mount = "type=tmpfs,destination=/tmp,tmpfs-mode=1777";
    for provider in ["local", "remote"] {
        let f = feature_fixture(&json!({"mounts":[mount]}), &label(&json!({}))?)?;
        succeeded(run(&f, provider, "up", &[])?)?;
        assert_eq!(builds(&f)?, 1);
        assert!(values(&read(&f, "create-args")?, "--mount").contains(&mount));
    }
    Ok(())
}

#[test]
fn feature_requests_need_client_approval_and_merge_with_the_project() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({"capAdd":["CHOWN"],"init":false}),
            &label(&json!({
                "init":true, "capAdd":["cap_net_raw","CHOWN"], "securityOpt":["no-new-privileges"]
            }))?,
        )?;
        grant(&f, provider, json!(["cap-add:CHOWN"]))?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains(&format!(
                "Feature \"{FEATURE}\" requests runtime settings: init, capAdd CHOWN, capAdd NET_RAW, securityOpt no-new-privileges"
            )),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "cap-add:NET_RAW: use --allow cap-add:NET_RAW --provider {provider}"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("cap-add:CHOWN: use"), "{stderr}");
        // The installers ran before approval could be checked.
        assert_eq!(builds(&f)?, 1);
        created_nothing(&f)?;
        assert!(!read(&f, "sshpod/config.yaml")?.contains("pendingHook"));

        let stderr = succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
        assert!(
            stderr.contains(&format!(
                "Approved runtime setting for provider \"{provider}\": cap-add:NET_RAW"
            )),
            "{stderr}"
        );
        let args = read(&f, "create-args")?;
        assert_eq!(values(&args, "--cap-add"), ["CHOWN", "NET_RAW"]);
        assert_eq!(values(&args, "--security-opt"), ["no-new-privileges"]);
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);
        assert!(args.contains("--user\n17:18\n"), "{args}");
        assert!(
            read(&f, "probe-create")?.ends_with(&format!("{BUILT}\n/nonexistent\n")),
            "the mapping probe inspects the Feature image"
        );

        // An unchanged up resumes without a build or a new approval.
        fs::write(f.0.join("operations"), "")?;
        succeeded(run(&f, provider, "up", &[])?)?;
        assert_eq!(builds(&f)?, 2);
        assert!(!read(&f, "operations")?.lines().any(|op| op == "create"));
    }
    Ok(())
}

#[test]
fn feature_init_is_not_cancelled_by_project_init_false() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(&json!({"init":false}), &label(&json!({"init":true}))?)?;
        succeeded(run(&f, provider, "up", &[])?)?;
        let args = read(&f, "create-args")?;
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);

        let f = feature_fixture(
            &json!({"init":false,"runArgs":["--init"]}),
            &label(&json!({"init":true}))?,
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains("conflicts with explicit \"init\": false"),
            "{stderr}"
        );
        assert_eq!(builds(&f)?, 0);
        created_nothing(&f)?;
    }
    Ok(())
}

#[test]
fn derived_feature_settings_stay_out_of_the_fingerprint() -> Result<()> {
    let mut fingerprints = Vec::new();
    for feature in [json!({}), json!({"init":true,"capAdd":["NET_RAW"]})] {
        let f = feature_fixture(&json!({}), &label(&feature)?)?;
        succeeded(run(&f, "local", "up", &["--allow", "cap-add:NET_RAW"])?)?;
        fingerprints.push(container(&f, 1, "fingerprint")?);
    }
    assert_eq!(fingerprints.len(), 2);
    assert_eq!(fingerprints.first(), fingerprints.last());
    Ok(())
}

#[test]
fn legacy_feature_containers_resume_without_a_feature_build() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(&json!({}), &label(&json!({}))?)?;
        succeeded(run(&f, provider, "up", &[])?)?;
        // Pinned from this project's container created at 759a6f9, the
        // commit before Feature runtime metadata was applied.
        assert_eq!(
            container(&f, 1, "fingerprint")?,
            "v1:cdcfa797caf022231bc4503696d3e1cb57a44ec5fedfca3cb3482427153e1608"
        );
        set_label(&f, &label(&json!({"capAdd":["NET_RAW"]}))?)?;
        for state in ["running", "exited"] {
            fs::write(
                f.0.join(format!("containers/{:064x}/state", 1)),
                format!("{state}\n"),
            )?;
            fs::write(f.0.join("operations"), "")?;
            succeeded(run(&f, provider, "up", &[])?)?;
            assert_eq!(builds(&f)?, 1);
            assert!(!read(&f, "operations")?.lines().any(|op| op == "create"));
        }
    }
    Ok(())
}

#[test]
fn ssh_start_authorizes_feature_requests_when_the_container_is_missing() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({"capAdd":["CHOWN"]}),
            &label(&json!({"capAdd":["NET_RAW"]}))?,
        )?;
        grant(&f, provider, json!(["cap-add:CHOWN"]))?;
        succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
        fs::remove_dir_all(f.0.join("containers"))?;
        for name in ["create-args", "probe-create", "operations"] {
            fs::remove_file(f.0.join(name))?;
        }
        let stderr = failed(run(&f, provider, "ssh", &["--start"])?)?;
        assert!(
            stderr.contains(&format!(
                "cap-add:NET_RAW: rerun with sshpod up ... --allow cap-add:NET_RAW --provider {provider}"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("cap-add:CHOWN:"), "{stderr}");
        assert_eq!(builds(&f)?, 2);
        created_nothing(&f)?;
    }
    Ok(())
}

#[test]
fn rebuild_denies_feature_requests_before_any_probe_candidate_or_journal() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(&json!({"capAdd":["CHOWN"]}), &label(&json!({}))?)?;
        grant(&f, provider, json!(["cap-add:CHOWN"]))?;
        succeeded(run(&f, provider, "up", &[])?)?;
        let fingerprint = container(&f, 1, "fingerprint")?;
        set_label(&f, &label(&json!({"capAdd":["NET_RAW"],"init":true}))?)?;
        for name in ["create-args", "probe-create", "operations"] {
            fs::remove_file(f.0.join(name))?;
        }
        let config = read(&f, "sshpod/config.yaml")?;
        let stderr = failed(run(&f, provider, "rebuild", &[])?)?;
        assert!(
            stderr.contains(&format!(
                "cap-add:NET_RAW: use --allow cap-add:NET_RAW --provider {provider}"
            )),
            "{stderr}"
        );
        assert!(!stderr.contains("cap-add:CHOWN:"), "{stderr}");
        assert_eq!(builds(&f)?, 2);
        created_nothing(&f)?;
        assert_eq!(read(&f, "sshpod/config.yaml")?, config);
        assert_eq!(container(&f, 1, "state")?, "running\n");

        succeeded(run(
            &f,
            provider,
            "rebuild",
            &["--allow", "cap-add:NET_RAW"],
        )?)?;
        let args = container(&f, 2, "create-args")?;
        assert_eq!(values(&args, "--cap-add"), ["CHOWN", "NET_RAW"]);
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);
        assert_eq!(container(&f, 2, "fingerprint")?, fingerprint);
        assert_eq!(container(&f, 2, "state")?, "running\n");
    }
    Ok(())
}

#[test]
fn a_declared_feature_can_reuse_a_verified_base_id() -> Result<()> {
    for provider in ["local", "remote"] {
        let base = json!([
            {"id":FEATURE,"capAdd":["SYS_ADMIN"]},
            {"remoteUser":"base-user"}
        ]);
        let entries = json!([
            {"id":FEATURE,"capAdd":["SYS_ADMIN"]},
            {"remoteUser":"base-user"},
            {"id":FEATURE,"capAdd":["NET_RAW"]}
        ]);
        let f = feature_fixture(&json!({}), &entries)?;
        let up = |extra: &[&str]| {
            f.command(provider)
                .env("MAPPING_INFO", r#"[true,"5.6.0"]"#)
                .env("IMAGE_LABEL", json!(base.to_string()).to_string())
                .args(["up", "demo", "--provider", provider])
                .args(extra)
                .output()
        };
        let stderr = failed(up(&[])?)?;
        assert!(stderr.contains("cap-add:NET_RAW: use --allow"), "{stderr}");
        assert!(!stderr.contains("SYS_ADMIN"), "{stderr}");
        created_nothing(&f)?;

        succeeded(up(&["--allow", "cap-add:NET_RAW"])?)?;
        assert_eq!(values(&read(&f, "create-args")?, "--cap-add"), ["NET_RAW"]);
    }
    Ok(())
}

#[test]
fn unsupported_or_unattributable_feature_metadata_fails_before_creation() -> Result<()> {
    let undeclared = json!([
        {"remoteUser":"base-user"}, {"id":FEATURE}, {"id":"ghcr.io/x/dependency:1","init":true}
    ]);
    let cases = [
        (
            label(&json!({"privileged":true}))?,
            format!("Feature \"{FEATURE}\": unsupported property \"privileged\""),
        ),
        (
            label(&json!({"mounts":[]}))?,
            format!("Feature \"{FEATURE}\": unsupported property \"mounts\""),
        ),
        (
            label(&json!({"allow":["host-network"]}))?,
            format!("Feature \"{FEATURE}\": unsupported property \"allow\""),
        ),
        (
            json!([{"id":FEATURE,"init":true}]),
            "does not begin with the base image's entries".to_owned(),
        ),
        (
            undeclared,
            "Feature \"ghcr.io/x/dependency:1\" is not declared by the project".to_owned(),
        ),
    ];
    for provider in ["local", "remote"] {
        for (entries, message) in &cases {
            let f = feature_fixture(&json!({}), entries)?;
            grant(&f, provider, json!(["host-network", "cap-add:NET_RAW"]))?;
            let stderr = failed(run(&f, provider, "up", &[])?)?;
            assert!(stderr.contains(message.as_str()), "{entries}: {stderr}");
            assert!(!stderr.contains("Approved runtime setting"), "{stderr}");
            created_nothing(&f)?;
        }
    }
    Ok(())
}

#[test]
fn truncated_feature_label_stops_creation_before_user_mapping() -> Result<()> {
    let f = feature_fixture(&json!({"remoteUser":"dev"}), &json!([]))?;
    let label = format!(
        r#"[{{"remoteUser":"base-user"}},{{"id":"{FEATURE}","customizations":{{"note":"Dev's guide"#
    );
    fs::write(
        f.0.join("feature-inspection"),
        json!([BUILT, label, "root"]).to_string(),
    )?;
    let stderr = failed(run(&f, "local", "up", &[])?)?;
    assert!(
        stderr.contains("invalid JSON in Feature image devcontainer.metadata"),
        "{stderr}"
    );
    created_nothing(&f)
}

#[test]
fn final_configuration_entry_stays_inert() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({}),
            &json!([
                {"remoteUser":"base-user"}, {"id":FEATURE},
                {"capAdd":["SYS_ADMIN"], "privileged":true, "remoteUser":"feature-user"}
            ]),
        )?;
        let stderr = succeeded(run(&f, provider, "up", &[])?)?;
        assert!(!stderr.contains("requests runtime settings"), "{stderr}");
        let args = read(&f, "create-args")?;
        assert!(values(&args, "--cap-add").is_empty(), "{args}");
        assert!(!args.contains("SYS_ADMIN"), "{args}");
        assert!(args.contains("--user\n17:18\n"), "{args}");
        assert!(
            args.lines()
                .any(|arg| arg == "--userns=keep-id:uid=9,gid=10")
        );
        assert!(args
            .lines()
            .any(|arg| arg.starts_with("sshpod.image-metadata=") && arg.ends_with(":base-user")));
    }
    Ok(())
}

#[test]
fn feature_inspection_bounds_the_envelope_and_the_decoded_label_separately() -> Result<()> {
    const LIMIT: usize = 64 * 1024;
    let entries = label(&json!({}))?.to_string();
    let padded = |extra: usize, filler: &str| {
        format!("{entries}{}", filler.repeat(LIMIT - entries.len() + extra))
    };
    let escaped = label(&json!({"customizations":{"note":"\\".repeat(30_000)}}))?;
    for provider in ["local", "remote"] {
        for (label, error) in [
            (padded(0, " "), None),
            (escaped.to_string(), None),
            (
                padded(1, " "),
                Some("Feature image devcontainer.metadata exceeds 64 KiB"),
            ),
            (padded(LIMIT, "\t"), Some("inspection exceeds 256 KiB")),
        ] {
            let f = feature_fixture(&json!({}), &Value::Null)?;
            fs::write(
                f.0.join("feature-inspection"),
                serde_json::to_vec(&json!([BUILT, label, ""]))?,
            )?;
            let output = run(&f, provider, "up", &[])?;
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(
                output.status.success(),
                error.is_none(),
                "{provider}: {stderr}"
            );
            if let Some(error) = error {
                assert!(stderr.contains(error), "{stderr}");
                created_nothing(&f)?;
            }
            assert!(!f.0.join("feature-built").exists());
        }
    }
    Ok(())
}
