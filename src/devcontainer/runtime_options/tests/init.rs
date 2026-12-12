use super::*;

#[test]
fn normalizes_every_property_and_flag_combination() -> Result<()> {
    for (property, flag, expected) in [
        (None, false, Some(false)),
        (Some(false), false, Some(false)),
        (Some(true), false, Some(true)),
        (None, true, Some(true)),
        (Some(false), true, None),
        (Some(true), true, Some(true)),
    ] {
        let mut document = serde_json::json!({"image":"base"});
        if let Some(value) = property {
            document
                .as_object_mut()
                .context("config object")?
                .insert("init".into(), value.into());
        }
        if flag {
            document
                .as_object_mut()
                .context("config object")?
                .insert("runArgs".into(), serde_json::json!(["--init"]));
        }
        let config = parse_bytes(
            ConfigOrigin::from_path("init.json".into(), None),
            &serde_json::to_vec(&document)?,
        )?
        .validate()?;
        assert_eq!(config.runtime.init, property.unwrap_or(false));
        assert_eq!(config.explicitly_set.contains("init"), property.is_some());
        let runtime = normalize_runtime(&config);
        if let Some(expected) = expected {
            let template = runtime.map_err(|errors| anyhow!("{errors:?}"))?;
            assert_eq!(literal(&template)?.init(), expected, "{document}");
        } else {
            let errors = runtime.err().context("explicit false must conflict")?;
            assert_eq!(
                errors.iter().map(ToString::to_string).collect::<Vec<_>>(),
                [r#"runArgs[0] "--init": conflicts with explicit "init": false"#]
            );
        }
    }
    Ok(())
}

#[test]
fn honors_library_built_init_without_presence_metadata() -> Result<()> {
    let mut config = parse_bytes(
        ConfigOrigin::from_path("init.json".into(), None),
        br#"{"image":"base"}"#,
    )?
    .validate()?;
    config.runtime.init = true;
    assert!(!config.explicitly_set.contains("init"));
    let template = normalize_runtime(&config).map_err(|errors| anyhow!("{errors:?}"))?;
    assert!(literal(&template)?.init());
    Ok(())
}

#[test]
fn merges_init_with_literal_and_deferred_namespaces_in_both_orders() -> Result<()> {
    for value in ["keep-id", "${localEnv:NS}"] {
        for mut args in [
            vec![format!("--userns={value}")],
            vec!["--userns".into(), value.into()],
        ] {
            for first in [false, true] {
                let index = if first { 0 } else { args.len() };
                args.insert(index, "--init".into());
                let template = RuntimeOptionsTemplate::parse(&args, None, &[], &[])
                    .map_err(|errors| anyhow!("{errors:?}"))?;
                assert_eq!(template.needs_resolution(), value.contains("${"));
                let options = template
                    .resolve_with(|source| {
                        assert_eq!(source, "${localEnv:NS}");
                        Ok("keep-id".into())
                    })
                    .map_err(|errors| anyhow!("{errors:?}"))?;
                assert!(options.init(), "{args:?}");
                assert_eq!(options.user_namespace(), Some(&UserNamespace::KeepId(None)));
                args.remove(index);
            }
        }
    }
    Ok(())
}

#[test]
fn reports_exact_init_errors_without_consuming_following_options() -> Result<()> {
    for (args, expected) in [
        (
            vec!["--init=true"],
            r#"runArgs[0] "--init=true": "--init" takes no value; use "--init" or the "init" property"#,
        ),
        (
            vec!["--init", "false"],
            r#"runArgs[1] "false": unexpected positional argument"#,
        ),
        (
            vec!["--init", "--init"],
            r#"runArgs[1] "--init": repeated single-valued option "--init" (first at runArgs[0])"#,
        ),
        (
            vec!["--userns", "--init"],
            r#"runArgs[0] "--userns": missing value for "--userns""#,
        ),
    ] {
        assert_eq!(
            errors(&args)?
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [expected]
        );
    }
    let repeated = errors(&["--init=false", "--init=true"])?;
    assert_eq!(
        repeated.iter().map(|error| &error.kind).collect::<Vec<_>>(),
        [
            &RuntimeErrorKind::UnexpectedInitValue,
            &RuntimeErrorKind::Repeated {
                option: "--init",
                first: 0
            },
            &RuntimeErrorKind::UnexpectedInitValue,
        ]
    );
    let independent = errors(&["--init", "--userns=keep-id", "--init", "--userns=keep-id"])?;
    assert_eq!(
        independent
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [
            r#"runArgs[2] "--init": repeated single-valued option "--init" (first at runArgs[0])"#,
            r#"runArgs[3] "--userns=keep-id": repeated single-valued option "--userns" (first at runArgs[1])"#,
        ]
    );
    Ok(())
}

#[test]
fn init_values_are_rejected_with_redacted_escaped_bounded_diagnostics() -> Result<()> {
    for value in [
        "true",
        "false",
        "",
        "1",
        "false\n--privileged",
        "$(id)",
        ";id",
    ] {
        let element = format!("--init={value}");
        assert_eq!(
            first_error(&[&element])?.to_string(),
            format!(
                "runArgs[0] {element:?}: \"--init\" takes no value; use \"--init\" or the \"init\" property"
            )
        );
    }
    for scope in ["localEnv", "env", "containerEnv"] {
        let element = format!("--init=${{{scope}:X:SENTINEL_DEFAULT}}");
        let error = first_error(&[&element])?;
        assert_eq!(error.kind, RuntimeErrorKind::UnexpectedInitValue);
        for rendered in [error.to_string(), format!("{error:?}")] {
            assert!(!rendered.contains("SENTINEL_DEFAULT"), "{rendered}");
            assert!(rendered.contains(&format!("${{{scope}:X:\u{2026}}}")));
        }
    }
    for size in [4097, 1_000_000] {
        let error = first_error(&[&format!("--init={}", "x".repeat(size))])?;
        assert_eq!(error.kind, RuntimeErrorKind::TooLong);
        assert!(error.element.len() <= 67);
    }
    for (element, kind) in [
        ("", RuntimeErrorKind::EmptyElement),
        ("true", RuntimeErrorKind::Positional),
        ("--in\u{0456}t", RuntimeErrorKind::UnknownOption),
        ("\u{2014}init", RuntimeErrorKind::Positional),
        ("--init;id", RuntimeErrorKind::UnknownOption),
        ("--init$(id)", RuntimeErrorKind::UnknownOption),
        ("--init-path=/bin/custom", RuntimeErrorKind::UnknownOption),
        ("--${localEnv:OPTION}", RuntimeErrorKind::NonLiteralName),
        ("${localEnv:OPTION}", RuntimeErrorKind::NonLiteralName),
    ] {
        let error = first_error(&["--init", element])?;
        assert_eq!(error.kind, kind, "{element}");
        assert_eq!(error.index, 1);
    }
    Ok(())
}

#[test]
fn init_fixtures_normalize_before_runtime_policy() -> Result<()> {
    for (fixture, accepted) in [
        (
            include_str!("../../../../tests/fixtures/runtime-options/init.json"),
            true,
        ),
        (
            include_str!("../../../../tests/fixtures/runtime-options/init-conflict.json"),
            false,
        ),
    ] {
        let config = parse_bytes(
            ConfigOrigin::from_path("init.json".into(), None),
            fixture.as_bytes(),
        )?
        .validate()?;
        assert_eq!(config.runtime.init, accepted);
        let runtime = normalize_runtime(&config);
        assert_eq!(runtime.is_ok(), accepted);
        if let Ok(template) = runtime {
            let options = literal(&template)?;
            assert!(options.init());
            assert_eq!(options.user_namespace(), Some(&UserNamespace::KeepId(None)));
        }
    }
    Ok(())
}
