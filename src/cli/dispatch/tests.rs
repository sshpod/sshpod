use anyhow::Context;

use super::{Invocation, SessionEntry, handler, invocation};
use crate::cli::{actions::Action, commands};

#[test]
fn health_and_monitor_use_invocation_dispatch() -> anyhow::Result<()> {
    let parse = |command, args: &[&str]| {
        commands::new().try_get_matches_from(
            ["sshpod", command, "demo", "--provider", "vm"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    for (flags, secrets, json) in [
        (&["--health"][..], false, false),
        (&["--health", "--secrets"], true, false),
        (&["--health", "--output", "json"], false, true),
        (&["--health", "--secrets", "--output", "json"], true, true),
    ] {
        let args = parse("status", flags)?;
        assert_eq!(
            invocation(&args)?,
            Invocation::StatusHealth {
                workspace: "demo".into(),
                provider: Some("vm".into()),
                secrets,
                json,
            }
        );
        let error = handler(&args)
            .err()
            .context("legacy dispatch accepted --health")?;
        assert!(
            error
                .to_string()
                .contains("use invocation dispatch for status --health")
        );
    }
    assert!(matches!(
        invocation(&parse("status", &[])?)?,
        Invocation::Action(Action::Status { .. })
    ));
    let flags = [
        "--once",
        "--output",
        "json",
        "--interval",
        "7",
        "--memory-threshold",
        "75",
        "--cpu-threshold",
        "80",
        "--disk-threshold",
        "90",
        "--inode-threshold",
        "95",
        "--herdr-machine",
        "Dev machine.1",
        "--herdr-workspace",
        "wk-1",
    ];
    let args = parse("monitor", &flags)?;
    let Invocation::Monitor {
        workspace,
        provider,
        options,
    } = invocation(&args)?
    else {
        anyhow::bail!("expected monitor invocation")
    };
    assert_eq!(workspace, "demo");
    assert_eq!(provider.as_deref(), Some("vm"));
    assert_eq!(
        options.arguments()?,
        [
            "monitor",
            "--once",
            "--json",
            "--interval",
            "7",
            "--memory-threshold",
            "75",
            "--cpu-threshold",
            "80",
            "--disk-threshold",
            "90",
            "--inode-threshold",
            "95",
            "--herdr-machine",
            "Dev machine.1",
            "--herdr-workspace",
            "wk-1",
        ]
    );
    let error = handler(&args)
        .err()
        .context("legacy dispatch accepted monitor")?;
    assert_eq!(error.to_string(), "use invocation dispatch for monitor");
    Ok(())
}

#[test]
fn companion_transport_requires_invocation_dispatch() -> anyhow::Result<()> {
    let parse = |subcommand, args: &[&str]| {
        commands::new().try_get_matches_from(
            ["sshpod", subcommand, "demo"]
                .into_iter()
                .chain(args.iter().copied()),
        )
    };
    let args = parse(
        "ssh-config",
        &[
            "--sshpod-agent",
            "--stdout",
            "--check",
            "--provider",
            "remote",
            "--authorize-agent",
            "--authorize-key",
            "login.pub",
        ],
    )?;
    assert_eq!(
        invocation(&args)?,
        Invocation::SshConfigAgent {
            workspace: "demo".into(),
            provider: Some("remote".into()),
            stdout: true,
            file: None,
            user: None,
            forward_agent: false,
            check: true,
            authorize_agent: true,
            authorize_keys: vec!["login.pub".into()],
        }
    );
    let args_proxy = parse("ssh-proxy", &["--sshpod-agent", "--check"])?;
    assert_eq!(
        invocation(&args_proxy)?,
        Invocation::SshProxyAgent {
            workspace: "demo".into(),
            provider: None,
            check: true,
        }
    );
    for args in [&args, &args_proxy] {
        let error = handler(args)
            .err()
            .context("legacy dispatch accepted --sshpod-agent")?;
        assert!(error.to_string().contains("use invocation dispatch"));
        assert!(error.to_string().contains("--sshpod-agent"));
    }
    let managed = parse("ssh-config", &["--sshpod-agent", "--file", "hosts"])?;
    assert!(matches!(invocation(&managed)?, Invocation::SshConfigWrite {
        companion: true, file: Some(path), ..
    } if path == std::path::Path::new("hosts")));
    assert!(matches!(
        invocation(&parse("ssh-config", &["--stdout"])?)?,
        Invocation::SshConfigStdio { .. }
    ));
    assert!(matches!(
        invocation(&parse("ssh-proxy", &[])?)?,
        Invocation::SshProxyStdio { .. }
    ));
    Ok(())
}

#[test]
fn dispatches_commands() -> anyhow::Result<()> {
    let matches = commands::new().try_get_matches_from(["sshpod", "doctor"])?;
    assert_eq!(handler(&matches)?, Action::Doctor);
    let matches = commands::new().try_get_matches_from([
        "sshpod",
        "up",
        "demo",
        "--provider",
        "sandbox",
        "--config",
        ".devcontainer/rust/devcontainer.json",
        "--repo",
        "https://example.invalid/project.git",
        "--subdir",
        "services/api",
    ])?;
    assert_eq!(
        handler(&matches)?,
        Action::Up {
            forward_agent: None,
            workspace: "demo".to_owned(),
            provider: Some("sandbox".to_owned()),
            devcontainer: Some(".devcontainer/rust/devcontainer.json".to_owned()),
            repo: Some("https://example.invalid/project.git".to_owned()),
            git_ref: None,
            subdir: Some("services/api".to_owned()),
            allow: Vec::new(),
        }
    );
    Ok(())
}

#[test]
fn dispatches_each_session_entry() -> anyhow::Result<()> {
    for (flag, expected) in [
        (None, SessionEntry::Ordinary),
        (Some("--recover"), SessionEntry::Recover),
        (Some("--start"), SessionEntry::Start),
    ] {
        let action = handler(
            &commands::new()
                .try_get_matches_from(["sshpod", "ssh", "demo"].into_iter().chain(flag))?,
        )?;
        let Action::Shell { entry, .. } = action else {
            anyhow::bail!("expected ssh")
        };
        assert_eq!(entry, expected, "{flag:?}");
        if expected == SessionEntry::Start {
            continue;
        }
        let exec = ["sshpod", "exec", "demo"]
            .into_iter()
            .chain(flag)
            .chain(["--", "true"]);
        let action = handler(&commands::new().try_get_matches_from(exec)?)?;
        let Action::Exec { entry, .. } = action else {
            anyhow::bail!("expected exec")
        };
        assert_eq!(entry, expected, "{flag:?}");
    }
    Ok(())
}

#[test]
fn root_dispatches_list() -> anyhow::Result<()> {
    let matches = commands::new().try_get_matches_from(["sshpod"])?;
    assert_eq!(handler(&matches)?, Action::List);
    Ok(())
}

#[test]
fn validates_grants_and_requires_explicit_provider() -> anyhow::Result<()> {
    for command in ["up", "rebuild"] {
        let missing = commands::new().try_get_matches_from([
            "sshpod",
            command,
            "demo",
            "--allow",
            "host-network",
        ])?;
        assert_eq!(
            handler(&missing)
                .err()
                .context("missing provider error")?
                .to_string(),
            "--allow requires --provider"
        );
        for entry in [
            "unknown",
            "RAW-RUN-ARGS",
            "privileged",
            "cap-add:ALL",
            "cap-add:SYS_ADMIN",
        ] {
            let invalid = commands::new().try_get_matches_from([
                "sshpod",
                command,
                "demo",
                "--provider",
                "local",
                "--allow",
                entry,
            ])?;
            assert!(handler(&invalid).is_err(), "{entry}");
        }
        let matches = commands::new().try_get_matches_from([
            "sshpod",
            command,
            "demo",
            "--provider",
            "local",
            "--allow",
            "cap-add:net_raw",
            "--allow",
            "cap-add:CAP_NET_RAW",
            "--allow",
            "host-network",
            "--allow",
            "raw-run-args",
        ])?;
        let action = handler(&matches)?;
        let (Action::Up { allow, .. } | Action::Rebuild { allow, .. }) = action else {
            anyhow::bail!("expected creation action")
        };
        assert_eq!(allow, ["cap-add:NET_RAW", "host-network", "raw-run-args"]);
    }
    Ok(())
}

#[test]
fn non_creation_commands_reject_allow_with_valid_positionals() -> anyhow::Result<()> {
    for command in ["check", "ssh", "down", "delete", "exec", "status"] {
        let mut arguments = vec!["sshpod", command];
        if command != "check" {
            arguments.push("demo");
        }
        arguments.extend(["--provider", "local"]);
        let mut valid = arguments.clone();
        if command == "exec" {
            valid.extend(["--", "true"]);
        }
        handler(&commands::new().try_get_matches_from(valid)?)?;

        arguments.extend(["--allow", "host-network"]);
        if command == "exec" {
            arguments.extend(["--", "true"]);
        }
        let error = commands::new()
            .try_get_matches_from(arguments)
            .err()
            .context("this command must reject --allow")?;
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        assert!(error.to_string().contains("'--allow'"), "{error}");
    }
    Ok(())
}

#[test]
fn public_adapters_validate_before_loading_or_execution() -> anyhow::Result<()> {
    for (provider, entries, expected) in [
        (
            None,
            vec!["host-network".into()],
            "--allow requires --provider",
        ),
        (
            Some("local"),
            vec!["cap-add:SYS_ADMIN".into()],
            "runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
        ),
        (
            None,
            vec!["raw-run-args".into()],
            "--allow requires --provider",
        ),
    ] {
        assert_eq!(
            crate::cli::actions::up::execute_with_allow(
                "demo", provider, None, None, None, &entries,
            )
            .err()
            .context("up must reject invalid grants")?
            .to_string(),
            expected
        );
        assert_eq!(
            crate::cli::actions::rebuild::execute_with_allow("demo", provider, &entries)
                .err()
                .context("rebuild must reject invalid grants")?
                .to_string(),
            expected
        );
    }
    Ok(())
}

#[test]
fn pull_agent_overrides_require_invocation_dispatch() -> anyhow::Result<()> {
    let plain = commands::new().try_get_matches_from(["sshpod", "pull", "demo"])?;
    assert_eq!(
        handler(&plain)?,
        Action::Pull {
            workspace: "demo".to_owned(),
            provider: None,
        }
    );
    for (flag, expected) in [
        ("--forward-agent", Some(true)),
        ("--no-forward-agent", Some(false)),
    ] {
        let matches = commands::new().try_get_matches_from(["sshpod", "pull", "demo", flag])?;
        assert!(handler(&matches).is_err(), "{flag}");
        assert_eq!(
            super::invocation(&matches)?,
            super::Invocation::PullWithAgent {
                workspace: "demo".to_owned(),
                provider: None,
                forward_agent: expected,
                git_ref: None,
                allow: Vec::new(),
            }
        );
    }
    Ok(())
}
