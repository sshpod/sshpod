use super::*;

#[test]
fn ssh_relays_reject_unavailable_malformed_and_oversized_network_observations() -> Result<()> {
    let oversized = json!({"NetworkMode":"host","padding":"x".repeat(70 * 1024)}).to_string();
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        for observation in [
            "failure",
            "{}",
            r#"{"NetworkMode":null}"#,
            r#"{"NetworkMode":42}"#,
            r#"{"NetworkMode":""}"#,
            "not JSON",
            r#"{"NetworkMode":"host""#,
            oversized.as_str(),
        ] {
            for (action, check) in [
                ("ssh-proxy", false),
                ("ssh-proxy", true),
                ("ssh-config", true),
            ] {
                let mut command = f.command(provider);
                command.env("RUNTIME_RESULT", observation).args([
                    action,
                    "demo",
                    "--provider",
                    provider,
                    "--port",
                    "22",
                ]);
                if check {
                    command.arg("--check");
                }
                let output = command.output()?;
                assert!(!output.status.success());
                assert_eq!(output.stdout, [] as [u8; 0]);
                let error = String::from_utf8(output.stderr)?;
                assert!(error.contains("network mode is unavailable"), "{error}");
                assert!(!error.contains("SSH identification line"), "{error}");
                assert!(!error.contains("padding"), "{error}");
                assert!(!f.0.join("relay-executions").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn forwarding_rejects_observed_shared_or_unavailable_network_before_probe_or_listen() -> Result<()>
{
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        // The actual network wins even after the repository requests a default network.
        for observation in [
            json!({"NetworkMode":"host"}),
            json!({"NetworkMode":"HOST"}),
            json!({"NetworkMode":"ns:/private/NETWORK_SECRET"}),
            json!({"NetworkMode":format!("container:{}", "f".repeat(64))}),
            json!({"NetworkMode":"pod"}),
            json!({"NetworkMode":"pod:NETWORK_SECRET"}),
            json!({"NetworkMode":null}),
            json!({}),
            json!({"NetworkMode":42}),
        ] {
            for mapping in [None, Some("8080:8080")] {
                let mut command = f.command(provider);
                command
                    .env("RUNTIME_RESULT", observation.to_string())
                    .args(["forward", "demo", "--provider", provider]);
                if let Some(mapping) = mapping {
                    command.arg(mapping);
                }
                let output = command.output()?;
                assert!(!output.status.success());
                assert_eq!(output.stdout, [] as [u8; 0]);
                let error = String::from_utf8(output.stderr)?;
                assert!(error.contains("cannot relay ports"), "{error}");
                assert!(!error.contains("NETWORK_SECRET"), "{error}");
                assert!(!error.contains(&"f".repeat(64)), "{error}");
                assert!(!f.0.join("relay-executions").exists());
            }
        }
        let failed = f
            .command(provider)
            .env("RUNTIME_RESULT", "failure")
            .args(["forward", "demo", "--provider", provider, "8080"])
            .output()?;
        assert!(!failed.status.success());
        assert!(String::from_utf8(failed.stderr)?.contains("network mode is unavailable"));
        assert!(!f.0.join("relay-executions").exists());
    }
    Ok(())
}

#[test]
fn isolated_and_named_networks_allow_relays_despite_changed_host_configuration() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let path = f.0.join("project/.devcontainer.json");
        let mut document: Value = serde_json::from_slice(&fs::read(&path)?)?;
        document
            .as_object_mut()
            .context("config")?
            .insert("runArgs".into(), json!(["--network=host"]));
        fs::write(path, serde_json::to_vec(&document)?)?;
        script(
            &f.0.join("socat"),
            "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
        )?;
        for mode in ["pasta", "slirp4netns", "bridge", "custom-project-network"] {
            let output = f
                .command(provider)
                .env("RUNTIME_RESULT", json!({"NetworkMode":mode}).to_string())
                .args([
                    "ssh-config",
                    "--stdout",
                    "demo",
                    "--provider",
                    provider,
                    "--port",
                    "22",
                    "--check",
                ])
                .output()?;
            ensure!(
                output.status.success(),
                "{provider} {mode}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8(output.stdout)?.contains("ProxyCommand"));
        }
    }
    Ok(())
}

#[test]
fn forwarding_allowed_modes_reach_probe_and_listener_binding() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        fs::write(f.0.join("state"), "running")?;
        fs::write(f.0.join("fingerprint"), "legacy")?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?.replace(
                "                test -f state || exit 125",
                r#"                test -f state || exit 125
                case "$4" in *NetworkMode*)
                    printf '%s' "$RUNTIME_RESULT"; exit 0 ;;
                esac"#,
            ),
        )?;
        script(&f.0.join("socat"), "#!/bin/sh\nexit 0\n")?;
        let occupied = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let mapping = format!("{}:8080", occupied.local_addr()?.port());
        for mode in ["pasta", "bridge", "custom-project-network"] {
            fs::write(f.0.join("operations"), "")?;
            let output = f
                .command(provider)
                .env("RUNTIME_RESULT", json!({"NetworkMode":mode}).to_string())
                .args(["forward", "demo", "--provider", provider, &mapping])
                .output()?;
            assert!(!output.status.success());
            let error = String::from_utf8(output.stderr)?;
            assert!(!error.contains("cannot relay ports"), "{error}");
            assert!(error.contains("bind"), "{error}");
            assert!(
                fs::read_to_string(f.0.join("operations"))?
                    .lines()
                    .any(|op| op == "exec")
            );
        }
    }
    Ok(())
}
