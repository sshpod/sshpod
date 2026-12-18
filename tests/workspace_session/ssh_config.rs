//! Verify SSH host entries and the stdio transport through the CLI.

use crate::Patch as _;
use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, script};

#[path = "ssh_config/authorize.rs"]
mod authorize;

#[path = "ssh_config/companion.rs"]
mod companion;

#[path = "ssh_config/managed.rs"]
mod managed;

#[path = "ssh_config/stdio.rs"]
mod stdio;

#[test]
fn local_stalling_inspection_is_bounded_and_cleaned_up() -> Result<()> {
    stalling_inspection("local")
}

#[test]
fn ssh_stalling_inspection_is_bounded_and_cleaned_up() -> Result<()> {
    stalling_inspection("remote")
}

fn stalling_inspection(provider: &str) -> Result<()> {
    let f = Fixture::new()?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            " echo observed",
            " printf '%s\\n' \"$$\" > \"$HOME/inspection-pid\"\n exec sleep 35\n echo observed",
        ),
    )?;
    let started = std::time::Instant::now();
    let output = f
        .command(provider)
        .args([
            "ssh-config",
            "--stdout",
            "demo",
            "--provider",
            provider,
            "--port",
            "22",
            "--check",
        ])
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("workspace SSH relay check timed out"),
        "{error}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(34));
    assert!(!f.0.join("relay-executions").exists());
    let pid = fs::read_to_string(f.0.join("inspection-pid"))?;
    let process = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid.trim()])
        .output()?;
    assert!(
        process.stdout.is_empty(),
        "inspection remains: {:?}",
        process.stdout
    );
    Ok(())
}

#[test]
fn prints_a_host_entry_and_relays_only_to_container_loopback() -> Result<()> {
    let f = Fixture::new()?;
    let snippet = f
        .command("remote")
        .args([
            "ssh-config",
            "--stdout",
            "demo",
            "--provider",
            "remote",
            "--port",
            "2222",
            "--user",
            "developer",
        ])
        .output()?;
    ensure!(
        snippet.status.success(),
        "{}",
        String::from_utf8_lossy(&snippet.stderr)
    );
    let supplied = std::path::PathBuf::from(env!("CARGO_BIN_EXE_sshpod"));
    let canonical = fs::canonicalize(&supplied)?;
    let snippet = String::from_utf8(snippet.stdout)?;
    assert!(snippet.contains("  ServerAliveInterval 15\n  ServerAliveCountMax 3\n"));
    assert!(snippet.starts_with("Host demo.remote.sshpod\n  ForwardAgent no\n  User developer\n"));
    assert!(
        [supplied, canonical].iter().any(|executable| {
            let path = executable
                .display()
                .to_string()
                .replace('%', "%%")
                .replace('\'', "'\\''");
            snippet.contains(&format!(
                "  ProxyCommand '{path}' ssh-proxy demo --provider remote --port 2222\n"
            ))
        }),
        "{snippet}"
    );
    let enabled = f
        .command("remote")
        .args([
            "ssh-config",
            "--stdout",
            "demo",
            "--provider",
            "remote",
            "--forward-agent",
        ])
        .output()?;
    assert!(enabled.status.success());
    assert!(String::from_utf8(enabled.stdout)?.contains("  ForwardAgent yes\n"));
    script(&f.0.join("socat"), "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
    let relay = f
        .command("remote")
        .args([
            "ssh-proxy",
            "demo",
            "--provider",
            "remote",
            "--port",
            "2222",
        ])
        .output()?;
    ensure!(
        relay.status.success(),
        "{}",
        String::from_utf8_lossy(&relay.stderr)
    );
    assert_eq!(
        String::from_utf8(relay.stdout)?,
        "STDIO\nTCP:127.0.0.1:2222,connect-timeout=5\n"
    );
    assert!(
        !f.command("remote")
            .args([
                "ssh-config",
                "--stdout",
                "demo",
                "--provider",
                "remote",
                "--port",
                "0"
            ])
            .output()?
            .status
            .success()
    );
    Ok(())
}

#[test]
fn dotted_target_names_get_distinct_ssh_aliases() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("sshpod/config.yaml"),
        r"
providers:
  c: {type: ssh, host: first}
  b.c: {type: ssh, host: second}
workspaces:
  a.b:
    targets:
      c: {source: /first}
  a:
    targets:
      b.c: {source: /second}
",
    )?;
    let alias = |workspace, provider| -> Result<String> {
        let result = f
            .command("remote")
            .args(["ssh-config", "--stdout", workspace, "--provider", provider])
            .output()?;
        assert!(result.status.success());
        let text = String::from_utf8(result.stdout)?;
        Ok(text.lines().next().unwrap_or_default().to_owned())
    };
    assert_ne!(alias("a.b", "c")?, alias("a", "b.c")?);
    Ok(())
}

#[test]
fn checks_the_relay_for_an_ssh_banner_before_printing_the_entry() -> Result<()> {
    let f = Fixture::new()?;
    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?.patch(
        "#!/bin/sh\n",
        "#!/bin/sh\n[ \"$1\" = -o ] && [ \"$2\" = BatchMode=yes ] || exit 98\nwhile [ \"$1\" = -o ]; do shift 2; done\n",
    );
    script(&ssh, &fixture)?;
    let probe = || {
        f.command("remote")
            .args([
                "ssh-config",
                "--stdout",
                "demo",
                "--provider",
                "remote",
                "--port",
                "2222",
                "--check",
            ])
            .output()
    };
    script(&f.0.join("socat"), "#!/bin/sh\nprintf 'not-ssh\\n'\n")?;
    let failed = probe()?;
    assert!(!failed.status.success());
    assert_eq!(failed.stdout, [] as [u8; 0]);
    assert!(String::from_utf8(failed.stderr)?.contains("SSH identification line"));
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    let verified = probe()?;
    ensure!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert!(String::from_utf8(verified.stdout)?.contains("Host demo.remote.sshpod"));
    Ok(())
}

#[test]
fn check_reports_missing_containers_and_unreachable_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let missing = f
            .command(provider)
            .env("STATE", "missing")
            .args([
                "ssh-config",
                "--stdout",
                "demo",
                "--provider",
                provider,
                "--check",
            ])
            .output()?;
        assert!(!missing.status.success());
        assert_eq!(missing.stdout, [] as [u8; 0]);
        let error = String::from_utf8(missing.stderr)?;
        assert!(error.contains("run sshpod up"), "{error}");
        assert!(!error.contains("SSH identification line"), "{error}");
        assert!(!f.0.join("relay-executions").exists());
    }
    let f = Fixture::new()?;
    script(&f.0.join("ssh"), "#!/bin/sh\nexit 255\n")?;
    let unreachable = f
        .command("remote")
        .args([
            "ssh-config",
            "--stdout",
            "demo",
            "--provider",
            "remote",
            "--check",
        ])
        .output()?;
    assert!(!unreachable.status.success());
    assert_eq!(unreachable.stdout, [] as [u8; 0]);
    let error = String::from_utf8(unreachable.stderr)?;
    assert!(error.contains("unreachable"), "{error}");
    assert!(!error.contains("SSH identification line"), "{error}");
    assert!(!f.0.join("relay-executions").exists());
    Ok(())
}

#[test]
fn check_bounds_and_escapes_only_the_first_child_error_line() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf '%s\\n' \"$CHECK_DIAGNOSTICS\" >&2\nexit 1\n",
    )?;
    for (detail, expected) in [
        (
            "first\tfailure\u{1b}[31m\u{7}\rstill first".to_owned(),
            "first\\tfailure\\u{1b}[31m\\u{7}\\rstill first".to_owned(),
        ),
        (
            format!("first{}END", "界".repeat(400)),
            format!("first{}", "界".repeat(169)),
        ),
    ] {
        let output = f
            .command("local")
            .env(
                "CHECK_DIAGNOSTICS",
                format!(
                    "ignored\nError: {detail}\nError: SECOND_ERROR\n{}",
                    "diagnostic output\n".repeat(4096)
                ),
            )
            .args([
                "ssh-config",
                "--stdout",
                "demo",
                "--provider",
                "local",
                "--port",
                "22",
                "--check",
            ])
            .output()?;
        assert!(!output.status.success());
        assert_eq!(output.stdout, [] as [u8; 0]);
        let stderr = String::from_utf8(output.stderr)?;
        let error = stderr
            .lines()
            .find(|line| line.starts_with("Error: "))
            .ok_or_else(|| anyhow::anyhow!("missing error: {stderr}"))?;
        assert_eq!(error.strip_prefix("Error: "), Some(expected.as_str()));
        assert!(!error.chars().any(char::is_control), "{error}");
        assert!(!stderr.contains("SECOND_ERROR"), "{stderr}");
        assert!(!stderr.contains("SSH identification line"), "{stderr}");
    }
    Ok(())
}

#[test]
fn observed_shared_network_blocks_every_ssh_relay_port_before_probe_or_exec() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        for mode in [
            "host",
            "HoSt",
            "ns:/proc/1/ns/net",
            "container:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "pod",
            "pod:NETWORK_SECRET",
        ] {
            for (action, check, port) in [
                ("ssh-proxy", false, "22"),
                ("ssh-proxy", false, "2222"),
                ("ssh-proxy", true, "22"),
                ("ssh-proxy", true, "2222"),
                ("ssh-config", true, "22"),
                ("ssh-config", true, "2222"),
            ] {
                let mut command = f.command(provider);
                command
                    .env(
                        "RUNTIME_RESULT",
                        serde_json::json!({"NetworkMode":mode}).to_string(),
                    )
                    .args([action, "demo", "--provider", provider, "--port", port]);
                if check {
                    command.arg("--check");
                }
                let output = command.output()?;
                assert!(!output.status.success());
                assert_eq!(output.stdout, [] as [u8; 0]);
                let error = String::from_utf8(output.stderr)?;
                assert!(error.contains("cannot relay ports"), "{error}");
                if mode.eq_ignore_ascii_case("host") {
                    assert!(error.contains("Podman host directly"), "{error}");
                    if provider == "remote" {
                        assert!(error.contains("remote host's own loopback"), "{error}");
                        assert!(error.contains("SSH daemon"), "{error}");
                    } else {
                        assert!(error.contains("this host's own loopback"), "{error}");
                        assert!(!error.contains("remote host"), "{error}");
                    }
                } else {
                    assert!(
                        error.contains("shares another network namespace"),
                        "{error}"
                    );
                    assert!(!error.contains("loopback"), "{error}");
                    assert!(!error.contains("Podman host directly"), "{error}");
                }
                assert!(!error.contains("SSH identification line"), "{error}");
                assert!(!error.contains("/proc/1/ns/net"), "{error}");
                assert!(!error.contains(&"a".repeat(64)), "{error}");
                assert!(!error.contains("NETWORK_SECRET"), "{error}");
                assert!(!f.0.join("relay-executions").exists());
            }
        }
        let configured = f
            .command(provider)
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"host"}"#)
            .args(["ssh-config", "--stdout", "demo", "--provider", provider])
            .output()?;
        assert!(configured.status.success());
        // Exec sessions remain usable without opening any TCP relay.
        for action in ["exec", "ssh"] {
            let mut command = f.command(provider);
            command
                .env("RUNTIME_RESULT", r#"{"NetworkMode":"host"}"#)
                .args([action, "demo", "--provider", provider]);
            if action == "exec" {
                command.args(["--", "printf", "ordinary-access"]);
            }
            let output = command.output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            if action == "exec" {
                assert_eq!(output.stdout, b"ordinary-access");
            }
        }
    }
    Ok(())
}
