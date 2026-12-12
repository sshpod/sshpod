//! Approval of Feature requests against the client's grants.

use super::*;

/// The approval messages, without the log prefix.
fn approved_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter_map(|line| line.get(line.find("Approved runtime setting")?..))
        .collect()
}

#[test]
fn elevated_feature_security_options_need_approval_unlike_no_new_privileges() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({}),
            &label(&json!({
                "securityOpt":["seccomp=unconfined", "label=disable", "no-new-privileges"]
            }))?,
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        for setting in ["seccomp-unconfined", "selinux-label-disable"] {
            assert!(
                stderr.contains(&format!(
                    "{setting}: use --allow {setting} --provider {provider}"
                )),
                "{stderr}"
            );
        }
        assert!(!stderr.contains("no-new-privileges: use"), "{stderr}");
        created_nothing(&f)?;

        let stderr = succeeded(run(
            &f,
            provider,
            "up",
            &[
                "--allow",
                "seccomp-unconfined",
                "--allow",
                "selinux-label-disable",
            ],
        )?)?;
        assert_eq!(approved_lines(&stderr).len(), 2, "{stderr}");
        let args = read(&f, "create-args")?;
        let mut options = values(&args, "--security-opt");
        options.sort_unstable();
        assert_eq!(
            options,
            ["label=disable", "no-new-privileges", "seccomp=unconfined"]
        );

        let f = feature_fixture(
            &json!({}),
            &label(&json!({"securityOpt":["no-new-privileges"]}))?,
        )?;
        let stderr = succeeded(run(&f, provider, "up", &[])?)?;
        assert!(approved_lines(&stderr).is_empty(), "{stderr}");
        let args = read(&f, "create-args")?;
        assert_eq!(values(&args, "--security-opt"), ["no-new-privileges"]);
    }
    Ok(())
}

#[test]
fn a_broad_grant_never_admits_a_feature_sys_admin() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({}),
            &label(&json!({"capAdd":["NET_RAW", "SYS_ADMIN"]}))?,
        )?;
        grant(
            &f,
            provider,
            json!([
                "host-network",
                "raw-run-args",
                "selinux-label-disable",
                "seccomp-unconfined",
                "apparmor-unconfined",
                "cap-add:NET_RAW"
            ]),
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains(
                "/capAdd/1 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it."
            ),
            "{stderr}"
        );
        assert!(approved_lines(&stderr).is_empty(), "{stderr}");
        created_nothing(&f)?;
    }
    Ok(())
}

#[test]
fn grants_are_read_before_the_feature_build() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(&json!({}), &label(&json!({"capAdd":["NET_RAW"]}))?)?;
        let config = f.0.join("sshpod/config.yaml");
        let original = fs::read_to_string(&config)?;
        grant(&f, provider, json!(["cap-add:NET_RAW"]))?;
        let granted = f.0.join("granted.yaml");
        fs::rename(&config, &granted)?;
        fs::write(&config, original)?;
        // The installers run while sshpod waits, and may rewrite the grants.
        script(
            &f.0.join("devcontainer"),
            &format!(
                r#"#!/bin/sh
set -eu
case "$1" in
    --version) echo 0.92.0 ;;
    build)
        echo build >> "$HOME/feature-builds"
        cp '{}' '{}'
        touch "$HOME/feature-built" ;;
    *) exit 96 ;;
esac
"#,
                granted.display(),
                config.display()
            ),
        )?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains(&format!(
                "cap-add:NET_RAW: use --allow cap-add:NET_RAW --provider {provider}"
            )),
            "{stderr}"
        );
        assert_eq!(builds(&f)?, 1);
        created_nothing(&f)?;
    }
    Ok(())
}

#[test]
fn dockerfile_sources_apply_feature_requests() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({"build":{"dockerfile":"Dockerfile"}}),
            &label(&json!({"init":true,"capAdd":["NET_RAW"]}))?,
        )?;
        fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
        let stderr = failed(run(&f, provider, "up", &[])?)?;
        assert!(
            stderr.contains(&format!(
                "cap-add:NET_RAW: use --allow cap-add:NET_RAW --provider {provider}"
            )),
            "{stderr}"
        );
        created_nothing(&f)?;
        succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
        let args = read(&f, "create-args")?;
        assert_eq!(values(&args, "--cap-add"), ["NET_RAW"]);
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);
        assert!(args.contains(&format!("\n{BUILT}\n")), "{args}");
    }
    Ok(())
}

#[test]
fn settings_requested_by_project_and_feature_are_approved_and_applied_once() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({"init":true,"capAdd":["NET_RAW"]}),
            &label(&json!({"init":true,"capAdd":["NET_RAW"]}))?,
        )?;
        let stderr = succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
        assert_eq!(
            approved_lines(&stderr),
            [
                format!("Approved runtime setting for provider \"{provider}\": cap-add:NET_RAW")
                    .as_str()
            ],
            "{stderr}"
        );
        let args = read(&f, "create-args")?;
        assert_eq!(values(&args, "--cap-add"), ["NET_RAW"]);
        assert_eq!(args.lines().filter(|arg| *arg == "--init").count(), 1);
    }
    Ok(())
}

/// The settings reported in effect, without the log prefix.
fn in_effect(stderr: &str) -> Vec<&str> {
    const PREFIX: &str = "Elevated runtime settings in effect: ";
    stderr
        .lines()
        .filter_map(|line| line.get(line.find(PREFIX)? + PREFIX.len()..))
        .collect()
}

#[test]
fn resumed_containers_report_the_feature_settings_recorded_at_creation() -> Result<()> {
    for provider in ["local", "remote"] {
        // CHOWN is in Podman's default set, so only the record shows that a
        // Feature requested it.
        let f = feature_fixture(
            &json!({}),
            &label(&json!({"init":true,"capAdd":["CHOWN"]}))?,
        )?;
        succeeded(run(&f, provider, "up", &["--allow", "cap-add:CHOWN"])?)?;
        let fingerprint = container(&f, 1, "fingerprint")?;
        assert_eq!(
            container(&f, 1, "feature-runtime")?,
            format!("v1:{fingerprint}:init,capAdd CHOWN")
        );
        let stderr = succeeded(run(&f, provider, "up", &[])?)?;
        assert_eq!(in_effect(&stderr), ["cap-add:CHOWN"], "{stderr}");
        assert_eq!(builds(&f)?, 1, "resuming does not rebuild the Features");

        let record = f.0.join(format!("containers/{:064x}/feature-runtime", 1));
        for forged in [
            format!("v1:{fingerprint}:capAdd SYS_ADMIN"),
            format!("v1:{fingerprint}:capAdd CHOWN,mounts /"),
            "v1:v1:other:capAdd CHOWN".to_owned(),
        ] {
            fs::write(&record, &forged)?;
            let stderr = succeeded(run(&f, provider, "up", &[])?)?;
            assert!(in_effect(&stderr).is_empty(), "{forged}: {stderr}");
        }
        fs::remove_file(&record)?;
        let stderr = succeeded(run(&f, provider, "up", &[])?)?;
        assert!(in_effect(&stderr).is_empty(), "{stderr}");
    }
    Ok(())
}

#[test]
fn containers_without_contributing_features_carry_an_empty_record() -> Result<()> {
    let f = feature_fixture(&json!({"capAdd":["CHOWN"]}), &label(&json!({}))?)?;
    succeeded(run(&f, "local", "up", &["--allow", "cap-add:CHOWN"])?)?;
    assert_eq!(
        container(&f, 1, "feature-runtime")?,
        format!("v1:{}:", container(&f, 1, "fingerprint")?)
    );
    let stderr = succeeded(run(&f, "local", "up", &[])?)?;
    assert_eq!(in_effect(&stderr), ["cap-add:CHOWN"], "{stderr}");
    Ok(())
}

#[test]
fn creation_overrides_image_feature_records_even_without_contributions() -> Result<()> {
    for provider in ["local", "remote"] {
        for project in [json!({}), json!({"features":{}})] {
            let f = feature_fixture(&project, &label(&json!({}))?)?;
            succeeded(run(&f, provider, "up", &[])?)?;
            let fingerprint = container(&f, 1, "fingerprint")?;
            fs::write(
                f.0.join("image-feature-runtime"),
                format!("v1:{fingerprint}:init,capAdd CHOWN"),
            )?;
            fs::remove_dir_all(f.0.join(format!("containers/{:064x}", 1)))?;
            succeeded(run(&f, provider, "up", &[])?)?;
            assert_eq!(container(&f, 2, "fingerprint")?, fingerprint);
            let args = read(&f, "create-args")?;
            let records: Vec<&str> = values(&args, "--label")
                .into_iter()
                .filter(|label| label.starts_with("sshpod.feature-runtime="))
                .collect();
            assert_eq!(
                records,
                [format!("sshpod.feature-runtime=v1:{fingerprint}:")]
            );
            assert_eq!(
                container(&f, 2, "feature-runtime")?,
                format!("v1:{fingerprint}:")
            );
            let stderr = succeeded(run(&f, provider, "up", &[])?)?;
            assert!(in_effect(&stderr).is_empty(), "{provider}: {stderr}");
            assert!(!args.lines().any(|arg| arg == "--init"));
            assert_eq!(values(&args, "--cap-add"), [] as [&str; 0]);
        }
    }
    Ok(())
}

#[test]
fn project_run_args_and_the_same_feature_request_apply_once() -> Result<()> {
    for provider in ["local", "remote"] {
        for project in [
            json!({"runArgs":["--init", "--cap-add=NET_RAW"]}),
            json!({"init":true,"capAdd":["NET_RAW"]}),
            json!({}),
        ] {
            let f = feature_fixture(
                &project,
                &label(&json!({"init":true,"capAdd":["NET_RAW"]}))?,
            )?;
            let stderr = succeeded(run(&f, provider, "up", &["--allow", "cap-add:NET_RAW"])?)?;
            assert_eq!(approved_lines(&stderr).len(), 1, "{project}: {stderr}");
            let args = read(&f, "create-args")?;
            assert_eq!(values(&args, "--cap-add"), ["NET_RAW"], "{project}");
            assert_eq!(
                args.lines().filter(|arg| *arg == "--init").count(),
                1,
                "{project}"
            );
        }
    }
    Ok(())
}

#[test]
fn rebuild_denies_feature_requests_for_a_dockerfile_source() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = feature_fixture(
            &json!({"build":{"dockerfile":"Dockerfile"}}),
            &label(&json!({}))?,
        )?;
        fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
        succeeded(run(&f, provider, "up", &[])?)?;
        set_label(&f, &label(&json!({"capAdd":["NET_RAW"]}))?)?;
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
        assert_eq!(builds(&f)?, 2);
        created_nothing(&f)?;
        assert_eq!(read(&f, "sshpod/config.yaml")?, config);
        assert_eq!(container(&f, 1, "state")?, "running\n");
    }
    Ok(())
}
