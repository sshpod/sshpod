use super::*;

#[test]
fn status_uses_one_combined_inspection_and_sanitizes_observed_network_modes() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        fs::write(f.0.join("project/.devcontainer.json"), "invalid JSON")?;
        for state in ["running", "exited"] {
            for (mode, expected) in [
                ("host", "host"),
                ("HOST", "host"),
                ("pasta", "pasta"),
                ("slirp4netns", "slirp4netns"),
                ("bridge", "bridge"),
                ("private", "private"),
                ("none", "none"),
                ("default", "default"),
                ("ns:/NETWORK_SECRET", "namespace path"),
                ("container:NETWORK_SECRET", "another container"),
                ("pod", "pod"),
                ("pod:NETWORK_SECRET", "pod"),
                ("NETWORK_SECRET", "other network"),
            ] {
                fs::write(f.0.join("network-inspections"), "")?;
                let mut command = f.command(provider);
                command.env("STATE", state).env(
                    "RUNTIME_RESULT",
                    json!({
                        "NetworkMode":mode,"SecurityOpt":["label=disable"],"CapAdd":["NET_RAW"]
                    })
                    .to_string(),
                );
                let output = command
                    .args(["status", "demo", "--provider", provider, "--output", "json"])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let document: Value = serde_json::from_slice(&output.stdout)?;
                assert_eq!(document.get("network_mode"), Some(&json!(expected)));
                assert_eq!(
                    document.get("security_options"),
                    Some(&json!(["label=disable"]))
                );
                assert_eq!(
                    document.get("observed_capability_additions"),
                    Some(&json!(["NET_RAW"]))
                );
                assert_eq!(
                    fs::read_to_string(f.0.join("network-inspections"))?,
                    "observed\n"
                );
                assert!(!String::from_utf8(output.stdout)?.contains("NETWORK_SECRET"));
                let text = f
                    .command(provider)
                    .env("STATE", state)
                    .env("RUNTIME_RESULT", json!({"NetworkMode":mode}).to_string())
                    .args(["status", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    text.status.success(),
                    "{}",
                    String::from_utf8_lossy(&text.stderr)
                );
                let text = String::from_utf8(text.stdout)?;
                assert!(text.contains(&format!("Network mode: {expected}")));
                assert!(!text.contains("NETWORK_SECRET"), "{text}");
            }
        }
    }
    Ok(())
}

#[test]
fn network_observation_keeps_partial_fields_and_reports_missing_or_failed_data() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        for observation in [
            "{}",
            r#"{"NetworkMode":null}"#,
            r#"{"NetworkMode":{}}"#,
            r#"{"NetworkMode":42}"#,
            r#"{"NetworkMode":""}"#,
            "not JSON",
            r#"{"NetworkMode":"host""#,
            r#"["host",[],[]]"#,
            "failure",
        ] {
            let output = f
                .command(provider)
                .env("RUNTIME_RESULT", observation)
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let document: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(document.get("network_mode"), Some(&Value::Null));
            let text = f
                .command(provider)
                .env("RUNTIME_RESULT", observation)
                .args(["status", "demo", "--provider", provider])
                .output()?;
            ensure!(
                text.status.success(),
                "{}",
                String::from_utf8_lossy(&text.stderr)
            );
            assert!(String::from_utf8(text.stdout)?.contains("Network mode: unavailable"));
        }
        for observation in [
            json!({"NetworkMode":"host","SecurityOpt":42,"CapAdd":["NET_RAW"]}),
            json!({"NetworkMode":"host","SecurityOpt":["label=disable"],"CapAdd":{}}),
        ] {
            let output = f
                .command(provider)
                .env("RUNTIME_RESULT", observation.to_string())
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let document: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(document.get("network_mode"), Some(&json!("host")));
            assert_eq!(
                document.get("security_options"),
                Some(
                    &if observation.get("SecurityOpt").is_some_and(Value::is_array) {
                        json!(["label=disable"])
                    } else {
                        Value::Null
                    }
                )
            );
            assert_eq!(
                document.get("observed_capability_additions"),
                Some(&if observation.get("CapAdd").is_some_and(Value::is_array) {
                    json!(["NET_RAW"])
                } else {
                    Value::Null
                })
            );
        }
        fs::remove_file(f.0.join("network-inspections"))?;
        let output = f
            .command(provider)
            .env("STATE", "missing")
            .args(["status", "demo", "--provider", provider, "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(document.get("network_mode"), Some(&Value::Null));
        assert!(!f.0.join("network-inspections").exists());
    }
    Ok(())
}

#[test]
fn bounded_inspection_and_disconnect_do_not_claim_host_network_observations() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let oversized = json!({"NetworkMode":"host","padding":"x".repeat(70 * 1024)}).to_string();
        let output = f
            .command(provider)
            .env("RUNTIME_RESULT", oversized)
            .args(["status", "demo", "--provider", provider, "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(document.get("network_mode"), Some(&Value::Null));
        let output = f
            .command(provider)
            .env("RUNTIME_RESULT", "disconnected")
            .args(["status", "demo", "--provider", provider, "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(document.get("network_mode"), Some(&Value::Null));
        assert_eq!(
            document.get("state"),
            Some(&json!(if provider == "remote" {
                "unreachable"
            } else {
                "running"
            }))
        );
    }
    Ok(())
}
