use super::*;
use serde_json::json;

#[test]
fn host_network_forms_are_literal_and_survive_namespace_resolution() -> Result<()> {
    for args in [vec!["--network=host"], vec!["--network", "host"]] {
        let template = parse(&args)?;
        assert_eq!(template.network_mode(), Some(NetworkMode::Host));
        assert_eq!(literal(&template)?.network_mode(), Some(NetworkMode::Host));
    }
    let template = parse(&["--network=host", "--userns", "${localEnv:NS}"])?;
    assert!(template.needs_resolution());
    assert_eq!(template.network_mode(), Some(NetworkMode::Host));
    let resolved = template
        .resolve_with(|_| Ok("keep-id".into()))
        .map_err(|errors| anyhow!("{errors:?}"))?;
    assert_eq!(resolved.network_mode(), Some(NetworkMode::Host));
    assert_eq!(literal(&parse(&[])?)?.network_mode(), None);
    Ok(())
}

#[test]
fn every_nonliteral_or_nonhost_mode_is_rejected_in_both_forms() -> Result<()> {
    for value in [
        "bridge",
        "none",
        "private",
        "pasta",
        "slirp4netns",
        "project_default",
        "container:abc",
        "ns:/example/net",
        "host:foo",
        "host,bridge",
        " host",
        "host ",
        "HOST",
        "Host",
        "höst",
        "host\n",
        "${localEnv:NET:secret}",
        "${containerEnv:NET:secret}",
        "${localWorkspaceFolder}",
        "$(echo host)",
    ] {
        for args in [
            vec![format!("--network={value}")],
            vec!["--network".into(), value.into()],
        ] {
            let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
            let error = first_error(&refs)?;
            assert_eq!(error.index, args.len() - 1);
            let message = error.to_string();
            assert!(
                message.contains("unsupported network mode; only literal host is supported"),
                "{message}"
            );
            assert!(!message.contains("secret"), "{message}");
            assert!(!message.contains('\n'), "{message}");
        }
    }
    Ok(())
}

#[test]
fn repeats_are_rejected_and_duplicate_diagnostics_are_bounded() -> Result<()> {
    for (first, second) in [("host", "host"), ("host", "bridge"), ("bridge", "host")] {
        for detached in [false, true] {
            let args = if detached {
                vec![
                    "--network".to_owned(),
                    first.into(),
                    "--network".into(),
                    second.into(),
                ]
            } else {
                vec![format!("--network={first}"), format!("--network={second}")]
            };
            let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
            assert!(
                errors(&refs)?
                    .iter()
                    .any(|error| error.to_string().contains("repeated single-valued"))
            );
        }
    }
    for args in [
        vec!["--network=host", "--network", "host"],
        vec!["--network", "host", "--network=host"],
    ] {
        let error = first_error(&args)?;
        assert_eq!(
            error.kind,
            RuntimeErrorKind::Repeated {
                option: "--network",
                first: 0,
            }
        );
        assert_eq!(error.index, 2);
    }
    let oversized = "界".repeat(4096);
    for args in [
        vec![
            "--network=host".to_owned(),
            format!("--network={oversized}"),
        ],
        vec![
            "--network".into(),
            "host".into(),
            "--network".into(),
            oversized,
        ],
    ] {
        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        let errors = errors(&refs)?;
        assert_eq!(errors.len(), 1);
        assert!(errors.first().context("duplicate")?.to_string().len() < 300);
    }
    Ok(())
}

#[test]
fn network_values_are_consumed_without_consuming_following_options() -> Result<()> {
    let repeated = errors(&["--network", "--network=host"])?;
    assert_eq!(
        repeated
            .iter()
            .map(|error| (error.index, &error.kind))
            .collect::<Vec<_>>(),
        [
            (0, &RuntimeErrorKind::MissingValue("--network")),
            (
                1,
                &RuntimeErrorKind::Repeated {
                    option: "--network",
                    first: 0,
                },
            ),
        ]
    );
    for value in ["bridge".to_owned(), "x".repeat(4096), "界".repeat(1366)] {
        let errors = errors(&["--network", &value, "--init=false"])?;
        assert_eq!(errors.len(), 2);
        assert_eq!(errors.first().context("network error")?.index, 1);
        assert!(
            errors
                .get(1)
                .context("init error")?
                .to_string()
                .contains("takes no value")
        );
    }
    for args in [vec!["--network"], vec!["--network", "--init=false"]] {
        let errors = errors(&args)?;
        assert!(
            errors
                .first()
                .context("missing value")?
                .to_string()
                .contains("missing value")
        );
        assert_eq!(errors.len(), args.len());
    }
    for args in [vec!["--network="], vec!["--network", ""]] {
        assert!(first_error(&args)?.to_string().contains("empty value"));
    }
    for detached in [false, true] {
        let prefix = if detached { "" } else { "--network=" };
        for size in [4096, 4097] {
            let value = format!("{prefix}{}", "x".repeat(size - prefix.len()));
            let args = if detached {
                vec!["--network", &value]
            } else {
                vec![value.as_str()]
            };
            let message = first_error(&args)?.to_string();
            assert_eq!(message.contains("exceeds 4096"), size > 4096);
            assert!(message.len() < 300);
        }
    }
    Ok(())
}

#[test]
fn aliases_and_all_publish_spellings_are_always_rejected() -> Result<()> {
    for args in [vec!["--net=host"], vec!["--net", "host"]] {
        let error = first_error(&args)?;
        assert!(error.to_string().contains("use --network=host"));
    }
    for option in [
        "-p",
        "-p8080:80",
        "-P",
        "-itp8080:80",
        "-itP",
        "-ditp8080:80",
        "-p=80",
        "--publish",
        "--publish=8080:80",
        "--publish-all",
        "--publish-all=false",
    ] {
        let error = first_error(&[option])?;
        assert!(matches!(
            error.kind,
            RuntimeErrorKind::Forbidden("port publishing")
        ));
    }
    Ok(())
}

#[test]
fn forward_ports_conflict_even_when_namespace_is_deferred() -> Result<()> {
    for args in [
        json!(["--network=host", "--userns", "keep-id"]),
        json!(["--network=host", "--userns", "${localEnv:NS}"]),
        json!(["--network", "host", "--userns", "keep-id"]),
        json!(["--network", "host", "--userns", "${localEnv:NS}"]),
    ] {
        for ports in [json!([]), json!([8080]), json!(["db:5432"])] {
            let config = parse_bytes(
                ConfigOrigin::from_path("devcontainer.json".into(), None),
                &serde_json::to_vec(&json!({
                    "image":"base", "runArgs":args,
                    "forwardPorts":ports, "appPort":[]
                }))?,
            )?
            .validate()?;
            let result = normalize_runtime(&config);
            if ports.as_array().context("ports")?.is_empty() {
                assert!(result.is_ok());
            } else {
                let errors = result.err().context("port conflict")?;
                let message = errors.first().context("diagnostic")?.to_string();
                assert!(message.contains("/forwardPorts"));
                assert!(
                    message.contains(
                        "sshpod cannot relay or publish ports for host-network containers"
                    )
                );
                assert!(message.contains("Podman host directly"));
            }
        }
    }
    Ok(())
}
