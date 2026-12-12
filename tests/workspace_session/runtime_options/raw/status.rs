use super::*;

#[test]
fn raw_status_uses_creation_metadata_and_isolates_invalid_labels() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        fs::write(f.0.join("project/.devcontainer.json"), "invalid json")?;
        for (state, label, expected) in [
            (
                "running",
                json!("v1:v1:test:--hostname,--ulimit,--cpus,--ulimit"),
                json!(["--hostname", "--ulimit", "--cpus", "--ulimit"]),
            ),
            ("exited", json!("v1:v1:test:--cpus"), json!(["--cpus"])),
            ("running", json!("v1:v1:test:"), json!([])),
            ("running", Value::Null, Value::Null),
            ("running", json!("v1:--hostname"), Value::Null),
            ("running", json!("v1:v1:image:--hostname"), Value::Null),
            (
                "running",
                json!("v1:v1:test:--hostname\nSECRET"),
                Value::Null,
            ),
            ("running", json!("v1:v1:test:--env-file"), Value::Null),
            (
                "running",
                json!(format!("v1:v1:test:{}", "x".repeat(1024))),
                Value::Null,
            ),
        ] {
            let observation = json!({"Fingerprint":"v1:test","RawRunArgs":label,"NetworkMode":"host","SecurityOpt":[],"CapAdd":["NET_RAW"]});
            let output = f
                .command(provider)
                .env("STATE", state)
                .env("RUNTIME_RESULT", observation.to_string())
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let document: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(
                document.get("state").and_then(Value::as_str),
                Some(if state == "exited" {
                    "stopped"
                } else {
                    "running"
                })
            );
            assert_eq!(document.get("recorded_raw_run_args"), Some(&expected));
            assert_eq!(document.get("network_mode"), Some(&json!("host")));
            assert_eq!(document.get("security_options"), Some(&json!([])));
            assert_eq!(
                document.get("observed_capability_additions"),
                Some(&json!(["NET_RAW"]))
            );
            let output = f
                .command(provider)
                .env("STATE", state)
                .env("RUNTIME_RESULT", observation.to_string())
                .args(["status", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8(output.stdout)?;
            assert!(!text.contains("SECRET"), "{text}");
            assert!(
                text.contains(if expected.is_null() {
                    "Recorded raw run args: unavailable"
                } else {
                    "recorded at creation"
                }),
                "{text}"
            );
        }
    }
    Ok(())
}
