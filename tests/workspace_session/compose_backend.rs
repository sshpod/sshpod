//! Verify how Compose workspaces treat the merged model the backend reports.

use std::fs;

use anyhow::Result;
use serde_json::json;

use super::{
    compose::{fixture, succeeded, workspace_command},
    compose_files::{configure, failed, files_containing, recorded_args, up_services},
};

const OVERRIDE: &str = "services:\n  app:\n    environment: {MODE: dev}\n";

#[test]
fn backend_failures_stop_before_up_without_echoing_diagnostics() -> Result<()> {
    let cases = [
        (
            "printf 'sentinel-backend-diagnostic\\n' >&2\nexit 1\n",
            "could not resolve the Compose model on provider",
        ),
        (
            "printf 'sentinel-backend-diagnostic\\n' >&2\nhead -c 2000000 /dev/zero >&2\nexit 3\n",
            "could not resolve the Compose model on provider",
        ),
        ("head -c 17000000 /dev/zero\n", "exceeds the 16 MiB limit"),
        (
            "printf 'sentinel-backend-diagnostic\\n' >&2\nexec sleep 5\n",
            "did not finish within 1 seconds",
        ),
    ];
    for provider in ["local", "remote"] {
        for (backend, expected) in cases {
            let f = fixture()?;
            fs::write(f.0.join("compose-model-script"), backend)?;
            let output = f
                .command(provider)
                .current_dir(f.0.join("project"))
                .args(["up", "demo", "--provider", provider])
                .env("SSHPOD_TEST_SHORT_COMPOSE_TIMEOUT", "1")
                .output()?;
            let error = String::from_utf8(output.stderr)?;
            assert!(!output.status.success(), "{provider}: {error}");
            assert!(error.contains(expected), "{provider}: {error}");
            assert!(!error.contains("sentinel"), "{provider}: {error}");
            assert!(f.0.join("compose-config-args").exists(), "{provider}");
            assert!(!f.0.join("compose-up-args").exists(), "{provider}");
        }
    }
    Ok(())
}

#[test]
fn malformed_merged_models_fail_without_echoing_their_values() -> Result<()> {
    const SENTINEL: &str = "sentinel-merged-secret";
    for provider in ["local", "remote"] {
        let f = fixture()?;
        let model = f.0.join("compose-model");
        fs::write(
            &model,
            format!(r#"{{"services":{{"app":{{"image":"alpine","profiles":"{SENTINEL}"}}}}}}"#),
        )?;
        let error = failed(&f, provider)?;
        assert!(error.contains("invalid Compose model"), "{error}");
        assert!(!error.contains(SENTINEL), "{error}");
        assert!(!f.0.join("compose-up-args").exists());
        let mut found = Vec::new();
        files_containing(&f.0, SENTINEL.as_bytes(), &mut found)?;
        assert_eq!(found, [model.display().to_string()]);
    }
    Ok(())
}

#[test]
fn invalid_backend_service_names_are_not_echoed() -> Result<()> {
    const SENTINEL: &str = "sentinel merged service";
    let f = fixture()?;
    let model = f.0.join("compose-model");
    // The profiled primary makes every unprofiled backend service a companion.
    fs::write(
        &model,
        serde_json::to_vec(&json!({"services": {"app": {"profiles": ["dev"]}, SENTINEL: {}}}))?,
    )?;
    configure(&f, &["../compose.yaml"], false)?;
    let error = failed(&f, "local")?;
    assert!(
        error.contains("the Compose backend reported an invalid service name"),
        "{error}"
    );
    assert!(!error.contains(SENTINEL), "{error}");
    let mut found = Vec::new();
    files_containing(&f.0, SENTINEL.as_bytes(), &mut found)?;
    assert_eq!(found, [model.display().to_string()]);
    assert!(!f.0.join("compose-up-args").exists());
    Ok(())
}

#[test]
fn malformed_model_shapes_and_merged_container_names_stop_before_up() -> Result<()> {
    for (model, expected) in [
        (json!([{"services": {}}]), "invalid Compose model"),
        (
            json!({"services": {"app": [], "db": []}}),
            "invalid Compose model",
        ),
        (
            json!({"services": {"app": {}, "db": {"container_name": null}}}),
            "Compose container_name is not supported",
        ),
        (
            json!({"services": {"app": {}, "db": {"container_name": "fixed"}}}),
            "Compose container_name is not supported",
        ),
    ] {
        let f = fixture()?;
        fs::write(f.0.join("compose-model"), serde_json::to_vec(&model)?)?;
        let error = failed(&f, "local")?;
        assert!(error.contains(expected), "{model}: {error}");
        assert!(f.0.join("compose-config-args").exists(), "{model}");
        assert!(!f.0.join("compose-up-args").exists(), "{model}");
    }
    Ok(())
}

#[test]
fn services_come_from_the_merged_model_and_profiles_stay_inactive() -> Result<()> {
    for (model, services) in [
        (
            json!({"services": {"app": {}, "db": {}, "tools": {"profiles": ["ops"]}}}),
            &[][..],
        ),
        // A later file gave the workspace service a profile.
        (
            json!({"services": {"app": {"profiles": ["dev"]}, "db": {}, "tools": {"profiles": ["ops"]}}}),
            &["--", "app", "db"],
        ),
    ] {
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        fs::write(f.0.join("compose-model"), serde_json::to_vec(&model)?)?;
        configure(&f, &["../compose.yaml", "compose.dev.yml"], false)?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        assert_eq!(up_services(&f)?, services);
        let up = recorded_args(&f, "compose-up-args")?;
        assert!(!up.iter().any(|arg| arg == "--profile"), "{up:?}");
    }
    let f = fixture()?;
    fs::write(
        f.0.join("compose-model"),
        serde_json::to_vec(&json!({"services": {"db": {}}}))?,
    )?;
    configure(&f, &["../compose.yaml"], true)?;
    let error = failed(&f, "local")?;
    assert!(
        error.contains("\"app\" in the merged Compose configuration"),
        "{error}"
    );
    assert!(!f.0.join("compose-up-args").exists());
    Ok(())
}
