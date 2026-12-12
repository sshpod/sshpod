use super::*;

#[test]
fn attach_explains_raw_approval_and_existing_containers_survive_revocation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--init", "--cpus=1.250", "--shm-size=1g"]))?;
        let denied = f
            .command(provider)
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        assert!(!denied.status.success());
        assert!(
            String::from_utf8(denied.stderr)?
                .contains("rerun with sshpod up ... --allow raw-run-args")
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
        let path = f.0.join("sshpod/config.yaml");
        let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&path)?)?;
        config
            .get_mut("providers")
            .and_then(|p| p.get_mut(provider))
            .and_then(Value::as_object_mut)
            .context("provider")?
            .remove("allow");
        fs::write(path, serde_saphyr::to_string(&config)?)?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            fs::write(f.0.join("operations"), "")?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(
                stderr
                    .lines()
                    .filter_map(|line| line.split_once("Raw runtime option: ").map(|(_, arg)| arg))
                    .collect::<Vec<_>>(),
                ["runArgs[1] --cpus=1.250", "runArgs[2] --shm-size=1g"],
                "{provider} {state}: {stderr}"
            );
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
fn raw_changes_require_rebuild_and_denial_preserves_existing_container_and_journal() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        script(
            &f.0.join("custom podman"),
            &include_str!("../../../fixtures/podman-rebuild.sh").replace(
                "case \"$1\" in",
                "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in",
            ),
        )?;
        let mut fingerprints = Vec::new();
        for (sequence, args) in [
            (1, json!([])),
            (2, json!(["--shm-size=1g", "--cpus=2"])),
            (3, json!(["--shm-size=2g", "--cpus=2"])),
            (4, json!(["--cpus=2", "--shm-size=2g"])),
            (5, json!([])),
        ] {
            write_config(&f, &json!({"runArgs":args}))?;
            if sequence > 1 {
                let output = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                assert!(!output.status.success());
                assert!(String::from_utf8(output.stderr)?.contains("configuration drift"));
            }
            if sequence == 2 {
                let path = f.0.join("sshpod/config.yaml");
                let before = fs::read(&path)?;
                let marker = f.0.join("initialize-ran");
                write_config(
                    &f,
                    &json!({"runArgs":args,"initializeCommand":["touch",marker],"build":{"dockerfile":"Dockerfile"}}),
                )?;
                fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
                fs::write(f.0.join("operations"), "")?;
                let output = f
                    .command(provider)
                    .args(["rebuild", "demo", "--provider", provider])
                    .output()?;
                assert!(!output.status.success());
                assert!(String::from_utf8(output.stderr)?.contains("--allow raw-run-args"));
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
                write_config(&f, &json!({"runArgs":args}))?;
            }
            let action = if sequence == 1 { "up" } else { "rebuild" };
            let output = f
                .command(provider)
                .args([
                    action,
                    "demo",
                    "--provider",
                    provider,
                    "--allow",
                    "raw-run-args",
                ])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            fingerprints.push(fs::read_to_string(
                f.0.join(format!("containers/{sequence:064x}/fingerprint")),
            )?);
            assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("allow:"));
        }
        assert_eq!(fingerprints.first(), fingerprints.last());
        for pair in fingerprints.windows(2) {
            assert_ne!(pair.first(), pair.get(1));
        }
    }
    Ok(())
}

#[test]
fn legacy_container_reuse_does_not_apply_new_raw_options() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--shm-size=1g"]))?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?
                .replace(r#","sshpod.fingerprint":"%s""#, "")
                .replace(r#" "$(cat fingerprint)""#, ""),
        )?;
        fs::write(f.0.join("state"), "running")?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8(output.stderr)?.contains("compatibility could not be verified"));
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}
