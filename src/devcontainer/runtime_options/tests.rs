use anyhow::{Context, Result, anyhow};

use super::*;
use crate::devcontainer::{ConfigOrigin, Variables, normalize_runtime, parse_bytes};

mod app_port;
mod capabilities;
mod forbidden;
mod init;
mod network;
mod raw;
mod security_options;

fn parse(args: &[&str]) -> Result<RuntimeOptionsTemplate> {
    RuntimeOptionsTemplate::parse(
        &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        None,
        &[],
        &[],
    )
    .map_err(|errors| anyhow!("{errors:?}"))
}

fn errors(args: &[&str]) -> Result<Vec<RuntimeOptionError>> {
    RuntimeOptionsTemplate::parse(
        &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        None,
        &[],
        &[],
    )
    .err()
    .context("arguments should fail runtime parsing")
}

fn first_error(args: &[&str]) -> Result<RuntimeOptionError> {
    errors(args)?
        .into_iter()
        .next()
        .context("missing diagnostic")
}

fn literal(template: &RuntimeOptionsTemplate) -> Result<RuntimeOptions> {
    assert!(!template.needs_resolution());
    let mut calls = 0;
    let options = template
        .resolve_with(|_| {
            calls += 1;
            Err(anyhow!("literal options must not resolve variables"))
        })
        .map_err(|errors| anyhow!("{errors:?}"))?;
    assert_eq!(calls, 0, "literal options must not invoke substitution");
    Ok(options)
}

#[test]
fn parses_both_forms_into_typed_namespaces_without_changing_digits() -> Result<()> {
    assert_eq!(literal(&parse(&[])?)?, RuntimeOptions::default());
    for (value, expected) in [
        ("keep-id", UserNamespace::KeepId(None)),
        (
            "keep-id:uid=0001,gid=02",
            UserNamespace::KeepId(Some(IdMapping {
                uid: DecimalId("0001".into()),
                gid: DecimalId("02".into()),
            })),
        ),
        (
            "keep-id:uid=0,gid=4294967295",
            UserNamespace::KeepId(Some(IdMapping {
                uid: DecimalId("0".into()),
                gid: DecimalId("4294967295".into()),
            })),
        ),
    ] {
        let joined = format!("--userns={value}");
        for args in [vec![joined.as_str()], vec!["--userns", value]] {
            let options = literal(&parse(&args)?)?;
            assert_eq!(options.user_namespace, Some(expected.clone()));
            assert_eq!(options.user_namespace(), Some(&expected));
        }
    }
    Ok(())
}

#[test]
fn reports_exact_errors_and_original_value_indices() -> Result<()> {
    for (args, kind, index, expected) in [
        (
            vec!["--privileged"],
            RuntimeErrorKind::Forbidden("privileged"),
            0,
            r#"runArgs[0] "--privileged": runtime setting "privileged" is always rejected; approval cannot enable it."#,
        ),
        (
            vec!["--userns"],
            RuntimeErrorKind::MissingValue("--userns"),
            0,
            r#"runArgs[0] "--userns": missing value for "--userns""#,
        ),
        (
            vec![""],
            RuntimeErrorKind::EmptyElement,
            0,
            r#"runArgs[0] "": empty runArgs element"#,
        ),
        (
            vec!["--userns="],
            RuntimeErrorKind::EmptyValue("--userns"),
            0,
            r#"runArgs[0] "--userns=": empty value for "--userns""#,
        ),
        (
            vec!["--userns", ""],
            RuntimeErrorKind::EmptyValue("--userns"),
            1,
            r#"runArgs[1] "": empty value for "--userns""#,
        ),
        (
            vec!["--userns", "host"],
            RuntimeErrorKind::InvalidValue { resolved: false },
            1,
            r#"runArgs[1] "host": invalid value for "--userns"; expected keep-id or keep-id:uid=N,gid=N"#,
        ),
        (
            vec!["--userns=keep-id", "extra"],
            RuntimeErrorKind::Positional,
            1,
            r#"runArgs[1] "extra": unexpected positional argument"#,
        ),
        (
            vec!["--${localEnv:OPTION}", "keep-id"],
            RuntimeErrorKind::NonLiteralName,
            0,
            r#"runArgs[0] "--${localEnv:OPTION}": option names must be literal"#,
        ),
    ] {
        let actual = errors(&args)?;
        let first = actual.first().context("missing diagnostic")?;
        assert_eq!(first.kind, kind);
        assert_eq!(first.index, index);
        assert_eq!(first.to_string(), expected);
    }
    let missing = errors(&["--userns", "--privileged"])?;
    assert_eq!(missing.len(), 2);
    let [option, next] = missing.as_slice() else {
        anyhow::bail!("expected two diagnostics")
    };
    assert_eq!(option.kind, RuntimeErrorKind::MissingValue("--userns"));
    assert_eq!(next.kind, RuntimeErrorKind::Forbidden("privileged"));
    assert_eq!(next.index, 1);
    Ok(())
}

#[test]
fn duplicates_fail_across_forms_even_when_deferred() -> Result<()> {
    for first in [
        vec!["--userns=keep-id"],
        vec!["--userns", "keep-id"],
        vec!["--userns", "${localEnv:NS}"],
    ] {
        for second in [vec!["--userns=keep-id"], vec!["--userns", "${localEnv:NS}"]] {
            let mut args = first.clone();
            args.extend(second);
            let actual = errors(&args)?;
            assert_eq!(actual.len(), 1);
            let actual = actual.first().context("missing diagnostic")?;
            assert_eq!(
                actual.kind,
                RuntimeErrorKind::Repeated {
                    option: "--userns",
                    first: 0,
                }
            );
            assert_eq!(actual.index, first.len());
        }
    }
    assert_eq!(
        first_error(&["--userns", "keep-id", "--userns=keep-id"])?.to_string(),
        r#"runArgs[2] "--userns=keep-id": repeated single-valued option "--userns" (first at runArgs[0])"#
    );
    Ok(())
}

#[test]
fn rejects_invalid_mapping_spellings_and_unrecognized_options() -> Result<()> {
    let hundred_digits = format!("keep-id:uid={},gid=2", "9".repeat(100));
    for value in [
        hundred_digits.as_str(),
        "host",
        "keep-id:uid=+1,gid=2",
        "keep-id:uid= 1,gid=2",
        "keep-id:gid=1,uid=2",
        "keep-id:uid=١,gid=2",
        "keep-id:uid=１,gid=2",
        "keep-id:uid=4294967296,gid=0",
        "keep-id:uid=,gid=2",
        "keep-id:uid=1,gid=",
        "keep-id:uid=-1,gid=2",
        "keep-id:uid=1,gid=2,size=3",
        "keep-id ",
        " keep-id",
        "keep-id\n",
        "keep-id;touch /tmp/marker",
        "$(id)",
        "`id`",
        "keep-id|cat",
    ] {
        let actual = first_error(&["--userns", value])?;
        assert_eq!(
            actual.kind,
            RuntimeErrorKind::InvalidValue { resolved: false },
            "{value}"
        );
        assert_eq!(actual.index, 1);
    }
    for flag in [
        "-v",
        "-v/:/host",
        "--volume=/:/host",
        "--pid=host",
        "--name",
        "--rm",
        "-d",
        "--detach",
        "--entrypoint",
        "--label",
        "--label=sshpod.workspace=other",
        "--user",
        "--init-path",
        "--cap-drop=NET_RAW",
        "--security-opt-path=/profile",
        "--networking=host",
        "--hostname-file=x",
        "--usern=keep-id",
        "-keep-id",
        "-cap-add=NET_RAW",
        "-xp80",
        "-itxp80",
        "--",
        "-it",
        "--üserns=keep-id",
    ] {
        assert_eq!(
            first_error(&[flag])?.kind,
            RuntimeErrorKind::UnknownOption,
            "{flag}"
        );
    }
    assert_eq!(
        errors(&["-v", "/:/host"])?
            .get(1)
            .context("missing positional diagnostic")?
            .kind,
        RuntimeErrorKind::Positional
    );
    assert_eq!(
        first_error(&["--userns", "--privileged"])?.kind,
        RuntimeErrorKind::MissingValue("--userns")
    );
    assert_eq!(
        first_error(&["--userns=--privileged"])?.to_string(),
        r#"runArgs[0] "--userns=--privileged": invalid value for "--userns"; expected keep-id or keep-id:uid=N,gid=N"#
    );
    Ok(())
}

#[test]
fn enforces_element_and_id_limits_while_preserving_leading_zeros() -> Result<()> {
    for digits in [1, 31, 32, 33, 100] {
        let uid = format!("{}1", "0".repeat(digits - 1));
        let value = format!("keep-id:uid={uid},gid=02");
        let options = literal(&parse(&["--userns", &value])?)?;
        assert_eq!(
            options.user_namespace,
            Some(UserNamespace::KeepId(Some(IdMapping {
                uid: DecimalId(uid),
                gid: DecimalId("02".into()),
            })))
        );
    }
    for args in [
        vec!["x".repeat(4097)],
        vec!["--userns".into(), "x".repeat(4097)],
    ] {
        let actual = RuntimeOptionsTemplate::parse(&args, None, &[], &[])
            .err()
            .context("size limit")?;
        let actual = actual.first().context("missing diagnostic")?;
        assert_eq!(actual.kind, RuntimeErrorKind::TooLong);
        assert_eq!(actual.index, args.len() - 1);
    }
    assert_eq!(
        first_error(&[&"x".repeat(4096)])?.kind,
        RuntimeErrorKind::Positional
    );
    Ok(())
}

#[test]
fn deferred_values_retain_provenance_and_do_not_hide_static_errors() -> Result<()> {
    let template = parse(&["--userns", "${localEnv:NS}"])?;
    let Some(NamespaceSlot::Deferred { origin, .. }) = template.user_namespace else {
        anyhow::bail!("expected deferred namespace");
    };
    assert_eq!(origin.option_index, 0);
    assert_eq!(origin.value_index, Some(1));
    assert_eq!(origin.element, "${localEnv:NS}");
    for args in [
        vec!["--userns=${localEnv:NS}", "--privileged"],
        vec!["--userns", "${localEnv:NS}", "--privileged"],
        vec!["--privileged", "--userns=${localEnv:NS}"],
        vec!["--userns=${localEnv:NS}", "${localEnv:OPTION}"],
    ] {
        assert!(parse(&args).is_err(), "{args:?}");
    }
    Ok(())
}

#[test]
fn resolves_only_values_once_with_provider_defaults_and_mapping_components() -> Result<()> {
    let vars = Variables {
        source: "/src",
        folder: "/workspace",
        workspace: "demo",
        provider: "local",
    };
    for args in [
        vec!["--userns", "${localEnv:NS:keep-id:uid=0001,gid=02}"],
        vec!["--userns=keep-id:uid=${localEnv:UID},gid=${localEnv:GID:02}"],
        vec!["${localEnv:ARG}"],
    ] {
        let template = parse(&args)?;
        assert!(template.needs_resolution());
        let options = template
            .resolve_with(|value| {
                vars.substitute(
                    value,
                    |key| {
                        Ok(match key {
                            "UID" => Some("0001".into()),
                            "ARG" => Some("--userns=keep-id:uid=0001,gid=02".into()),
                            _ => None,
                        })
                    },
                    None,
                )
            })
            .map_err(|errors| anyhow!("{errors:?}"))?;
        assert_eq!(
            options.user_namespace(),
            Some(&UserNamespace::KeepId(Some(IdMapping {
                uid: DecimalId("0001".into()),
                gid: DecimalId("02".into()),
            })))
        );
    }
    let template = parse(&["--userns", "${localEnv:NS}"])?;
    for value in [
        "",
        "${localEnv:OTHER:keep-id}",
        "--userns=keep-id",
        "--init",
        "--privileged",
        "--cap-add=ALL",
        "--cap-add=SYS_ADMIN",
        "--cap-add=NET_RAW",
        "keep-id --privileged",
        "keep-id:uid=1,gid=2;id",
    ] {
        let actual = template
            .resolve_with(|source| vars.substitute(source, |_| Ok(Some(value.into())), None))
            .err()
            .context("resolved namespace must fail")?;
        assert_eq!(
            actual.first().context("missing diagnostic")?.to_string(),
            r#"runArgs[1] "${localEnv:NS}": invalid resolved value for "--userns"; expected keep-id or keep-id:uid=N,gid=N"#
        );
    }
    let template = parse(&["--userns", "${localEnv:UNSET}"])?;
    assert!(
        template
            .resolve_with(|value| vars.substitute(value, |_| Ok(None), None))
            .is_err()
    );
    Ok(())
}

#[test]
fn legacy_singleton_cannot_select_another_option_or_a_split_argument() -> Result<()> {
    let template = parse(&["${localEnv:ARG}"])?;
    for value in [
        "--init",
        "--privileged",
        "--userns keep-id",
        "--userns=keep-id --init",
        "--hostname=builder",
        "keep-id",
    ] {
        let errors = template
            .resolve_with(|_| Ok(value.into()))
            .err()
            .context("legacy argument must fail")?;
        assert_eq!(
            errors.first().context("missing diagnostic")?.to_string(),
            r#"runArgs[0] "${localEnv:ARG}": invalid resolved value for "--userns"; expected --userns=keep-id or --userns=keep-id:uid=N,gid=N"#
        );
    }
    assert!(parse(&["${localEnv:ARG}", "--userns=keep-id"]).is_err());
    assert!(parse(&["--userns${localEnv:SUFFIX}"])?.needs_resolution());
    Ok(())
}

#[test]
fn legacy_singleton_requires_a_namespace_prefix_and_resolvable_expressions() -> Result<()> {
    for element in [
        "--privileged${localEnv:X}",
        "--name=evil${localEnv:X}",
        "--host${localEnv:N}=builder",
        "${localEnv:INCOMPLETE",
        " ${localEnv:A}",
    ] {
        let error = first_error(&[element])?;
        assert_eq!(error.index, 0);
    }
    for element in [
        "${localEnv:ARG}",
        "${localEnv:A}${localEnv:B}",
        "${localEnv:A}literal${localEnv:B}",
        "${localEnv:USERNS_FLAG:--userns}=keep-id",
        "--user${localEnv:SUFFIX:ns=keep-id}",
    ] {
        assert!(parse(&[element])?.needs_resolution());
    }
    Ok(())
}

#[test]
fn unresolvable_expressions_are_static_invalid_values() -> Result<()> {
    for expression in [
        "${localEnv:NS",
        "${containerEnv:NS}",
        "${unknown:x}",
        "${localEnv:INVALID-NAME}",
        "${localEnv:NS}${unknown:x}",
        "${localEnv:NS}${env:INCOMPLETE",
    ] {
        for args in [
            vec![format!("--userns={expression}")],
            vec!["--userns".to_owned(), expression.to_owned()],
        ] {
            let errors = RuntimeOptionsTemplate::parse(&args, None, &[], &[])
                .err()
                .context("unresolvable expression must fail static parsing")?;
            assert_eq!(
                errors.first().context("missing diagnostic")?.kind,
                RuntimeErrorKind::InvalidValue { resolved: false },
                "{args:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn missing_values_leave_every_dash_prefixed_element_unconsumed() -> Result<()> {
    for (next, diagnostic) in [
        ("-keep-id", "unknown runtime option"),
        ("-", "unknown runtime option"),
        ("--", "unknown runtime option"),
    ] {
        let actual = errors(&["--userns", next])?;
        assert_eq!(
            actual.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                r#"runArgs[0] "--userns": missing value for "--userns""#.to_owned(),
                format!("runArgs[1] {next:?}: {diagnostic}"),
            ]
        );
    }
    Ok(())
}

#[test]
fn resolution_failure_is_distinct_from_invalid_resolved_value() -> Result<()> {
    let actual = parse(&["--userns=${localEnv:NS}"])?
        .resolve_with(|_| Err(std::io::Error::other("lookup failed").into()))
        .err()
        .context("resolution must fail")?;
    assert_eq!(
        actual.first().context("missing diagnostic")?.to_string(),
        r#"runArgs[0] "--userns=${localEnv:NS}": could not resolve a variable in this element"#
    );
    let error = actual.first().context("missing diagnostic")?;
    assert_eq!(error.kind, RuntimeErrorKind::ResolutionFailed);
    let source = std::error::Error::source(error).context("missing resolver cause")?;
    assert!(source.downcast_ref::<std::io::Error>().is_some());
    assert_eq!(source.to_string(), "lookup failed");
    Ok(())
}

#[test]
fn rejects_oversized_resolved_values_without_echoing_them() -> Result<()> {
    for args in [vec!["--userns", "${localEnv:NS}"], vec!["${localEnv:NS}"]] {
        let actual = parse(&args)?
            .resolve_with(|_| Ok("x".repeat(4097)))
            .err()
            .context("resolved size limit")?;
        let error = actual.first().context("missing diagnostic")?;
        assert_eq!(error.kind, RuntimeErrorKind::TooLong);
        assert!(!error.to_string().contains("xxxx"));
    }
    Ok(())
}

#[test]
fn diagnostics_redact_every_environment_scope_including_incomplete_expressions() -> Result<()> {
    for scope in ["localEnv", "env", "containerEnv"] {
        for end in ["}", ""] {
            let element = format!("--unknown=${{{scope}:X:SENTINEL_DEFAULT{end}");
            let error = first_error(&[&element])?;
            for rendered in [error.to_string(), format!("{error:?}")] {
                assert!(!rendered.contains("SENTINEL_DEFAULT"), "{rendered}");
                assert!(
                    rendered.contains(&format!("${{{scope}:X:\u{2026}{end}")),
                    "{rendered}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn oversized_diagnostics_store_a_bounded_redacted_prefix() -> Result<()> {
    for size in [4097, 1_000_000] {
        for prefix in ["x", "\u{00e9}", "${env:X:SENTINEL_DEFAULT}"] {
            let element = format!("{prefix}{}", "x".repeat(size));
            let error = first_error(&[&element])?;
            assert!(error.element.len() <= 67);
            assert!(error.element.ends_with('\u{2026}'));
            assert!(error.to_string().len() < 150);
            assert!(!format!("{error:?}").contains("SENTINEL_DEFAULT"));
        }
    }
    Ok(())
}

#[test]
fn diagnostics_redact_defaults_environment_values_and_callback_errors() -> Result<()> {
    let source = "${localEnv:NS:SENTINEL_DEFAULT}";
    let template = parse(&["--userns", source])?;
    for result in [Ok("SENTINEL_ENV".to_owned()), Err("SENTINEL_CALLBACK")] {
        let actual = template
            .resolve_with(|_| result.clone().map_err(|message| anyhow!(message)))
            .err()
            .context("expected failure")?;
        let first = actual.first().context("missing diagnostic")?;
        let output = format!("{actual:?} {first}");
        for secret in ["SENTINEL_DEFAULT", "SENTINEL_ENV", "SENTINEL_CALLBACK"] {
            assert!(!output.contains(secret), "{output}");
        }
        assert!(first.to_string().contains("${localEnv:NS:\u{2026}}"));
    }
    let source = "--unknown=${localEnv:X:SENTINEL_DEFAULT}\n${localEnv:Y:SENTINEL_DEFAULT}";
    let actual = first_error(&[source, "--privileged"])?.to_string();
    assert!(!actual.contains("SENTINEL_DEFAULT"));
    assert!(actual.contains("\\n"));
    assert!(!actual.contains('\n'));
    Ok(())
}

#[test]
fn environment_arguments_keep_their_names_and_withhold_their_values() -> Result<()> {
    let unknown = |index: usize, element: &str| {
        format!("runArgs[{index}] {element:?}: unknown runtime option")
    };
    let publishing = |index: usize, element: &str| {
        format!(
            "runArgs[{index}] {element:?}: runtime setting \"port publishing\" is always rejected; approval cannot enable it."
        )
    };
    for (args, expected) in [
        (
            &["--env=TOKEN=fixture-value"][..],
            vec![unknown(0, "--env=TOKEN=<redacted>")],
        ),
        (
            &["--env-merge=TOKEN=fixture-value=more"],
            vec![unknown(0, "--env-merge=TOKEN=<redacted>")],
        ),
        (
            &["-eTOKEN=fixture-value"],
            vec![unknown(0, "-eTOKEN=<redacted>")],
        ),
        (
            &["-e=TOKEN=fixture-value"],
            vec![unknown(0, "-e=TOKEN=<redacted>")],
        ),
        (
            &["-iteTOKEN=fixture-value"],
            vec![unknown(0, "-iteTOKEN=<redacted>")],
        ),
        // Any boolean flag may precede `-e` in a cluster, not only the
        // three a session usually has.
        (
            &["-qeTOKEN=fixture-value"],
            vec![unknown(0, "-qeTOKEN=<redacted>")],
        ),
        (
            &["-qie=TOKEN=fixture-value"],
            vec![unknown(0, "-qie=TOKEN=<redacted>")],
        ),
        (
            &["-qe", "TOKEN=fixture-value", "--unknown"],
            vec![unknown(0, "-qe"), unknown(2, "--unknown")],
        ),
        (&["-itZe", "TOKEN=fixture-value"], vec![unknown(0, "-itZe")]),
        // A cluster refused for another of its flags still owns the
        // assignment that follows it.
        (
            &["-Pe", "TOKEN=fixture-value", "--unknown"],
            vec![publishing(0, "-Pe"), unknown(2, "--unknown")],
        ),
        (
            &["-itPe", "-TOKEN=fixture-value"],
            vec![publishing(0, "-itPe")],
        ),
        (
            &["-PeTOKEN=fixture-value"],
            vec![publishing(0, "-PeTOKEN=<redacted>")],
        ),
        // The assignment in the next element belongs to the option.
        (
            &["--env", "TOKEN=fixture-value", "--unknown"],
            vec![unknown(0, "--env"), unknown(2, "--unknown")],
        ),
        // Podman reads the element after the option as its value, even one
        // that starts with a dash.
        (
            &["-e", "TOKEN=fixture-value", "-e", "--unknown"],
            vec![unknown(0, "-e"), unknown(2, "-e")],
        ),
        (
            &["--env", "-TOKEN=fixture-value", "--unknown"],
            vec![unknown(0, "--env"), unknown(2, "--unknown")],
        ),
        // Nothing to withhold: a name alone, a file path, another option.
        (&["--env=TOKEN"], vec![unknown(0, "--env=TOKEN")]),
        (
            &["--env-file=/run/fixture"],
            vec![unknown(0, "--env-file=/run/fixture")],
        ),
        (&["--label=a=b"], vec![unknown(0, "--label=a=b")]),
        // A value-taking flag ends its cluster: what follows is its value,
        // not an environment option, and the next element stands alone.
        (
            &["-vexample=/data", "positional"],
            vec![
                unknown(0, "-vexample=/data"),
                "runArgs[1] \"positional\": unexpected positional argument".to_owned(),
            ],
        ),
        (&["-lexample=1"], vec![unknown(0, "-lexample=1")]),
        (&["-1e=a=b"], vec![unknown(0, "-1e=a=b")]),
    ] {
        let actual: Vec<_> = errors(args)?.iter().map(ToString::to_string).collect();
        assert_eq!(actual, expected, "{args:?}");
        assert!(!format!("{:?}", errors(args)?).contains("fixture-value"));
    }
    // Truncation applies to the redacted text, never to the value.
    let long = format!("--env={}=fixture-value", "N".repeat(MAX_ELEMENT_BYTES));
    let error = first_error(&[&long])?;
    assert!(!format!("{error} {error:?}").contains("fixture-value"));
    Ok(())
}

#[test]
fn schema_normalization_stays_separate_from_runtime_policy() -> Result<()> {
    for (fixture, accepted) in [
        (
            include_str!("../../../tests/fixtures/runtime-options/valid.json"),
            true,
        ),
        (
            include_str!("../../../tests/fixtures/runtime-options/unsupported.json"),
            false,
        ),
        (
            include_str!(
                "../../../tests/fixtures/devcontainers/all-properties/.devcontainer/devcontainer.json"
            ),
            false,
        ),
    ] {
        let config = parse_bytes(
            ConfigOrigin::from_path("runtime.json".into(), None),
            fixture.as_bytes(),
        )?
        .validate()?;
        let runtime = normalize_runtime(&config);
        assert_eq!(runtime.is_ok(), accepted);
        if let Ok(template) = runtime {
            assert_eq!(
                literal(&template)?.user_namespace(),
                Some(&UserNamespace::KeepId(Some(IdMapping {
                    uid: DecimalId("0001".into()),
                    gid: DecimalId("02".into()),
                })))
            );
        }
    }
    Ok(())
}
