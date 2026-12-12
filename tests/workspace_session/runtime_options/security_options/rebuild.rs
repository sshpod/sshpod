use super::*;

fn created_fixture(provider: &str) -> Result<Fixture> {
    let f = namespace_fixture(Value::Null)?;
    script(
        &f.0.join("custom podman"),
        &include_str!("../../../fixtures/podman-rebuild.sh").replace(
            "case \"$1\" in",
            "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in",
        ),
    )?;
    write_config(
        &f,
        &json!({"securityOpt":["label=disable", "no-new-privileges"]}),
    )?;
    grant_provider(&f, provider)?;
    let created = f
        .command(provider)
        .args(["up", "demo", "--provider", provider])
        .output()?;
    ensure!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let path = f.0.join("sshpod/config.yaml");
    let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&path)?)?;
    config
        .get_mut("providers")
        .and_then(|providers| providers.get_mut(provider))
        .context("provider configuration")?
        .as_object_mut()
        .context("provider")?
        .remove("allow");
    fs::write(path, serde_saphyr::to_string(&config)?)?;
    Ok(f)
}

#[test]
fn fingerprintless_container_does_not_report_configured_elevations_in_effect() -> Result<()> {
    for provider in ["local", "remote"] {
        for state in ["running", "exited"] {
            let f = namespace_fixture(Value::Null)?;
            write_config(&f, &json!({"securityOpt":["label=disable"]}))?;
            let podman = f.0.join("custom podman");
            script(
                &podman,
                &fs::read_to_string(&podman)?
                    .replace(r#","sshpod.fingerprint":"%s""#, "")
                    .replace(r#" "$(cat fingerprint)""#, ""),
            )?;
            fs::write(f.0.join("state"), state)?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(output.status.success(), "{provider} {state}: {stderr}");
            assert!(
                stderr.contains("compatibility could not be verified"),
                "{stderr}"
            );
            assert!(!stderr.contains("in effect"), "{stderr}");
            assert!(!f.0.join("create-args").exists());
            assert_eq!(fs::read_to_string(f.0.join("state"))?.trim(), "running");
        }
    }
    Ok(())
}

#[test]
fn equivalent_security_forms_resume_without_grants() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = created_fixture(provider)?;
        let old = f.0.join(format!("containers/{:064x}", 1));
        let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
        for settings in [
            json!({"runArgs":["--security-opt=no-new-privileges", "--security-opt", "label=disable"]}),
            json!({"securityOpt":["no-new-privileges","label=disable","label=disable"],"runArgs":["--security-opt=label=disable"]}),
        ] {
            write_config(&f, &settings)?;
            for state in ["running", "exited"] {
                fs::write(old.join("state"), format!("{state}\n"))?;
                fs::write(f.0.join("operations"), "")?;
                let resumed = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                let stderr = String::from_utf8(resumed.stderr)?;
                ensure!(resumed.status.success(), "{stderr}");
                assert!(
                    stderr.contains("Elevated runtime settings in effect: selinux-label-disable"),
                    "{stderr}"
                );
                assert!(!stderr.contains("Approved runtime setting"), "{stderr}");
                assert!(!stderr.contains("in effect: no-new-privileges"), "{stderr}");
                assert_eq!(fs::read_to_string(old.join("fingerprint"))?, fingerprint);
                assert_eq!(fs::read_to_string(old.join("state"))?, "running\n");
                assert!(
                    !fs::read_to_string(f.0.join("operations"))?
                        .lines()
                        .any(|op| op == "create")
                );
            }
        }
    }
    Ok(())
}

#[test]
fn changed_security_options_require_drift_recovery_and_approved_rebuild() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = created_fixture(provider)?;
        let old = f.0.join(format!("containers/{:064x}", 1));
        let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
        write_config(
            &f,
            &json!({"securityOpt":["label=disable", "seccomp=unconfined"]}),
        )?;
        fs::write(f.0.join("operations"), "")?;
        let drift = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!drift.status.success());
        let stderr = String::from_utf8(drift.stderr)?;
        assert!(stderr.contains("configuration drift"), "{stderr}");
        assert!(
            stderr.contains(&format!("run sshpod rebuild demo --provider {provider}")),
            "{stderr}"
        );

        let marker = f.0.join("initialize-ran");
        write_config(
            &f,
            &json!({
                "securityOpt":["label=disable","seccomp=unconfined"],
                "initializeCommand":["touch",marker]
            }),
        )?;
        let settings = f.0.join("sshpod/config.yaml");
        let before = fs::read(&settings)?;
        let denied = f
            .command(provider)
            .args([
                "rebuild",
                "demo",
                "--provider",
                provider,
                "--allow",
                "selinux-label-disable",
            ])
            .output()?;
        assert!(!denied.status.success());
        assert!(String::from_utf8(denied.stderr)?.contains("--allow seccomp-unconfined"));
        assert!(!marker.exists());
        assert_eq!(fs::read(&settings)?, before);
        assert_eq!(fs::read_to_string(old.join("fingerprint"))?, fingerprint);
        assert!(
            !fs::read_to_string(f.0.join("operations"))?
                .lines()
                .any(|op| matches!(op, "create" | "start" | "stop" | "rename" | "rm" | "build"))
        );
        let rebuilt = f
            .command(provider)
            .args([
                "rebuild",
                "demo",
                "--provider",
                provider,
                "--allow",
                "selinux-label-disable",
                "--allow",
                "seccomp-unconfined",
            ])
            .output()?;
        ensure!(
            rebuilt.status.success(),
            "{}",
            String::from_utf8_lossy(&rebuilt.stderr)
        );
        assert!(marker.exists());
        assert!(!old.exists());
        let new = f.0.join(format!("containers/{:064x}", 2));
        assert_eq!(fs::read_to_string(new.join("state"))?, "running\n");
        assert_ne!(fs::read_to_string(new.join("fingerprint"))?, fingerprint);
    }
    Ok(())
}

#[test]
fn rebuild_adds_and_removes_no_new_privileges_without_grants() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        script(
            &f.0.join("custom podman"),
            include_str!("../../../fixtures/podman-rebuild.sh"),
        )?;
        let mut fingerprints = Vec::new();
        for (sequence, action, options) in [
            (1, "up", json!([])),
            (2, "rebuild", json!(["no-new-privileges"])),
            (3, "rebuild", json!([])),
        ] {
            write_config(&f, &json!({"securityOpt":options}))?;
            let output = f
                .command(provider)
                .args([action, "demo", "--provider", provider])
                .output()?;
            let stderr = String::from_utf8(output.stderr)?;
            ensure!(output.status.success(), "{provider} {action}: {stderr}");
            assert!(!stderr.contains("Approved runtime setting"), "{stderr}");
            let container = f.0.join(format!("containers/{sequence:064x}"));
            assert_eq!(fs::read_to_string(container.join("state"))?, "running\n");
            fingerprints.push(fs::read_to_string(container.join("fingerprint"))?);
            let args = fs::read_to_string(container.join("create-args"))?;
            let security_options = args
                .lines()
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|pair| pair.first() == Some(&"--security-opt"))
                .filter_map(|pair| pair.get(1).copied())
                .collect::<Vec<_>>();
            assert_eq!(
                security_options,
                if sequence == 2 {
                    vec!["no-new-privileges"]
                } else {
                    vec![]
                }
            );
        }
        let [original, hardened, restored] = fingerprints.as_slice() else {
            anyhow::bail!("expected three container fingerprints");
        };
        assert_ne!(original, hardened);
        assert_eq!(original, restored);
        assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("allow:"));
    }
    Ok(())
}
