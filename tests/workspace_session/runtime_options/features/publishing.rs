//! Feature authorization and publishing share creation and resume settings.

use super::*;

#[test]
fn remote_publishing_keeps_feature_authorization_labels_and_fingerprint_drift() -> Result<()> {
    publishing_with_features("remote")
}

#[test]
fn local_publishing_keeps_feature_authorization_labels_and_fingerprint_drift() -> Result<()> {
    publishing_with_features("local")
}

fn publishing_with_features(provider: &str) -> Result<()> {
    let f = feature_fixture(
        &json!({"appPort":[8080], "init":false}),
        &label(&json!({
            "init":true, "capAdd":["NET_RAW"], "securityOpt":["no-new-privileges"]
        }))?,
    )?;
    let podman = fs::read_to_string(f.0.join("custom podman"))?;
    super::super::app_port::publishing_podman(&f, &podman)?;
    let invoke = |action: &str, extra: &[&str]| {
        f.command(provider)
            .env("MAPPING_INFO", r#"[true,"5.6.0"]"#)
            .env("IMAGE_LABEL", r#""{\"remoteUser\":\"base-user\"}""#)
            .env("NETWORK_MODE", "pasta")
            .args([action, "demo", "--provider", provider])
            .args(extra)
            .output()
    };
    let denied = failed(invoke("up", &[])?)?;
    assert!(denied.contains("cap-add:NET_RAW"), "{denied}");
    created_nothing(&f)?;
    assert!(!read(&f, "sshpod/config.yaml")?.contains("pendingHook"));

    succeeded(invoke("up", &["--allow", "cap-add:NET_RAW"])?)?;
    let args = read(&f, "create-args")?;
    assert_eq!(values(&args, "--publish"), ["127.0.0.1:8080:8080/tcp"]);
    assert_eq!(values(&args, "--cap-add"), ["NET_RAW"]);
    assert_eq!(values(&args, "--security-opt"), ["no-new-privileges"]);
    assert!(args.lines().any(|arg| arg == "--init"));
    assert!(args.contains("sshpod.feature-runtime="), "{args}");
    let original = container(&f, 1, "fingerprint")?;
    let built = builds(&f)?;
    let resumed = succeeded(invoke("up", &[])?)?;
    assert!(resumed.contains("NET_RAW"), "{resumed}");
    assert_eq!(builds(&f)?, built);
    assert_eq!(container(&f, 1, "fingerprint")?, original);

    write_config(
        &f,
        &json!({"features":{FEATURE:{}}, "appPort":[8081], "init":false}),
    )?;
    let drift = failed(invoke("up", &[])?)?;
    assert!(drift.contains("configuration drift"), "{drift}");
    let denied = failed(invoke("rebuild", &[])?)?;
    assert!(denied.contains("cap-add:NET_RAW"), "{denied}");
    assert_eq!(container(&f, 1, "state")?, "running\n");
    assert!(!read(&f, "sshpod/config.yaml")?.contains("rebuild:"));
    succeeded(invoke("rebuild", &["--allow", "cap-add:NET_RAW"])?)?;
    assert_ne!(container(&f, 2, "fingerprint")?, original);
    assert_eq!(
        values(&read(&f, "create-args")?, "--publish"),
        ["127.0.0.1:8081:8081/tcp"]
    );
    Ok(())
}
