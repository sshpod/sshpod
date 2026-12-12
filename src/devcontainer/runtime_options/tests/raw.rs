use super::*;

#[test]
fn raw_fixtures_normalize_only_validated_values_in_source_order() -> Result<()> {
    let valid = parse_bytes(
        ConfigOrigin::from_path("raw-valid.json".into(), None),
        include_bytes!("../../../../tests/fixtures/runtime-options/raw-valid.json"),
    )?
    .validate()?;
    let template = normalize_runtime(&valid).map_err(|errors| anyhow!("{errors:?}"))?;
    let runtime = literal(&template)?;
    assert!(runtime.init());
    assert_eq!(
        runtime
            .raw_run_args()
            .iter()
            .map(|arg| (arg.index(), arg.argument()))
            .collect::<Vec<_>>(),
        [
            (1, "--shm-size=1G"),
            (2, "--memory=6m"),
            (3, "--memory-reservation=6291456"),
            (4, "--cpus=0.001"),
            (5, "--pids-limit=4194304"),
            (6, "--ulimit=nofile=1:1048576"),
            (7, "--ulimit=nproc=1:2"),
            (8, "--hostname=Builder.example"),
        ]
    );
    let invalid = parse_bytes(
        ConfigOrigin::from_path("raw-invalid.json".into(), None),
        include_bytes!("../../../../tests/fixtures/runtime-options/raw-invalid.json"),
    )?
    .validate()?;
    let errors = normalize_runtime(&invalid)
        .err()
        .context("invalid raw values")?;
    assert_eq!(
        errors.iter().map(|error| error.index).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6]
    );
    assert!(
        errors
            .iter()
            .all(|error| matches!(error.kind, RuntimeErrorKind::InvalidRawValue { .. }))
    );
    Ok(())
}

#[test]
fn vetted_values_preserve_spelling_order_and_original_indices() -> Result<()> {
    for (name, values) in [
        (
            "--shm-size",
            vec!["1", "1b", "1B", "1K", "1m", "64G", "68719476736"],
        ),
        (
            "--memory",
            vec!["6m", "6144k", "6291456", "1024g", "1099511627776"],
        ),
        ("--memory-reservation", vec!["6M", "1024G"]),
        (
            "--cpus",
            vec!["0.001", "1", "1.234", "1024", "1024.000", "0001.010"],
        ),
        ("--pids-limit", vec!["1", "4194304", "0001"]),
        (
            "--ulimit",
            vec!["nofile=1:1", "nofile=1:1048576", "nproc=1048576:1048576"],
        ),
        ("--hostname", vec!["x", "1", "Builder-1.Example", "a.b"]),
    ] {
        for value in values {
            let argument = format!("{name}={value}");
            let template = parse(&["--init", &argument])?;
            let options = literal(&template)?;
            let [raw] = options.raw_run_args() else {
                anyhow::bail!("expected one raw argument");
            };
            assert_eq!(raw.argument(), argument);
            assert_eq!(raw.index(), 1);
            assert_eq!(raw.name().as_str(), name);
            let [entry] = template.raw_run_args() else {
                anyhow::bail!("expected one template entry");
            };
            assert_eq!(entry.report_entry(), (1, argument));
        }
    }
    let args = [
        "--hostname=Builder",
        "--ulimit=nproc=1:2",
        "--memory=6m",
        "--ulimit=nofile=3:4",
    ];
    let options = literal(&parse(&args)?)?;
    assert_eq!(
        options
            .raw_run_args()
            .iter()
            .map(RawRunArg::argument)
            .collect::<Vec<_>>(),
        args
    );
    let hostname = format!(
        "{}.{}.{}.{}",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61)
    );
    assert!(parse(&[&format!("--hostname={hostname}")]).is_ok());
    assert!(parse(&[&format!("--hostname={hostname}e")]).is_err());
    assert!(parse(&[&format!("--hostname={}", "a".repeat(64))]).is_err());
    Ok(())
}

#[test]
fn raw_values_validate_after_substitution_without_exposing_failed_values() -> Result<()> {
    let vars = Variables {
        source: "/src",
        folder: "/workspace",
        workspace: "demo",
        provider: "local",
    };
    for (element, provided, expected) in [
        ("--memory=${localEnv:MEM:6M}", None, Some("--memory=6M")),
        ("--memory=${localEnv:MEM}", None, None),
        ("--memory=${localEnv:MEM:6M}", Some("invalid-secret"), None),
    ] {
        let template = parse(&[element])?;
        assert!(template.needs_resolution());
        let resolved = template
            .resolve_with(|text| vars.substitute(text, |_| Ok(provided.map(str::to_owned)), None));
        if let Some(expected) = expected {
            let options = resolved.map_err(|errors| anyhow!("{errors:?}"))?;
            let [option] = options.raw_run_args() else {
                anyhow::bail!("expected one resolved argument")
            };
            assert_eq!(option.argument(), expected);
        } else {
            let errors = resolved.err().context("invalid resolved value")?;
            let error = errors.first().context("missing diagnostic")?;
            assert!(matches!(
                error.kind,
                RuntimeErrorKind::InvalidRawValue { .. }
            ));
            assert!(error.to_string().contains("<redacted value>"));
            assert!(!format!("{error} {error:?}").contains("invalid-secret"));
        }
    }
    let template = parse(&["--ulimit=${localEnv:LIMIT}", "--ulimit=nofile=3:4"])?;
    let options = template
        .resolve_with(|_| Ok("nproc=1:2".to_owned()))
        .map_err(|errors| anyhow!("{errors:?}"))?;
    assert_eq!(
        options
            .raw_run_args()
            .iter()
            .map(RawRunArg::argument)
            .collect::<Vec<_>>(),
        ["--ulimit=nproc=1:2", "--ulimit=nofile=3:4"]
    );
    let errors = template
        .resolve_with(|_| Ok("nofile=1:2".to_owned()))
        .err()
        .context("duplicate resolved limit")?;
    assert!(matches!(
        errors.first().context("missing diagnostic")?.kind,
        RuntimeErrorKind::Repeated { first: 0, .. }
    ));
    let errors = template
        .resolve_with(|_| anyhow::bail!("private lookup failure"))
        .err()
        .context("lookup failure")?;
    let error = errors.first().context("missing diagnostic")?;
    assert!(matches!(error.kind, RuntimeErrorKind::ResolutionFailed));
    assert!(!format!("{error} {error:?}").contains("private lookup failure"));
    Ok(())
}

#[test]
fn resolved_raw_element_over_the_byte_bound_reports_its_source_index() -> Result<()> {
    let template = parse(&["--init", "--shm-size=${env:SIZE}"])?;
    // One byte over the bound including the option and '='; otherwise a valid size.
    let size = format!("{}1", "0".repeat(MAX_ELEMENT_BYTES - "--shm-size=".len()));
    let errors = template
        .resolve_with(|_| Ok(size.clone()))
        .err()
        .context("oversized element")?;
    let [error] = errors.as_slice() else {
        anyhow::bail!("expected one oversized element")
    };
    assert_eq!(error.index, 1);
    assert_eq!(error.kind, RuntimeErrorKind::TooLong);
    Ok(())
}

#[test]
fn pending_ulimits_resolving_to_the_same_type_report_both_indices() -> Result<()> {
    let template = parse(&["--init", "--ulimit=${env:FIRST}", "--ulimit=${env:SECOND}"])?;
    let errors = template
        .resolve_with(|value| match value {
            "${env:FIRST}" => Ok("nofile=1:2".into()),
            "${env:SECOND}" => Ok("nofile=3:4".into()),
            _ => anyhow::bail!("unexpected expression: {value}"),
        })
        .err()
        .context("duplicate resolved limit")?;
    let [error] = errors.as_slice() else {
        anyhow::bail!("expected one duplicate")
    };
    assert_eq!(error.index, 2);
    assert_eq!(
        error.kind,
        RuntimeErrorKind::Repeated {
            option: "--ulimit",
            first: 1
        }
    );
    Ok(())
}

#[test]
fn invalid_raw_values_fail_with_indexed_shared_diagnostics() -> Result<()> {
    for (name, values) in [
        (
            "--shm-size",
            vec![
                "0",
                "-1",
                "+1",
                "1.5g",
                "65g",
                "68719476737",
                "1gb",
                "1t",
                "18446744073709551615g",
            ],
        ),
        (
            "--memory",
            vec!["0", "5m", "6291455", "1025g", "1099511627777", "-1", "6.0m"],
        ),
        (
            "--memory-reservation",
            vec!["0", "6291455", "1099511627777", "2t"],
        ),
        (
            "--cpus",
            vec![
                "0",
                "0.000",
                "1024.001",
                "1025",
                "-1",
                "+1",
                "1e2",
                ".1",
                "1.",
                "1.0000",
                "NaN",
                "inf",
                "18446744073709551616",
            ],
        ),
        (
            "--pids-limit",
            vec!["-1", "0", "4194305", "1.0", "+1", "1k"],
        ),
        (
            "--ulimit",
            vec![
                "host",
                "-1",
                "nofile=0:1",
                "nofile=2:1",
                "nofile=1:1048577",
                "nproc=0:1",
                "nproc=2:1",
                "nproc=1:1048577",
                "nproc=-1:-1",
                "nofile=1",
                "core=1:2",
                "NOFILE=1:2",
                "nofile=1:2:3",
            ],
        ),
        (
            "--hostname",
            vec![".a", "a.", "a..b", "-a", "a-", "a_b", "a/b", "a:b"],
        ),
    ] {
        for value in values {
            let arg = format!("{name}={value}");
            let error = first_error(&["--init", &arg])?;
            assert_eq!(error.index, 1);
            assert!(
                matches!(error.kind, RuntimeErrorKind::InvalidRawValue { .. }),
                "{arg}: {error}"
            );
            let text = error.to_string();
            assert!(text.contains("runArgs[1]"), "{text}");
            assert!(!text.chars().any(char::is_control), "{text:?}");
        }
        let error = first_error(&[name, "1"])?;
        assert!(matches!(
            error.kind,
            RuntimeErrorKind::InvalidRawValue { .. }
        ));
        assert_eq!(error.index, 0);
    }
    Ok(())
}

#[test]
fn raw_values_cannot_cross_argument_boundaries_or_use_unsupported_expressions() -> Result<()> {
    for name in [
        "--shm-size",
        "--memory",
        "--memory-reservation",
        "--cpus",
        "--pids-limit",
        "--ulimit",
        "--hostname",
    ] {
        for value in [
            "",
            " ",
            "a b",
            "a'b",
            "a\"b",
            "a\nb",
            "$(id)",
            ";id",
            "a\0b",
            "\u{65e5}\u{672c}",
            "${containerEnv:X}",
            "${",
        ] {
            let arg = format!("{name}={value}");
            let error = first_error(&["--init", &arg])?;
            assert_eq!(error.index, 1);
            assert!(
                matches!(error.kind, RuntimeErrorKind::InvalidRawValue { .. }),
                "{arg}: {error}"
            );
            assert!(!error.to_string().chars().any(char::is_control));
        }
    }
    Ok(())
}

#[test]
fn duplicate_raw_names_and_ulimit_types_are_rejected() -> Result<()> {
    for second in ["--shm-size=1g", "--shm-size=${localEnv:Y}"] {
        let error = first_error(&["--shm-size=${localEnv:X}", second])?;
        assert_eq!(error.index, 1);
        assert_eq!(
            error.kind,
            RuntimeErrorKind::Repeated {
                option: "--shm-size",
                first: 0
            }
        );
    }
    for argument in [
        "--shm-size=1g",
        "--memory=6m",
        "--memory-reservation=6m",
        "--cpus=1",
        "--pids-limit=1",
        "--hostname=builder",
        "--ulimit=nofile=1:2",
        "--ulimit=nproc=1:2",
    ] {
        let error = first_error(&["--init", argument, argument])?;
        assert_eq!(error.index, 2);
        assert!(matches!(
            error.kind,
            RuntimeErrorKind::Repeated { first: 1, .. }
        ));
    }
    let error = first_error(&[
        "--ulimit=nofile=1:2",
        "--ulimit=nproc=1:2",
        "--ulimit=nofile=3:4",
    ])?;
    assert!(matches!(
        error.kind,
        RuntimeErrorKind::Repeated { first: 0, .. }
    ));
    Ok(())
}

#[test]
fn run_args_cannot_mount_over_the_reserved_agent_directory() {
    for (name, spec) in [
        ("--mount", "type=tmpfs,target=/var/run/./sshpod-agent"),
        ("--volume", "data:/run//sshpod-agent/sub:ro"),
        ("--tmpfs", "/var/run:rw"),
        ("-v", "data:/run:ro"),
    ] {
        assert!(parse(&[name, spec]).is_err(), "{name} {spec}");
        assert!(
            parse(&[&format!("{name}={spec}")]).is_err(),
            "{name}={spec}"
        );
    }
    assert!(parse(&["-vdata:/run/sshpod-agent"]).is_err());
}

#[test]
fn unlisted_names_and_management_forms_remain_unknown() -> Result<()> {
    for name in [
        "--name",
        "--rm",
        "--detach",
        "--entrypoint",
        "--label",
        "--label-file",
        "--user",
        "--volume",
        "--mount",
        "--env-file",
        "--add-host",
        "--sysctl",
        "--dns",
        "--dns-option",
        "--device",
        "--device-cgroup-rule",
        "--gpus",
        "--log-opt",
        "--oom-kill-disable",
        "--cgroups",
        "--memory-swap",
        "--cpu-shares",
        "--hosts-file",
        "--authfile",
        "--pid",
        "--userns-extra",
    ] {
        for args in [vec![format!("{name}=x")], vec![name.into(), "x".into()]] {
            let error = first_error(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
            assert_eq!(error.kind, RuntimeErrorKind::UnknownOption, "{name}");
        }
    }
    for name in [
        "-d",
        "-itd",
        "-u0",
        "-lsshpod.x=x",
        "-v/:/workspace",
        "-m6m",
        "-dhbuilder",
        "--",
        "image",
    ] {
        assert!(parse(&[name]).is_err(), "{name}");
    }
    Ok(())
}
