use super::*;

fn template(properties: &[&str], args: &[&str]) -> Result<RuntimeOptionsTemplate> {
    RuntimeOptionsTemplate::parse(
        &args
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        None,
        &[],
        &properties
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
    )
    .map_err(|errors| anyhow!("{errors:?}"))
}

#[test]
fn accepts_every_grantable_capability_and_alias_in_each_source() -> Result<()> {
    for name in [
        "CHOWN",
        "DAC_OVERRIDE",
        "DAC_READ_SEARCH",
        "FOWNER",
        "FSETID",
        "KILL",
        "SETGID",
        "SETUID",
        "SETPCAP",
        "LINUX_IMMUTABLE",
        "NET_BIND_SERVICE",
        "NET_BROADCAST",
        "NET_ADMIN",
        "NET_RAW",
        "IPC_LOCK",
        "IPC_OWNER",
        "SYS_MODULE",
        "SYS_RAWIO",
        "SYS_CHROOT",
        "SYS_PTRACE",
        "SYS_PACCT",
        "SYS_BOOT",
        "SYS_NICE",
        "SYS_RESOURCE",
        "SYS_TIME",
        "SYS_TTY_CONFIG",
        "MKNOD",
        "LEASE",
        "AUDIT_WRITE",
        "AUDIT_CONTROL",
        "SETFCAP",
        "MAC_OVERRIDE",
        "MAC_ADMIN",
        "SYSLOG",
        "WAKE_ALARM",
        "BLOCK_SUSPEND",
        "AUDIT_READ",
        "PERFMON",
        "BPF",
        "CHECKPOINT_RESTORE",
    ] {
        for value in [
            name.to_owned(),
            name.to_ascii_lowercase(),
            format!("cAp_{}", name.to_ascii_lowercase()),
        ] {
            let joined = format!("--cap-add={value}");
            for parsed in [
                template(&[&value], &[])?,
                template(&[], &[&joined])?,
                template(&[], &["--cap-add", &value])?,
            ] {
                let runtime = literal(&parsed)?;
                assert_eq!(
                    runtime
                        .cap_add()
                        .iter()
                        .map(|value| value.as_str())
                        .collect::<Vec<_>>(),
                    [name]
                );
            }
        }
    }
    assert_eq!(literal(&template(&[], &[])?)?, RuntimeOptions::default());
    Ok(())
}

#[test]
fn merges_sources_canonically_before_namespace_resolution() -> Result<()> {
    let parsed = template(
        &["net_raw", "CaP_chown", "BPF", "NET_RAW"],
        &[
            "--cap-add=CAP_NET_ADMIN",
            "--cap-add",
            "chown",
            "--userns=${localEnv:NS}",
            "--security-opt=label=disable",
        ],
    )?;
    assert!(parsed.needs_resolution());
    assert_eq!(
        parsed
            .cap_add()
            .iter()
            .map(|value| value.as_str())
            .collect::<Vec<_>>(),
        ["BPF", "CHOWN", "NET_ADMIN", "NET_RAW"]
    );
    let runtime = parsed
        .resolve_with(|value| {
            assert_eq!(value, "${localEnv:NS}");
            Ok("keep-id".into())
        })
        .map_err(|errors| anyhow!("{errors:?}"))?;
    assert_eq!(runtime.cap_add(), parsed.cap_add());
    assert_eq!(runtime.security_options(), [SecurityOption::LabelDisable]);
    Ok(())
}

#[test]
fn rejects_invalid_names_without_trimming_splitting_or_substitution() -> Result<()> {
    for value in [
        "",
        " ",
        " NET_RAW",
        "NET_RAW ",
        "NET_RAW\n",
        "NET_RAW,NET_ADMIN",
        "12",
        "CAP_CAP_NET_RAW",
        "CAP_ NET_RAW",
        "unknown",
        "ＮＥＴ_RAW",
        "NET_RАW",
        "NET_RAW;id",
        "$(id)",
        "NET_RAW\0",
        "NET_RAW\t",
        "NET_RAW --privileged",
    ] {
        let property = RuntimeOptionsTemplate::parse(&[], None, &[], &[value.into()])
            .err()
            .context("invalid property accepted")?;
        assert_eq!(
            property.first().context("diagnostic")?.kind,
            RuntimeErrorKind::InvalidCapability
        );
        for args in [
            vec![format!("--cap-add={value}")],
            vec!["--cap-add".into(), value.into()],
        ] {
            let errors = RuntimeOptionsTemplate::parse(&args, None, &[], &[])
                .err()
                .context("invalid argument accepted")?;
            let error = errors.first().context("diagnostic")?;
            assert_eq!(error.index, args.len() - 1);
            assert_eq!(
                error.kind,
                if value.is_empty() {
                    RuntimeErrorKind::EmptyValue("--cap-add")
                } else {
                    RuntimeErrorKind::InvalidCapability
                }
            );
            assert!(!error.to_string().chars().any(char::is_control));
        }
        assert!(template(&["NET_RAW", value], &["--cap-add=NET_RAW"]).is_err());
    }
    for value in [
        "${localEnv:C:SECRET}",
        "${env:C:SECRET",
        "NET_${containerEnv:C:SECRET}",
        "${unknown:C}",
        "${",
    ] {
        let errors = RuntimeOptionsTemplate::parse(&[], None, &[], &[value.into()])
            .err()
            .context("variable accepted")?;
        let error = errors.first().context("diagnostic")?;
        assert_eq!(error.kind, RuntimeErrorKind::CapabilityVariable);
        assert!(error.to_string().starts_with("/capAdd/0 "));
        assert!(!error.to_string().contains("SECRET"));
        for args in [
            vec!["--cap-add", value],
            vec![&format!("--cap-add={value}")],
        ] {
            let error = first_error(&args)?;
            assert_eq!(error.kind, RuntimeErrorKind::CapabilityVariable);
            assert!(!format!("{error:?}").contains("SECRET"));
        }
    }
    Ok(())
}

#[test]
fn reports_precise_missing_empty_and_bounded_capability_diagnostics() -> Result<()> {
    for (args, expected) in [
        (
            vec!["--cap-add"],
            r#"runArgs[0] "--cap-add": missing value for "--cap-add""#,
        ),
        (
            vec!["--cap-add="],
            r#"runArgs[0] "--cap-add=": empty value for "--cap-add""#,
        ),
        (
            vec!["--cap-add", ""],
            r#"runArgs[1] "": empty value for "--cap-add""#,
        ),
    ] {
        assert_eq!(first_error(&args)?.to_string(), expected);
    }
    for next in ["--init", "-NET_RAW", "--", "-"] {
        let errors = errors(&["--cap-add", next])?;
        assert_eq!(
            errors.first().context("missing error")?.kind,
            RuntimeErrorKind::MissingValue("--cap-add")
        );
    }
    for size in [4096, 4097] {
        let value = "x".repeat(size);
        let errors = RuntimeOptionsTemplate::parse(&[], None, &[], std::slice::from_ref(&value))
            .err()
            .context("invalid property")?;
        let property = errors.first().context("diagnostic")?;
        assert_eq!(
            property.kind,
            if size == 4096 {
                RuntimeErrorKind::InvalidCapability
            } else {
                RuntimeErrorKind::CapAddTooLong
            }
        );
        let joined = format!("--cap-add={}", "x".repeat(size - "--cap-add=".len()));
        for error in [
            property.clone(),
            first_error(&["--cap-add", &value])?,
            first_error(&[&joined])?,
        ] {
            assert!(error.element.len() <= 67);
            assert!(error.to_string().len() < 220);
        }
        assert_eq!(
            first_error(&[&joined])?.kind,
            if size == 4096 {
                RuntimeErrorKind::InvalidCapability
            } else {
                RuntimeErrorKind::TooLong
            }
        );
        let spaced = first_error(&["--cap-add", &value])?;
        assert_eq!(spaced.index, 1);
        assert_eq!(
            spaced.kind,
            if size == 4096 {
                RuntimeErrorKind::InvalidCapability
            } else {
                RuntimeErrorKind::TooLong
            }
        );
    }
    let invalid = first_error(&["--cap-add", &"界".repeat(4096)])?;
    assert!(invalid.element.len() <= 67);
    Ok(())
}

#[test]
fn forbidden_aliases_invalidate_all_sources_including_compose_properties() -> Result<()> {
    for (value, setting) in [
        ("ALL", "cap-add:ALL"),
        (" cap_all ", "cap-add:ALL"),
        ("NET_RAW, SYS_ADMIN", "cap-add:SYS_ADMIN"),
        ("21", "cap-add:SYS_ADMIN"),
        (" NET_RAW, 21 \t", "cap-add:SYS_ADMIN"),
        ("CAP_21", "cap-add:SYS_ADMIN"),
    ] {
        assert!(GrantableCapability::parse(value).is_none());
        for compose in [false, true] {
            let mut document = if compose {
                serde_json::json!({"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace"})
            } else {
                serde_json::json!({"image":"base"})
            };
            document
                .as_object_mut()
                .context("object")?
                .insert("capAdd".into(), serde_json::json!(["NET_RAW", value]));
            let config = parse_bytes(
                ConfigOrigin::from_path("config.json".into(), None),
                &serde_json::to_vec(&document)?,
            )?
            .validate()?;
            let errors = normalize_runtime(&config)
                .err()
                .context("forbidden property accepted")?;
            let error = errors.first().context("diagnostic")?;
            assert_eq!(error.kind, RuntimeErrorKind::Forbidden(setting));
            assert!(error.to_string().starts_with("/capAdd/1 "));
        }
    }
    let value = format!("{},SYS_ADMIN", "x".repeat(5000));
    assert_eq!(
        first_error(&[&format!("--cap-add={value}")])?.kind,
        RuntimeErrorKind::Forbidden("cap-add:SYS_ADMIN")
    );
    let errors = RuntimeOptionsTemplate::parse(&[], None, &[], &[value])
        .err()
        .context("oversized forbidden property accepted")?;
    assert_eq!(errors.len(), 1);
    let error = errors.first().context("diagnostic")?;
    assert_eq!(error.kind, RuntimeErrorKind::Forbidden("cap-add:SYS_ADMIN"));
    assert!(error.to_string().starts_with("/capAdd/0 "));
    Ok(())
}

#[test]
fn fixtures_validate_shapes_and_normalize_capability_values() -> Result<()> {
    for (fixture, valid) in [
        (
            include_str!("../../../../tests/fixtures/runtime-options/capabilities.json"),
            true,
        ),
        (
            include_str!("../../../../tests/fixtures/runtime-options/capabilities-invalid.json"),
            false,
        ),
    ] {
        let config = parse_bytes(
            ConfigOrigin::from_path("capabilities.json".into(), None),
            fixture.as_bytes(),
        )?
        .validate()?;
        let parsed = normalize_runtime(&config);
        assert_eq!(parsed.is_ok(), valid);
        if let Ok(parsed) = parsed {
            assert_eq!(
                literal(&parsed)?
                    .cap_add()
                    .iter()
                    .map(|value| value.as_str())
                    .collect::<Vec<_>>(),
                ["CHOWN", "NET_RAW"]
            );
        }
    }
    for shape in [
        serde_json::json!(null),
        serde_json::json!("NET_RAW"),
        serde_json::json!([1]),
        serde_json::json!([false]),
        serde_json::json!({}),
    ] {
        let bytes = serde_json::to_vec(&serde_json::json!({"image":"base","capAdd":shape}))?;
        assert!(
            parse_bytes(ConfigOrigin::from_path("shape.json".into(), None), &bytes)
                .and_then(|parsed| parsed.validate().map_err(Into::into))
                .is_err()
        );
    }
    Ok(())
}
