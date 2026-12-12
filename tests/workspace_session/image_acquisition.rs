use super::{LIFECYCLE, command, fixture, success};
use anyhow::Result;
use serde_json::json;
use std::fs;

#[test]
fn rejects_invalid_inspection_and_labels_before_create() -> Result<()> {
    let id = super::super::ID;
    for (body, reason) in [
        (
            "not-json".into(),
            "invalid devcontainer.metadata image inspection",
        ),
        (
            json!(["not-an-id", null, ""]).to_string(),
            "invalid image ID",
        ),
        (
            json!([id, "not-json", ""]).to_string(),
            "invalid JSON in devcontainer.metadata",
        ),
        (
            json!([id, " ".repeat(65537), ""]).to_string(),
            "devcontainer.metadata exceeds 64 KiB",
        ),
    ] {
        let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
        fs::write(f.0.join("inspect-output"), body)?;
        let output = command(&f, "local", "up").output()?;
        let error = String::from_utf8(output.stderr)?;
        assert!(
            !output.status.success() && error.contains(reason),
            "{error}"
        );
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn classifies_failures_at_each_image_acquisition_step() -> Result<()> {
    for (key, code, missing, pulled, diagnostic) in [
        (
            "INSPECT_EXIT",
            "125",
            false,
            false,
            "image inspection failed",
        ),
        (
            "INSPECT_EXIT",
            "255",
            false,
            false,
            "provider \"remote\" is unreachable",
        ),
        (
            "EXISTS_EXIT",
            "255",
            true,
            false,
            "provider \"remote\" is unreachable",
        ),
        (
            "EXISTS_EXIT",
            "125",
            true,
            false,
            "image exists failed on provider \"remote\"",
        ),
        (
            "PULL_EXIT",
            "255",
            true,
            true,
            "provider \"remote\" is unreachable",
        ),
        (
            "PULL_EXIT",
            "125",
            true,
            true,
            "failed on provider \"remote\"",
        ),
    ] {
        let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
        if missing {
            fs::write(f.0.join("image-missing"), "")?;
        }
        let output = command(&f, "remote", "up").env(key, code).output()?;
        let error = String::from_utf8(output.stderr)?;
        assert!(
            !output.status.success() && error.contains(diagnostic),
            "{error}"
        );
        assert!(!f.0.join("create-args").exists());
        let operations = fs::read_to_string(f.0.join("image-operations"))?;
        assert_eq!(
            operations,
            if pulled {
                "inspect base\npull base\n"
            } else {
                "inspect base\n"
            }
        );
    }
    Ok(())
}

#[test]
fn a_hung_image_exists_check_fails_within_its_deadline() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
        fs::write(f.0.join("image-missing"), "")?;
        let start = std::time::Instant::now();
        let output = command(&f, provider, "up")
            .env("EXISTS_SLEEP", "30")
            .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
            .output()?;
        assert!(
            start.elapsed() < std::time::Duration::from_secs(15),
            "{provider}"
        );
        let error = String::from_utf8(output.stderr)?;
        assert!(
            !output.status.success() && error.contains("podman image exists on provider"),
            "{error}"
        );
        assert!(error.contains("did not finish within 2 seconds"), "{error}");
        assert!(!f.0.join("create-args").exists());
        assert_eq!(
            fs::read_to_string(f.0.join("image-operations"))?,
            "inspect base\n"
        );
    }
    Ok(())
}

#[test]
fn inspects_and_creates_by_the_built_image_id() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"build":{"dockerfile":"Dockerfile"}}))?;
    fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
    let id = "b".repeat(64);
    success(
        command(&f, "local", "up")
            .env("IMAGE_ID", &id)
            .env("IMAGE_LABEL", r#""{\"remoteUser\":\"built\"}""#),
    )?;
    assert_eq!(
        fs::read_to_string(f.0.join("image-operations"))?,
        format!("inspect {id}\n")
    );
    assert!(fs::read_to_string(f.0.join("create-args"))?.contains(&format!("--\n{id}\n")));
    assert!(fs::read_to_string(f.0.join("metadata-record"))?.ends_with(":built"));
    Ok(())
}
