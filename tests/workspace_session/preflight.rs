//! Verify read-only compatibility checks and provider inspection contracts.

use std::fs;

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{Fixture, script};

#[test]
fn check_reports_all_runtime_blockers_without_running_host_hooks() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    let marker = checkout.join("ran-hook");
    let config_path = checkout.join(".devcontainer.json");
    let config = |extra: serde_json::Value| {
        serde_json::json!({
            "image": "alpine",
            "initializeCommand": ["touch", &marker],
            "runArgs": extra,
        })
    };
    let mut unsupported = config(serde_json::json!(["--privileged"]));
    unsupported
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("expected config object"))?
        .extend([
            ("waitFor".into(), serde_json::json!("postCreateCommand")),
            ("workspaceFolder".into(), serde_json::json!("relative-path")),
        ]);
    fs::write(&config_path, serde_json::to_vec(&unsupported)?)?;
    let check = || {
        f.command("local")
            .current_dir(&checkout)
            .env("XDG_CONFIG_HOME", f.0.join("unconfigured"))
            .args(["check", "--config", ".devcontainer.json"])
            .output()
    };
    let blocked = check()?;
    assert!(!blocked.status.success());
    let output = String::from_utf8(blocked.stdout)?;
    assert!(output.contains("Unsupported: runArgs"));
    assert!(output.contains("Unsupported: waitFor"));
    assert!(output.contains("Unsupported: workspaceFolder must resolve to an absolute path"));
    assert!(!marker.exists());

    fs::write(
        config_path,
        serde_json::to_vec(&config(serde_json::json!(["${localEnv:PROVIDER_RUN_ARG}"])))?,
    )?;
    let passed = check()?;
    ensure!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    let output = String::from_utf8(passed.stdout)?;
    assert!(output.contains("Static compatibility checks passed"));
    assert!(output.contains("Needs provider: image availability and metadata"));
    assert!(output.contains("Needs provider: runArgs variable resolution"));
    assert!(!marker.exists());
    assert!(!f.0.join("unconfigured").exists());
    Ok(())
}

#[test]
fn doctor_checks_remaining_dependencies_after_failures() -> Result<()> {
    let f = Fixture::new()?;
    let tools = f.0.join("hostbin");
    fs::create_dir(&tools)?;
    for tool in ["git", "mktemp", "realpath"] {
        script(&tools.join(tool), "#!/bin/sh\nexit 0\n")?;
    }
    script(
        &tools.join("mv"),
        "#!/bin/sh\nprintf '%s\\n' '  -n Do not overwrite' '  -T Treat destination as a file'\n",
    )?;
    script(
        &tools.join("grep"),
        r#"#!/bin/sh
while IFS= read -r line; do
    case "$2:$line" in
        *-n*:"  -n "*) exit 0 ;;
        *-T*:"  -T "*) exit 0 ;;
    esac
done
exit 1
"#,
    )?;
    script(
        &f.0.join("custom podman"),
        "#!/bin/sh\n[ \"$1\" = --version ]\n",
    )?;
    script(
        &f.0.join("ssh"),
        r#"#!/bin/sh
[ "$1" = -o ] && [ "$2" = BatchMode=yes ] || exit 99
while [ "$1" = -o ]; do shift 2; done
[ "$1" = -i ] || exit 99
shift 2
while [ "${1#-o}" != "$1" ]; do shift; done
[ "$1" = -T ] && [ "$2" = -- ] && [ "$3" = my-alias ] || exit 99
PATH="$HOME/hostbin"
export PATH
exec /bin/sh -c "$4"
"#,
    )?;
    let output = f
        .command("remote")
        .args(["doctor", "--provider", "remote", "--output", "json"])
        .output()?;
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout)?;
    let checks = report
        .get("checks")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("missing checks"))?;
    for (check, status) in [
        ("SSH connection", "pass"),
        ("Podman CLI", "pass"),
        ("Podman runtime", "fail"),
        ("Git", "pass"),
        ("flock", "fail"),
        ("mv -nT", "pass"),
        ("Dev Container CLI", "skip"),
    ] {
        assert!(
            checks.iter().any(
                |row| row.get("check").and_then(Value::as_str) == Some(check)
                    && row.get("status").and_then(Value::as_str) == Some(status)
            ),
            "{check} should be {status}: {report}"
        );
    }
    Ok(())
}

#[test]
fn disconnected_status_keeps_the_saved_ref_and_pending_hook() -> Result<()> {
    let f = Fixture::new()?;
    let config_path = f.0.join("sshpod/config.yaml");
    let config = fs::read_to_string(&config_path)?;
    fs::write(
        &config_path,
        format!("{config}        gitRef: topic\n        pendingHook: postCreate\n"),
    )?;
    script(
        &f.0.join("ssh"),
        "#!/bin/sh\nprintf '%s\\n' 'connection reset' >&2\nexit 255\n",
    )?;
    let inspect = |args: &[&str]| f.command("remote").args(args).output();
    let output = inspect(&["status", "demo", "--provider", "remote", "--output", "json"])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    for (key, expected) in [
        ("state", "unreachable"),
        ("git_ref", "topic"),
        ("pending_hook", "postCreateCommand"),
    ] {
        assert_eq!(report.get(key).and_then(Value::as_str), Some(expected));
    }
    let output = inspect(&["status", "demo", "--provider", "remote"])?;
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout)?;
    assert!(output.contains("Git ref: topic"));
    assert!(output.contains("Pending hook: postCreateCommand"));
    assert!(output.contains("State: unreachable"));
    let output = inspect(&["list", "--output", "json"])?;
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        report.pointer("/0/targets/1/state").and_then(Value::as_str),
        Some("unreachable")
    );
    Ok(())
}

#[test]
fn combined_check_shows_compatibility_and_provider_results() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    let config = checkout.join(".devcontainer.json");
    let podman = f.0.join("custom podman");
    script(
        &podman,
        "#!/bin/sh\ncase \"$1\" in --version|info) exit 0 ;; esac\nexit 1\n",
    )?;
    let check = || {
        f.command("local")
            .current_dir(&checkout)
            .args(["check", "--provider", "local"])
            .output()
    };
    for (settings, compatible) in [
        (r#"{"image":"alpine","waitFor":"postStartCommand"}"#, false),
        (r#"{"image":"alpine"}"#, true),
    ] {
        fs::write(&config, settings)?;
        let output = check()?;
        assert_eq!(output.status.success(), compatible);
        let report = String::from_utf8(output.stdout)?;
        let static_result = if compatible {
            "Static compatibility checks passed"
        } else {
            "Unsupported: waitFor"
        };
        assert!(report.contains(static_result));
        assert!(report.contains("Provider: local"));
        assert!(report.contains("pass  Podman runtime"), "{report}");
    }

    script(&podman, "#!/bin/sh\n[ \"$1\" = --version ]\n")?;
    let unavailable = check()?;
    assert!(!unavailable.status.success());
    let report = String::from_utf8(unavailable.stdout)?;
    assert!(report.contains("Static compatibility checks passed"));
    assert!(report.contains("fail  Podman runtime"));
    Ok(())
}

#[test]
fn combined_check_requires_tools_only_when_the_project_needs_them() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    let config = checkout.join(".devcontainer.json");
    let podman = f.0.join("custom podman");
    script(
        &podman,
        "#!/bin/sh\ncase \"$1\" in --version|info) exit 0 ;; esac\nexit 1\n",
    )?;
    let check = || {
        f.command("local")
            .current_dir(&checkout)
            .env("PATH", &f.0)
            .args(["check", "--provider", "local"])
            .output()
    };
    fs::write(
        &config,
        r#"{"image":"alpine","features":{"ghcr.io/devcontainers/features/git:1":{}}}"#,
    )?;
    let output = check()?;
    assert!(!output.status.success());
    let report = String::from_utf8(output.stdout)?;
    assert!(report.contains("fail  Dev Container CLI"), "{report}");
    script(&f.0.join("devcontainer"), "#!/bin/sh\nexit 0\n")?;
    assert!(check()?.status.success());

    fs::write(
        &config,
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/work"}"#,
    )?;
    let output = check()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stdout)?.contains("fail  Podman Compose"));
    script(
        &podman,
        "#!/bin/sh\ncase \"$1\" in --version|info|compose) exit 0 ;; esac\nexit 1\n",
    )?;
    assert!(check()?.status.success());
    Ok(())
}
