//! Offline integration coverage using the companion runtime's pinned fixture.

use std::{fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use super::{Fixture, success};
use crate::{
    cli::{
        actions::{Action, json, monitor, status},
        commands,
        dispatch::{self, Invocation},
    },
    provider::probe,
};

const SNAPSHOT: &str = include_str!("../fixtures/companion/health-snapshot.json");
const MONITOR_OPTIONS: &[&str] = &[
    "--interval",
    "7",
    "--memory-threshold",
    "75",
    "--cpu-threshold",
    "80",
    "--disk-threshold",
    "85",
    "--inode-threshold",
    "90",
    "--herdr-machine",
    "Dev machine.1",
    "--herdr-workspace",
    "workspace-1",
];

pub(super) fn run_action(provider: &str, action: &str) -> Result<()> {
    let mut args = vec![
        "sshpod",
        if matches!(action, "monitor" | "monitor-text") {
            "monitor"
        } else {
            "status"
        },
        "demo",
        "--provider",
        provider,
    ];
    match action {
        "health-text" => args.push("--health"),
        "health-json" => args.extend(["--health", "--output", "json", "--secrets"]),
        "plain-json" => args.extend(["--output", "json"]),
        "monitor-text" => args.push("--once"),
        "monitor" => {
            args.extend(["--once", "--output", "json"]);
            args.extend_from_slice(MONITOR_OPTIONS);
        }
        _ => bail!("unexpected telemetry fixture action"),
    }
    let matches = commands::new().try_get_matches_from(args)?;
    match dispatch::invocation(&matches)? {
        Invocation::StatusHealth {
            workspace,
            provider,
            secrets,
            json,
        } => status::execute_with_health(&workspace, provider.as_deref(), secrets, json),
        Invocation::Monitor {
            workspace,
            provider,
            options,
        } => monitor::execute(&workspace, provider.as_deref(), &options),
        Invocation::Action(Action::Json(inspection)) => json::execute(&inspection),
        _ => bail!("unexpected telemetry fixture invocation"),
    }
}

fn prepare(fixture: &Fixture, ephemeral: bool) -> Result<Value> {
    let snapshot: Value = serde_json::from_str(SNAPSHOT)?;
    fs::write(fixture.root.join("snapshot.json"), format!("{snapshot}\n"))?;
    if ephemeral {
        fs::write(fixture.root.join("state"), "")?;
        fs::write(fixture.root.join("runtime"), "")?;
    }
    Ok(snapshot)
}

fn output_json(output: &[u8]) -> Result<Value> {
    // The testing harness prints progress around the action's output.
    let json = output
        .split(|byte| *byte == b'\n')
        .find(|line| line.starts_with(b"{"))
        .context("missing JSON output")?;
    Ok(serde_json::from_slice(json)?)
}

fn assert_runtime(fixture: &Fixture, provider: &str, ephemeral: bool, args: &[&str]) -> Result<()> {
    let environment = fs::read_to_string(fixture.root.join("telemetry-environment"))?;
    let mut lines = environment.lines();
    let staged = Path::new(lines.next().context("missing staged binary path")?);
    assert_eq!(lines.next(), Some("/work tree"));
    if ephemeral {
        assert!(staged.starts_with(fixture.root.join("temp")));
        assert_eq!(fs::read_dir(fixture.root.join("temp"))?.count(), 0);
    } else {
        assert!(staged.starts_with(fixture.root.join("state")));
        assert!(staged.is_file());
    }
    let expected: Vec<u8> = args.iter().flat_map(|arg| arg.bytes().chain([0])).collect();
    assert_eq!(fs::read(fixture.root.join("telemetry-argv"))?, expected);
    assert!(!fixture.root.join("network-download").exists());
    if provider == "remote" {
        assert_eq!(
            fs::read_to_string(fixture.root.join("uploads"))?,
            "upload\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root.join("ssh-container-stdin"))?.trim(),
            "0"
        );
    }
    Ok(())
}

#[test]
fn reports_health_in_text_and_json_on_both_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        for format in ["health-text", "health-json"] {
            let f = Fixture::new()?;
            let ephemeral = provider == "remote";
            let snapshot = prepare(&f, ephemeral)?;
            let output = success(probe::fixture_output(
                f.command(provider, format)?,
                "workspace health fixture",
            )?)?;
            if format == "health-text" {
                let text = String::from_utf8(output)?;
                for label in [
                    "Workspace health: sampled",
                    "Memory: 512.0 MiB / 1.0 GiB",
                    "CPU:",
                    "Disk: 1.0 GiB / 2.0 GiB available",
                    "Inodes: 512 / 1024 available",
                    "Health issue: cgroup (fixture issue)",
                ] {
                    assert!(text.contains(label), "{text}");
                }
            } else {
                let document = output_json(&output)?;
                assert_eq!(document.get("workspace_health"), Some(&snapshot));
                assert!(document.get("secrets").is_some());
            }
            assert_runtime(&f, provider, ephemeral, &["status", "--json"])?;
        }
    }
    Ok(())
}

#[test]
fn absent_health_and_legacy_status_leave_the_companion_untouched() -> Result<()> {
    for (provider, state) in [
        ("local", "exited"),
        ("local", "missing"),
        ("local", "paused"),
        ("remote", "unreachable"),
    ] {
        let f = Fixture::new()?;
        for format in ["health-text", "health-json"] {
            let mut command = f.command(provider, format)?;
            command.env("FIXTURE_CONTAINER_STATE", state);
            let output = success(probe::fixture_output(
                command,
                "unavailable workspace health fixture",
            )?)?;
            if format == "health-text" {
                assert!(String::from_utf8(output)?.contains("Workspace health: unavailable"));
            } else {
                assert_eq!(
                    output_json(&output)?.get("workspace_health"),
                    Some(&Value::Null)
                );
            }
        }
        assert_no_companion(&f)?;
    }
    // Podman inspection failures remain hard errors and still never invoke the companion.
    for format in ["health-text", "health-json"] {
        let f = Fixture::new()?;
        let mut command = f.command("local", format)?;
        command.env("FIXTURE_CONTAINER_STATE", "inspect-error");
        let output = probe::fixture_output(command, "inspect error health fixture")?;
        assert!(!output.status.success());
        assert_no_companion(&f)?;
    }
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let output = success(probe::fixture_output(
            f.command(provider, "plain-json")?,
            "legacy status fixture",
        )?)?;
        let document = output_json(&output)?;
        assert_eq!(
            document.get("state").and_then(Value::as_str),
            Some("running")
        );
        assert!(document.get("workspace_health").is_none());
        assert_no_companion(&f)?;
    }
    Ok(())
}

fn assert_no_companion(fixture: &Fixture) -> Result<()> {
    for path in [
        "arch-probe",
        "client-cache",
        "provider cache",
        "uploads",
        "telemetry-argv",
        "network-download",
    ] {
        ensure!(
            !fixture.root.join(path).exists(),
            "status touched companion state {path}"
        );
    }
    Ok(())
}

#[test]
fn running_workspace_surfaces_invalid_or_oversized_health() -> Result<()> {
    for (snapshot, expected) in [
        ("{broken".to_owned(), "invalid sshpod-agent health JSON"),
        (
            "x".repeat(64 * 1024 + 1),
            "exceeded the 64 KiB health output limit",
        ),
    ] {
        let f = Fixture::new()?;
        prepare(&f, true)?;
        fs::write(f.root.join("snapshot.json"), snapshot)?;
        let output =
            probe::fixture_output(f.command("local", "health-json")?, "invalid health fixture")?;
        assert!(!output.status.success());
        assert!(output_json(&output.stdout).is_err());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("collect health for workspace") && message.contains(expected),
            "{message}"
        );
        assert_eq!(fs::read_dir(f.root.join("temp"))?.count(), 0);
    }
    Ok(())
}

#[test]
fn monitor_streams_json_and_forwards_exact_argv_on_both_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let snapshot = prepare(&f, true)?;
        let output = success(probe::fixture_output(
            f.command(provider, "monitor")?,
            "workspace monitor fixture",
        )?)?;
        let actual = output_json(&output)?;
        for field in [
            "schema_version",
            "captured_at",
            "workspace",
            "memory",
            "cpu",
            "disk",
            "issues",
        ] {
            assert_eq!(actual.get(field), snapshot.get(field), "{field}");
        }
        assert_eq!(
            actual
                .pointer("/pressure_percent/memory")
                .and_then(Value::as_u64),
            Some(50)
        );
        assert_eq!(
            actual.get("cpu_usage_hundredths_of_a_core"),
            Some(&Value::Null)
        );
        let mut args = vec!["monitor", "--once", "--json"];
        args.extend_from_slice(MONITOR_OPTIONS);
        assert_runtime(&f, provider, true, &args)?;
    }
    Ok(())
}

#[test]
fn monitor_prints_capacity_without_quotes_and_escapes_agent_text() -> Result<()> {
    let f = Fixture::new()?;
    let mut snapshot = prepare(&f, true)?;
    *snapshot
        .pointer_mut("/workspace/workspace_folder")
        .context("missing fixture workspace folder")? = Value::from("/work tree/\n\x1b[2J");
    *snapshot
        .pointer_mut("/issues/0/message")
        .context("missing fixture issue")? = Value::from("bad\r\n\u{202e}text");
    fs::write(f.root.join("snapshot.json"), format!("{snapshot}\n"))?;

    let output = success(probe::fixture_output(
        f.command("remote", "monitor-text")?,
        "workspace monitor text fixture",
    )?)?;
    let text = String::from_utf8(output)?;
    for expected in [
        r#"Workspace folder: "/work tree/\n\u{1b}[2J""#,
        "Disk: 1.0 GiB / 2.0 GiB available",
        "Inodes: 512 / 1024 available",
        r#"Health issue: "cgroup (bad\r\n\u{202e}text)""#,
    ] {
        assert!(text.lines().any(|line| line == expected), "{text:?}");
    }
    assert!(!text.contains(['\x1b', '\r', '\u{202e}']), "{text:?}");
    Ok(())
}
