use serde_json::{Value, json};

use super::*;

fn normalized(settings: &Value) -> Result<Result<RuntimeOptionsTemplate, Vec<RuntimeOptionError>>> {
    let mut document = json!({"image":"base"});
    document
        .as_object_mut()
        .context("document")?
        .extend(settings.as_object().context("settings")?.clone());
    let config = parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        &serde_json::to_vec(&document)?,
    )?
    .validate()?;
    Ok(normalize_runtime(&config))
}

fn messages(settings: &Value) -> Result<Vec<String>> {
    Ok(normalized(settings)?
        .err()
        .with_context(|| format!("{settings} must be rejected"))?
        .iter()
        .map(ToString::to_string)
        .collect())
}

#[test]
fn literal_mappings_reach_resolved_options_in_canonical_order() -> Result<()> {
    let template = normalized(&json!({"appPort":["9000:90", 8080, "8080:8080"]}))?
        .map_err(|errors| anyhow!("{errors:?}"))?;
    let options = literal(&template)?;
    assert_eq!(
        options
            .published_ports()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["127.0.0.1:8080:8080/tcp", "127.0.0.1:9000:90/tcp"]
    );
    Ok(())
}

#[test]
fn host_network_rejects_nonempty_app_port_statically() -> Result<()> {
    for args in [
        json!(["--network=host"]),
        json!(["--network", "host", "--userns", "${localEnv:NS}"]),
    ] {
        for (ports, rejected) in [
            (json!([]), false),
            (json!(8080), true),
            (json!([8080]), true),
        ] {
            let result = normalized(&json!({"runArgs":args, "appPort":ports}))?;
            if !rejected {
                assert!(result.is_ok(), "{args} {ports}");
                continue;
            }
            let errors = result.err().context("conflict")?;
            let message = errors.first().context("diagnostic")?.to_string();
            assert!(message.starts_with("/appPort: "), "{message}");
            assert!(
                message.contains("cannot relay or publish ports for host-network"),
                "{message}"
            );
        }
    }
    Ok(())
}

#[test]
fn variables_are_unsupported_for_publishing_and_never_resolved() -> Result<()> {
    let errors = messages(&json!({"appPort":["${localEnv:PORT:8080}:80"]}))?;
    let message = errors.first().context("diagnostic")?;
    assert!(message.starts_with("/appPort/0 "), "{message}");
    assert!(message.contains("variables are not supported"), "{message}");
    // Diagnostics never echo environment defaults.
    assert!(!message.contains("8080"), "{message}");
    Ok(())
}

#[test]
fn runtime_and_app_port_errors_are_reported_together() -> Result<()> {
    let errors = messages(&json!({"runArgs":["--unknown"], "appPort":["80"]}))?;
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().any(|error| error.starts_with("runArgs[0]")));
    assert!(errors.iter().any(|error| error.starts_with("/appPort/0")));
    Ok(())
}

#[test]
fn raw_publishing_and_network_flags_are_rejected_with_or_without_app_port() -> Result<()> {
    for ports in [json!([]), json!([8080])] {
        for flag in [
            "-p",
            "-p=8080:80",
            "--publish=8080:80",
            "-P",
            "--publish-all",
            "--network=bridge",
            "--net=host",
            "--pod=shared",
            "--ip=10.0.0.2",
        ] {
            let errors =
                messages(&json!({"runArgs":["--shm-size=1g", flag], "appPort":ports.clone()}))?;
            assert!(
                errors.iter().any(|error| error.starts_with("runArgs[1] ")),
                "{flag} {ports}: {errors:?}"
            );
        }
        let template = normalized(&json!({"runArgs":["--shm-size=1g"], "appPort":ports}))?
            .map_err(|errors| anyhow!("{errors:?}"))?;
        assert_eq!(literal(&template)?.raw_run_args().len(), 1);
    }
    Ok(())
}

#[test]
fn compose_never_parses_app_port_even_after_library_mutation() -> Result<()> {
    let mut config = parse_bytes(
        ConfigOrigin::from_path("compose.json".into(), None),
        br#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace"}"#,
    )?
    .validate()?;
    config.ports.app = serde_json::from_value(json!(["${localEnv:PORT}", "not a port"]))?;
    let template = normalize_runtime(&config).map_err(|errors| anyhow!("{errors:?}"))?;
    assert_eq!(template.published_ports(), []);
    Ok(())
}
