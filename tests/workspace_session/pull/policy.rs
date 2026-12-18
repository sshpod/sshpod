//! Pull shares runtime authorization, saved identity, and verified config reads.
use super::{PullFixture, fixture_git, script};
use crate::Patch as _;
use anyhow::Result;
use serde_json::json;
use std::fs;

#[test]
fn pull_uses_verified_feature_environment_and_rejects_a_changed_label() -> Result<()> {
    const LABEL: &str =
        r#"[{"id":"example.invalid/features/tool:1","remoteEnv":{"Z_FEATURE":"feature-env"}}]"#;
    const BASE_DIGEST: &str = "229c9379fc1a6535fe795a471f7a7ac3e0b8a2556f633bf0f4ee7b0cb7293b06";
    const LABEL_DIGEST: &str = "f6dae8c0c4a5c24c62a63a9cf0e14d8f055a4623e1cf7acea9482501f3468624";
    let f = PullFixture::new()?;
    let podman = f.fixture.0.join("custom podman");
    let image_label = f.fixture.0.join("container-label");
    fs::write(&image_label, LABEL)?;
    let original = fs::read_to_string(&podman)?;
    let record = format!("v3:v1:pull:0/{BASE_DIGEST}///{LABEL_DIGEST}");
    let updated = original.patch(
        r#""sshpod.provider":"%s""#,
        &format!(r#""sshpod.provider":"%s","sshpod.fingerprint":"v1:pull","sshpod.image-metadata":"{record}""#),
    ).patch(
        "if [ \"$4\" = '{{json .Mounts}}'",
        "if [ \"$4\" = '{{index .Config.Labels \"devcontainer.metadata\"}}' ]; then cat \"$HOME/container-label\"; exit; fi\n if [ \"$4\" = '{{json .Mounts}}'",
    ).patch("'MODE=hi there'", "'MODE=hi there\nZ_FEATURE=feature-env'");
    script(&podman, &updated)?;
    let expected = f.update_upstream("with-environment")?;
    let output = f.pull()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(f.head()?, expected);
    fs::write(&image_label, LABEL.patch("feature-env", "tampered"))?;
    f.update_upstream("after-tampering")?;
    f.rejects("container Feature environment metadata changed since creation")?;
    assert_eq!(f.head()?, expected);
    Ok(())
}

#[test]
fn pull_checks_runtime_approval_and_app_port_before_git() -> Result<()> {
    for (settings, expected) in [
        (
            json!({"image":"alpine", "shutdownAction":"none", "capAdd":["NET_ADMIN"]}),
            "not approved",
        ),
        (
            json!({"image":"alpine", "shutdownAction":"none", "appPort":[8080]}),
            "could not confirm",
        ),
        (
            json!({"image":"alpine", "runArgs":["--privileged"]}),
            "privileged",
        ),
    ] {
        let f = PullFixture::new()?;
        let head = f.head()?;
        fs::write(f.checkout.join(".devcontainer.json"), settings.to_string())?;
        f.update_upstream("unfetched")?;
        f.rejects(expected)?;
        assert_eq!(f.head()?, head);
        assert!(!f.checkout.join(".git/FETCH_HEAD").exists());
    }
    Ok(())
}

#[test]
fn pull_uses_numeric_identity_and_refuses_a_changed_selector() -> Result<()> {
    let f = PullFixture::new()?;
    let podman = f.fixture.0.join("custom podman");
    let original = fs::read_to_string(&podman)?;
    let mapped = original.patch(
        r#""sshpod.provider":"%s""#,
        r#""sshpod.provider":"%s","sshpod.fingerprint":"v1:pull","sshpod.user-mapping":"v1:v1:pull:auto:1234:5678:0:0:remoteUser=developer""#,
    ).patch("[ \"$5\" = developer ]", "[ \"$5\" = 1234:5678 ]");
    assert_ne!(mapped, original);
    script(&podman, &mapped)?;
    assert!(f.pull()?.status.success());
    fs::write(
        f.checkout.join(".devcontainer.json"),
        r#"{"image":"alpine","remoteUser":"changed"}"#,
    )?;
    f.rejects("remoteUser changed since creation")?;
    Ok(())
}

#[test]
fn subdirectory_pull_requires_the_whole_checkout_mount_and_verifies_its_config() -> Result<()> {
    let f = PullFixture::new()?;
    let subdir = f.checkout.join("service");
    fs::create_dir(&subdir)?;
    fs::copy(
        f.checkout.join(".devcontainer.json"),
        subdir.join(".devcontainer.json"),
    )?;
    fixture_git(&f.checkout, &["add", "service"])?;
    fixture_git(
        &f.checkout,
        &["commit", "--no-gpg-sign", "-qm", "Add service"],
    )?;
    let settings = f.fixture.0.join("sshpod/config.yaml");
    let mut config = fs::read_to_string(&settings)?;
    config.push_str("targetOptions:\n  demo:\n    remote:\n      subdir: service\n      physicalSubdir: service\n");
    fs::write(settings, config)?;
    fs::write(
        f.fixture.0.join("mounts"),
        json!([{
            "Type":"bind", "Source":subdir, "Destination":subdir, "RW":true
        }])
        .to_string(),
    )?;
    f.rejects("no writable bind mount")?;
    f.mount("bind", true)?;
    assert!(f.pull()?.status.success());
    fs::remove_file(subdir.join(".devcontainer.json"))?;
    std::os::unix::fs::symlink("../.devcontainer.json", subdir.join(".devcontainer.json"))?;
    f.rejects("outside the workspace subdirectory")?;
    Ok(())
}

#[test]
fn pull_never_falls_back_from_a_bounded_configuration_read() -> Result<()> {
    let f = PullFixture::new()?;
    let head = f.head()?;
    fs::write(
        f.checkout.join(".devcontainer.json"),
        vec![b' '; 1024 * 1024 + 1],
    )?;
    f.rejects("exceeds the 1 MiB limit")?;
    assert_eq!(f.head()?, head);
    assert!(!f.checkout.join(".git/FETCH_HEAD").exists());
    Ok(())
}

#[test]
fn pull_authorizes_recorded_feature_requests_with_provider_grants() -> Result<()> {
    let f = PullFixture::new()?;
    let podman = f.fixture.0.join("custom podman");
    let original = fs::read_to_string(&podman)?;
    let recorded = original.patch(
        r#""sshpod.provider":"%s""#,
        r#""sshpod.provider":"%s","sshpod.fingerprint":"v1:pull","sshpod.feature-runtime":"v1:v1:pull:capAdd CHOWN""#,
    );
    assert_ne!(recorded, original);
    script(&podman, &recorded)?;
    f.rejects("rerun sshpod pull with --allow cap-add:CHOWN")?;
    assert!(!f.checkout.join(".git/FETCH_HEAD").exists());
    let settings_path = f.fixture.0.join("sshpod/config.yaml");
    let before = fs::read(&settings_path)?;
    let pull_once = || {
        f.fixture
            .command("remote")
            .env("CHECKOUT", &f.checkout)
            .args([
                "pull",
                "demo",
                "--provider",
                "remote",
                "--allow",
                "cap-add:CHOWN",
            ])
            .output()
    };
    let output = pull_once()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&settings_path)?, before);
    fs::write(
        f.checkout.join(".devcontainer.json"),
        r#"{"image":"alpine","capAdd":["NET_ADMIN"]}"#,
    )?;
    let output = pull_once()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("cap-add:NET_ADMIN"));
    fixture_git(&f.checkout, &["restore", ".devcontainer.json"])?;
    let settings = f.fixture.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    fs::write(
        settings,
        original.patch(
            "  remote:\n    type: ssh",
            "  remote:\n    allow: [cap-add:CHOWN]\n    type: ssh",
        ),
    )?;
    let output = f.pull()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn pull_agent_forwarding_respects_flags_and_provider_default() -> Result<()> {
    let f = PullFixture::new()?;
    let explicit = f
        .fixture
        .command("remote")
        .env("CHECKOUT", &f.checkout)
        .args(["pull", "demo", "--provider", "remote", "--forward-agent"])
        .output()?;
    assert!(!explicit.status.success());
    let stderr = String::from_utf8(explicit.stderr)?;
    assert!(
        stderr.contains("agent forwarding requires an agent mount"),
        "{stderr}"
    );

    let settings = f.fixture.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        original.patch(
            "  remote:\n    type: ssh",
            "  remote:\n    forwardAgent: true\n    type: ssh",
        ),
    )?;
    // Provider default warns and continues when the container has no agent mount.
    let defaulted = f.pull()?;
    assert!(
        defaulted.status.success(),
        "{}",
        String::from_utf8_lossy(&defaulted.stderr)
    );
    let warn = String::from_utf8(defaulted.stderr)?;
    assert!(
        warn.contains("Agent forwarding requires an agent mount"),
        "{warn}"
    );

    // --no-forward-agent suppresses the provider default cleanly.
    let opted_out = f
        .fixture
        .command("remote")
        .env("CHECKOUT", &f.checkout)
        .args(["pull", "demo", "--provider", "remote", "--no-forward-agent"])
        .output()?;
    assert!(
        opted_out.status.success(),
        "{}",
        String::from_utf8_lossy(&opted_out.stderr)
    );
    assert!(
        !String::from_utf8(opted_out.stderr)?.contains("Agent forwarding"),
        "opt-out must not warn about agent forwarding"
    );
    Ok(())
}
