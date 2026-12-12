use super::*;

fn template(property: &[&str], args: &[&str]) -> Result<RuntimeOptionsTemplate> {
    RuntimeOptionsTemplate::parse(
        &args
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        None,
        &property
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        &[],
    )
    .map_err(|errors| anyhow!("{errors:?}"))
}

#[test]
fn accepts_exact_tokens_in_properties_and_both_argument_forms() -> Result<()> {
    for (token, expected) in [
        ("label=disable", SecurityOption::LabelDisable),
        ("no-new-privileges", SecurityOption::NoNewPrivileges),
        ("seccomp=unconfined", SecurityOption::SeccompUnconfined),
        ("apparmor=unconfined", SecurityOption::ApparmorUnconfined),
    ] {
        let attached = format!("--security-opt={token}");
        for parsed in [
            template(&[token], &[])?,
            template(&[], &[&attached])?,
            template(&[], &["--security-opt", token])?,
        ] {
            assert_eq!(parsed.security_options(), [expected]);
            assert_eq!(literal(&parsed)?.security_options(), [expected]);
            assert_eq!(expected.as_str(), token);
        }
    }
    assert_eq!(literal(&template(&[], &[])?)?, RuntimeOptions::default());
    Ok(())
}

#[test]
fn unions_and_sorts_duplicates_without_losing_init_or_deferred_namespace() -> Result<()> {
    for namespace in ["keep-id", "${localEnv:NS}"] {
        let parsed = template(
            &["seccomp=unconfined", "label=disable", "label=disable"],
            &[
                "--init",
                "--security-opt=no-new-privileges",
                "--security-opt",
                "apparmor=unconfined",
                "--security-opt=label=disable",
                "--userns",
                namespace,
            ],
        )?;
        assert_eq!(parsed.needs_resolution(), namespace.contains("${"));
        assert_eq!(
            parsed
                .security_options()
                .iter()
                .map(|value| value.as_str())
                .collect::<Vec<_>>(),
            [
                "apparmor=unconfined",
                "label=disable",
                "no-new-privileges",
                "seccomp=unconfined"
            ]
        );
        let resolved = parsed
            .resolve_with(|value| {
                assert_eq!(value, "${localEnv:NS}");
                Ok("keep-id".into())
            })
            .map_err(|errors| anyhow!("{errors:?}"))?;
        assert!(resolved.init());
        assert_eq!(
            resolved.user_namespace(),
            Some(&UserNamespace::KeepId(None))
        );
        assert_eq!(resolved.security_options(), parsed.security_options());
    }
    Ok(())
}

#[test]
fn rejects_every_noncanonical_value_in_every_source() -> Result<()> {
    for value in [
        " ",
        " label=disable",
        "label=disable ",
        "label:disable",
        "label=disable,unmask=all",
        "LABEL=disable",
        "label=Disable",
        "label=disable-extra",
        "label=disabl\u{0435}",
        "seccomp=/host/profile.json",
        "unmask=all",
        "apparmor=profile",
        "no-new-privileges=true",
        "no-new-privileges=false",
        "label=disable\n",
        "label=disable\0",
        "${localEnv:OPTION:label=disable}",
        "$(id)",
        "label=disable;id",
    ] {
        let suffix = "unsupported security option; expected label=disable, no-new-privileges, seccomp=unconfined, or apparmor=unconfined";
        let property = RuntimeOptionsTemplate::parse(&[], None, &[value.to_owned()], &[])
            .err()
            .context("invalid property accepted")?;
        assert_eq!(property.len(), 1);
        assert_eq!(
            property.first().context("property error")?.to_string(),
            format!(
                "/securityOpt/0 {:?}: {suffix}",
                if value == "${localEnv:OPTION:label=disable}" {
                    "${localEnv:OPTION:\u{2026}}"
                } else {
                    value
                }
            )
        );
        let attached = format!("--security-opt={value}");
        for args in [vec!["--security-opt", value], vec![attached.as_str()]] {
            let diagnostic = first_error(&args)?;
            assert_eq!(diagnostic.kind, RuntimeErrorKind::UnsupportedSecurityOption);
            assert_eq!(diagnostic.index, args.len() - 1);
            assert!(diagnostic.to_string().ends_with(suffix));
            assert!(!diagnostic.to_string().contains('\0'));
            assert!(!diagnostic.to_string().contains('\n'));
        }
    }
    assert!(
        template(
            &["no-new-privileges"],
            &["--security-opt=no-new-privileges=false"]
        )
        .is_err()
    );
    assert!(
        template(
            &["no-new-privileges=false"],
            &["--security-opt=no-new-privileges"]
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn missing_and_empty_security_values_report_exact_locations() -> Result<()> {
    for (args, expected) in [
        (
            vec!["--security-opt"],
            r#"runArgs[0] "--security-opt": missing value for "--security-opt""#,
        ),
        (
            vec!["--security-opt="],
            r#"runArgs[0] "--security-opt=": empty value for "--security-opt""#,
        ),
        (
            vec!["--security-opt", ""],
            r#"runArgs[1] "": empty value for "--security-opt""#,
        ),
    ] {
        assert_eq!(first_error(&args)?.to_string(), expected);
    }
    let invalid =
        RuntimeOptionsTemplate::parse(&[], None, &["label=disable".into(), String::new()], &[])
            .err()
            .context("empty property accepted")?;
    assert_eq!(
        invalid
            .first()
            .context("empty property diagnostic")?
            .to_string(),
        r#"/securityOpt/1 "": empty value for "securityOpt""#
    );
    let invalid = errors(&["--security-opt", "--invalid"])?;
    assert_eq!(invalid.len(), 2);
    let [missing, unknown] = invalid.as_slice() else {
        anyhow::bail!("expected two errors")
    };
    assert_eq!(
        missing.kind,
        RuntimeErrorKind::MissingValue("--security-opt")
    );
    assert_eq!(unknown.index, 1);
    assert_eq!(unknown.kind, RuntimeErrorKind::UnknownOption);
    Ok(())
}

#[test]
fn exactly_4096_byte_security_elements_reach_token_validation() -> Result<()> {
    let value = "x".repeat(4096);
    // Joined runArgs include the option prefix in the element byte limit.
    let joined = format!(
        "--security-opt={}",
        "x".repeat(4096 - "--security-opt=".len())
    );
    let property = RuntimeOptionsTemplate::parse(&[], None, std::slice::from_ref(&value), &[])
        .err()
        .context("invalid property accepted")?;
    assert_eq!(property.len(), 1);
    let property_error = property.first().context("property diagnostic")?;
    assert!(property_error.to_string().starts_with("/securityOpt/0 \""));
    let split_error = first_error(&["--security-opt", &value])?;
    assert_eq!(split_error.index, 1);
    let joined_error = first_error(&[&joined])?;
    assert_eq!(joined_error.index, 0);
    for error in [property_error, &split_error, &joined_error] {
        assert_eq!(error.kind, RuntimeErrorKind::UnsupportedSecurityOption);
        assert!(error.element.len() <= 67);
        assert!(error.element.ends_with('\u{2026}'));
    }
    Ok(())
}

#[test]
fn bounds_diagnostics_and_redacts_environment_defaults() -> Result<()> {
    for size in [22, 4097, 1_000_000] {
        let value = "界".repeat(size);
        for args in [
            vec!["--security-opt".into(), value.clone()],
            vec![format!("--security-opt={value}")],
        ] {
            let invalid = RuntimeOptionsTemplate::parse(&args, None, &[], &[])
                .err()
                .context("oversized argument")?;
            assert_eq!(invalid.len(), 1);
            let error = invalid.first().context("length diagnostic")?;
            assert_eq!(
                error.kind,
                if size == 22 {
                    RuntimeErrorKind::UnsupportedSecurityOption
                } else {
                    RuntimeErrorKind::TooLong
                }
            );
            assert!(error.element.len() <= 67);
            assert!(error.element.ends_with('\u{2026}'));
        }
        let invalid = RuntimeOptionsTemplate::parse(&[], None, &[value], &[])
            .err()
            .context("oversized property")?;
        let error = invalid.first().context("property length diagnostic")?;
        assert_eq!(error.element, format!("{}\u{2026}", "界".repeat(21)));
        assert!(error.to_string().starts_with("/securityOpt/0 \""));
        assert_eq!(
            error.kind,
            if size == 22 {
                RuntimeErrorKind::UnsupportedSecurityOption
            } else {
                RuntimeErrorKind::SecurityOptTooLong
            }
        );
    }
    for scope in ["localEnv", "env", "containerEnv"] {
        let value = format!("${{{scope}:OPTION:SECRET_DEFAULT}}");
        let error = first_error(&["--security-opt", &value])?;
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("SECRET_DEFAULT"));
            assert!(text.contains(&format!("${{{scope}:OPTION:\u{2026}}}")));
        }
        let errors = RuntimeOptionsTemplate::parse(&[], None, &[value], &[])
            .err()
            .context("environment property accepted")?;
        let error = errors.first().context("property diagnostic")?;
        assert!(error.to_string().starts_with("/securityOpt/0 \""));
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("SECRET_DEFAULT"));
            assert!(text.contains(&format!("${{{scope}:OPTION:\u{2026}}}")));
        }
    }
    let legacy = parse(&["${localEnv:ARG}"])?;
    assert!(
        legacy
            .resolve_with(|_| Ok("--security-opt=label=disable".into()))
            .is_err()
    );
    Ok(())
}

#[test]
fn fixtures_preserve_schema_fields_and_apply_security_policy() -> Result<()> {
    for (fixture, valid) in [
        (
            include_str!("../../../../tests/fixtures/runtime-options/security-options.json"),
            true,
        ),
        (
            include_str!(
                "../../../../tests/fixtures/runtime-options/security-options-invalid.json"
            ),
            false,
        ),
    ] {
        let config = parse_bytes(
            ConfigOrigin::from_path("security.json".into(), None),
            fixture.as_bytes(),
        )?
        .validate()?;
        assert_eq!(
            config.runtime.security_opt,
            ["label=disable", "no-new-privileges"]
        );
        let parsed = normalize_runtime(&config);
        assert_eq!(parsed.is_ok(), valid);
        if let Ok(parsed) = parsed {
            assert_eq!(
                literal(&parsed)?.security_options(),
                [
                    SecurityOption::ApparmorUnconfined,
                    SecurityOption::LabelDisable,
                    SecurityOption::NoNewPrivileges,
                    SecurityOption::SeccompUnconfined,
                ]
            );
        }
    }
    Ok(())
}
