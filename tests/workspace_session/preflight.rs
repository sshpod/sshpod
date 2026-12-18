//! Verify read-only compatibility checks and provider inspection contracts.

use crate::Patch as _;
use std::fs;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{
    Fixture, ROOTLESS_INFO, RUNTIME_FORMAT, projecting_podman, provider_fixture, script,
    successful_stdout,
};

#[path = "preflight/interrupt.rs"]
mod interrupt;

#[path = "preflight/restart.rs"]
mod restart;

#[test]
fn up_rejects_readonly_environment_values_before_emitting_mount_arguments() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{
            "image":"alpine","workspaceMount":"type=bind,source=/src,target=/workspace",
            "mounts":[{
                "type":"bind","source":"${localEnv:SSHPOD_READONLY_SOURCE}",
                "target":"/data","readonly":true
            }]
        }"#,
    )?;
    let podman = f.0.join("custom podman");
    let fixture = fs::read_to_string(&podman)?;
    script(
        &podman,
        &fixture.patch(
            "#!/bin/sh\n",
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = --mount ]; then touch \"$HOME/mount-argument\"; fi\ndone\n",
        ),
    )?;
    for value in ["/path,readonly=false", "/quote\"", "/line\nnext"] {
        let output = f
            .command("local")
            .env("STATE", "missing")
            .env("SSHPOD_READONLY_SOURCE", value)
            .args(["up", "demo", "--provider", "local"])
            .output()?;
        assert!(!output.status.success(), "{value:?}");
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("invalid object mount field: empty value or unsupported CSV character"),
            "{value:?}: {stderr}"
        );
        assert!(!f.0.join("mount-argument").exists(), "{value:?}");
    }
    Ok(())
}

#[test]
fn check_accepts_readonly_bind_without_unsupported_diagnostics() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    fs::write(
        checkout.join(".devcontainer.json"),
        r#"{"image":"alpine","mounts":[
            {"type":"bind","source":"/host/data","target":"/data","readonly":true}
        ]}"#,
    )?;

    let output = f
        .command("local")
        .current_dir(&checkout)
        .env("PATH", "")
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stdout.contains("Static compatibility checks passed"),
        "{stdout}"
    );
    assert!(!stdout.contains("Unsupported"), "{stdout}");
    assert!(!stderr.contains("Unsupported"), "{stderr}");
    Ok(())
}

#[test]
fn check_reports_readonly_pointer_and_suggested_alternative() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    fs::write(
        checkout.join(".devcontainer.json"),
        r#"{"image":"alpine","mounts":[
            "type=volume,source=cache,target=/cache",
            {"type":"bind","source":"/s","target":"/t","readonly":true},
            {"type":"bind","source":"/s","target":"/other","readonly":"true"}
        ]}"#,
    )?;
    let output = f
        .command("local")
        .current_dir(&checkout)
        .env("PATH", "")
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains(
            r#"/mounts/2/readonly: `readonly` must be a boolean; use true or false, or a string mount such as "type=bind,source=/host/path,target=/data,readonly""#
        ),
        "{stderr}"
    );
    assert_eq!(stderr.matches("/mounts/2/readonly").count(), 1);
    Ok(())
}

#[test]
fn check_reports_compose_volumes_advice_for_readonly_object_mounts() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    fs::write(
        checkout.join(".devcontainer.json"),
        r#"{
            "dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/work",
            "mounts":[{"type":"bind","source":"/s","target":"/t","readonly":true}]
        }"#,
    )?;
    let output = f
        .command("local")
        .current_dir(&checkout)
        .env("PATH", "")
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(
        stdout.contains("Unsupported: mounts (use Compose volumes)"),
        "{stdout}"
    );
    Ok(())
}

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
            ("userEnvProbe".into(), serde_json::json!("loginShell")),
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
    assert!(output.contains(
        r#"Unsupported: runArgs[0] "--privileged": runtime setting "privileged" is always rejected; approval cannot enable it."#
    ));
    assert!(!output.contains("Unsupported: userEnvProbe"));
    assert!(output.contains("userEnvProbe: loginShell (explicit)\n"));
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
fn check_accepts_every_wait_for_value_without_running_host_hooks() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    let marker = checkout.join("ran-hook");
    for value in [
        "initializeCommand",
        "onCreateCommand",
        "updateContentCommand",
        "postCreateCommand",
        "postStartCommand",
    ] {
        fs::write(
            checkout.join(".devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image": "alpine",
                "initializeCommand": ["touch", &marker],
                "waitFor": value,
            }))?,
        )?;
        let output = f
            .command("local")
            .current_dir(&checkout)
            .args(["check", "--config", ".devcontainer.json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report = String::from_utf8(output.stdout)?;
        assert!(
            report.lines().any(|line| line
                == format!("Accepted: waitFor={value}; sshpod waits through postStartCommand")),
            "{report}"
        );
        assert!(!report.contains("Unsupported"), "{report}");
        assert!(report.contains("Static compatibility checks passed"));
    }
    for value in [
        serde_json::json!("postAttachCommand"),
        serde_json::Value::Null,
    ] {
        fs::write(
            checkout.join(".devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image": "alpine",
                "initializeCommand": ["touch", &marker],
                "waitFor": value,
            }))?,
        )?;
        let invalid = f
            .command("local")
            .current_dir(&checkout)
            .args(["check", "--config", ".devcontainer.json"])
            .output()?;
        assert!(!invalid.status.success(), "{value}");
        let report = String::from_utf8(invalid.stdout)?;
        assert!(!report.contains("Accepted: waitFor"), "{report}");
        assert!(
            !report.contains("Static compatibility checks passed"),
            "{report}"
        );
        if value.is_null() {
            let stderr = String::from_utf8(invalid.stderr)?;
            assert!(stderr.contains("waitFor"), "{stderr}");
        }
    }
    assert!(!marker.exists());
    Ok(())
}

#[test]
fn doctor_checks_remaining_dependencies_after_failures_with_verbose_ssh() -> Result<()> {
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
printf '%65536s' '' >&2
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
        ("Python 3", "skip"),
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
fn readiness_reports_python3_as_an_optional_provider_tool() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    let path = provider_fixture::path_without(&f, "python3")?;
    let ssh = f.0.join("ssh");
    let calls = f.0.join("ssh-calls");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\necho call >> \"$HOME/ssh-calls\"\n",
            1,
        ),
    )?;
    let python = "#!/bin/sh\necho unexpectedly executed > \"$HOME/python-executed\"\n";
    script(&f.0.join("python"), python)?;
    for (status, detail) in [
        ("skip", "optional dependency for delete --purge"),
        ("pass", "available"),
    ] {
        if status == "pass" {
            script(&f.0.join("python3"), python)?;
        }
        for provider in ["local", "remote"] {
            let run = |args: &[&str]| {
                successful_stdout(f.command(provider).env("PATH", &path).args(args).output()?)
            };
            fs::write(&calls, "")?;
            let text = run(&["doctor", "--provider", provider])?;
            let line = format!("{status}  {:<22} {detail}", "Python 3");
            assert!(text.lines().any(|row| row == line), "{text}");
            let report = run(&["doctor", "--provider", provider, "--output", "json"])?;
            let report: Value = serde_json::from_str(&report)?;
            let checks = report
                .get("checks")
                .and_then(Value::as_array)
                .context("missing checks")?;
            let expected = serde_json::json!({
                "check": "Python 3", "status": status, "detail": detail,
            });
            assert!(checks.contains(&expected), "{report}");
            if provider == "remote" {
                assert_eq!(fs::read_to_string(&calls)?, "call\ncall\n");
                let checked = run(&["provider", "show", provider, "--check", "--output", "json"])?;
                let checked: Value = serde_json::from_str(&checked)?;
                let checks = checked
                    .pointer("/doctor/checks")
                    .and_then(Value::as_array)
                    .context("missing provider show checks")?;
                assert!(checks.contains(&expected), "{checked}");
            }
        }
    }
    assert!(!f.0.join("python-executed").exists());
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
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    let check = || {
        f.command("local")
            .current_dir(&checkout)
            .args(["check", "--provider", "local"])
            .output()
    };
    for (settings, compatible) in [
        (
            r#"{"image":"alpine","shutdownAction":"stopContainer"}"#,
            false,
        ),
        (r#"{"image":"alpine"}"#, true),
    ] {
        fs::write(&config, settings)?;
        let output = check()?;
        assert_eq!(output.status.success(), compatible);
        let report = String::from_utf8(output.stdout)?;
        let static_result = if compatible {
            "Static compatibility checks passed"
        } else {
            "Unsupported: shutdownAction"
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
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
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
    projecting_podman(&f, ROOTLESS_INFO, "--version|compose")?;
    assert!(check()?.status.success());
    Ok(())
}

const SINGLETON: &str = r#"[{"container_id":0,"host_id":1000,"size":1}]"#;

fn row<'a>(checks: &'a [Value], check: &str) -> Option<&'a str> {
    checks
        .iter()
        .find(|row| row.get("check").and_then(Value::as_str) == Some(check))
        .and_then(|row| row.get("status").and_then(Value::as_str))
}

#[test]
fn doctor_grades_rootless_rootful_and_missing_subordinate_ranges() -> Result<()> {
    let f = Fixture::new()?;
    let rootful = "[false,false,false,null,null]".to_owned();
    let missing = format!("[true,false,false,{SINGLETON},[]]");
    for (info, success, rows) in [
        (
            ROOTLESS_INFO,
            true,
            [
                "pass  Rootless",
                "pass  Subordinate UIDs       65536 subordinate UIDs mapped",
                "pass  Subordinate GIDs",
                "pass  SELinux                disabled",
            ],
        ),
        (
            rootful.as_str(),
            true,
            [
                "warn  Rootless               rootful Podman",
                "skip  Subordinate UIDs       not applicable",
                "skip  Subordinate GIDs",
                "pass  SELinux",
            ],
        ),
        (
            missing.as_str(),
            false,
            [
                "pass  Rootless",
                "fail  Subordinate UIDs       no effective subordinate UID range",
                "fail  Subordinate GIDs       no effective subordinate GID range",
                "pass  SELinux",
            ],
        ),
    ] {
        projecting_podman(&f, info, "--version")?;
        let output = f
            .command("local")
            .args(["doctor", "--provider", "local"])
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        assert_eq!(output.status.success(), success, "{stdout}");
        for expected in rows {
            assert!(
                stdout.lines().any(|line| line.starts_with(expected)),
                "{expected}\n{stdout}"
            );
        }
        if !success {
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains("provider readiness checks failed"),
                "{stderr}"
            );
        }
    }

    projecting_podman(&f, &missing, "--version")?;
    let output = f
        .command("local")
        .args(["doctor", "--provider", "local", "--output", "json"])
        .output()?;
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        report.get("runtime"),
        Some(&serde_json::json!({
            "rootless": true,
            "uid_mappings": [{"container_id": 0, "host_id": 1000, "size": 1}],
            "gid_mappings": [],
            "selinux_enabled": false,
            "selinux_mode": "disabled",
        })),
        "{report}"
    );
    let checks = report
        .get("checks")
        .and_then(Value::as_array)
        .context("missing checks")?;
    assert_eq!(row(checks, "Subordinate GIDs"), Some("fail"));
    Ok(())
}

#[test]
fn check_fails_on_missing_subordinate_ids_for_local_and_ssh_providers() -> Result<()> {
    let f = Fixture::new()?;
    // A healthy SSH report needs the provider tools on every client platform.
    f.configure_linux_ssh()?;
    let checkout = f.0.join("project");
    fs::write(checkout.join(".devcontainer.json"), r#"{"image":"alpine"}"#)?;
    let missing = format!("[true,false,false,{SINGLETON},{SINGLETON}]");
    for provider in ["local", "remote"] {
        for (info, success) in [(ROOTLESS_INFO, true), (missing.as_str(), false)] {
            projecting_podman(&f, info, "--version")?;
            let output = f
                .command(provider)
                .current_dir(&checkout)
                .args(["check", "--provider", provider])
                .output()?;
            let stdout = String::from_utf8(output.stdout)?;
            assert_eq!(output.status.success(), success, "{provider}: {stdout}");
            for ids in ["UIDs", "GIDs"] {
                let expected = if success { "pass" } else { "fail" };
                assert!(
                    stdout.contains(&format!("{expected}  Subordinate {ids}")),
                    "{provider}: {stdout}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn doctor_json_reports_a_disabled_remote_engine_and_an_unknown_enabled_one() -> Result<()> {
    let f = Fixture::new()?;
    for (selinux, status, mode) in [
        ("false", "pass", Value::from("disabled")),
        ("true", "warn", Value::Null),
    ] {
        let _ = fs::remove_file(f.0.join("podman-calls"));
        projecting_podman(
            &f,
            &format!("[true,{selinux},true,{SINGLETON},{SINGLETON}]"),
            "--version",
        )?;
        let output = f
            .command("remote")
            .args(["doctor", "--provider", "remote", "--output", "json"])
            .output()?;
        let report: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            report.pointer("/runtime/selinux_enabled"),
            Some(&Value::from(selinux == "true")),
            "{report}"
        );
        assert_eq!(
            report.pointer("/runtime/selinux_mode"),
            Some(&mode),
            "{report}"
        );
        let checks = report
            .get("checks")
            .and_then(Value::as_array)
            .context("missing checks")?;
        assert_eq!(row(checks, "SELinux"), Some(status), "{report}");
        // The production template reaches the engine unchanged through SSH.
        let calls = fs::read_to_string(f.0.join("podman-calls"))?;
        assert!(
            calls
                .lines()
                .any(|call| call == format!("info --format {RUNTIME_FORMAT}")),
            "{calls}"
        );
    }
    Ok(())
}

#[test]
fn an_unknown_projection_warns_without_failing_readiness() -> Result<()> {
    let f = Fixture::new()?;
    for (projection, info_calls) in [
        // An older engine rejects the projection template; a bare info still works.
        ("exit 125".to_owned(), 2),
        // Shells drop NUL bytes from a substitution; this one must not vanish.
        (format!("printf '%s\\000\\n' '{ROOTLESS_INFO}'"), 1),
        // NUL padding past the 2 KiB cut must not shrink the capture below it.
        (
            format!("printf '%s' '{ROOTLESS_INFO}'; head -c 3000 /dev/zero"),
            2,
        ),
    ] {
        let _ = fs::remove_file(f.0.join("podman-calls"));
        script(
            &f.0.join("custom podman"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOME/podman-calls\"\ncase \"$1 $#\" in '--version 1' | 'info 1') exit 0 ;; 'info 3') {projection}; exit 0 ;; esac\nexit 125\n"
            ),
        )?;
        let output = f
            .command("local")
            .args(["doctor", "--provider", "local", "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{projection}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        let checks = report
            .get("checks")
            .and_then(Value::as_array)
            .context("missing checks")?;
        assert_eq!(row(checks, "Podman runtime"), Some("pass"), "{projection}");
        for check in [
            "Rootless",
            "Subordinate UIDs",
            "Subordinate GIDs",
            "SELinux",
        ] {
            assert_eq!(
                row(checks, check),
                Some("warn"),
                "{projection}: {check}: {report}"
            );
        }
        let runtime = report
            .get("runtime")
            .and_then(Value::as_object)
            .context("missing runtime")?;
        assert!(
            runtime.values().all(Value::is_null),
            "{projection}: {report}"
        );
        let calls = fs::read_to_string(f.0.join("podman-calls"))?;
        assert_eq!(
            calls
                .lines()
                .filter(|call| call.starts_with("info"))
                .count(),
            info_calls,
            "{projection}: {calls}"
        );
    }
    Ok(())
}

#[test]
fn ssh_readiness_reads_runtime_facts_in_one_connection_without_hooks() -> Result<()> {
    let f = Fixture::new()?;
    let checkout = f.0.join("project");
    let marker = checkout.join("ran-hook");
    fs::write(
        checkout.join(".devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image": "alpine",
            "initializeCommand": ["touch", &marker],
        }))?,
    )?;
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?;
    script(
        &ssh,
        &fixture.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\necho call >> \"$HOME/ssh-calls\"\n",
            1,
        ),
    )?;
    for args in [
        ["doctor", "--provider", "remote", "--output", "json"].as_slice(),
        &["check", "--provider", "remote"],
    ] {
        for log in ["ssh-calls", "podman-calls"] {
            let _ = fs::remove_file(f.0.join(log));
        }
        // Readiness may fail on missing provider tools; the runtime rows do not.
        let output = f
            .command("remote")
            .current_dir(&checkout)
            .args(args)
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        if args.contains(&"json") {
            let report: Value = serde_json::from_str(&stdout)?;
            let checks = report
                .get("checks")
                .and_then(Value::as_array)
                .context("missing checks")?;
            for check in [
                "SSH connection",
                "Rootless",
                "Subordinate UIDs",
                "Subordinate GIDs",
            ] {
                assert_eq!(row(checks, check), Some("pass"), "{check}: {report}");
            }
            assert_eq!(
                report
                    .pointer("/runtime/uid_mappings/1/size")
                    .and_then(Value::as_u64),
                Some(65536)
            );
        } else {
            assert!(stdout.contains("pass  Subordinate GIDs"), "{stdout}");
        }
        assert_eq!(
            fs::read_to_string(f.0.join("ssh-calls"))?,
            "call\n",
            "{args:?}"
        );
        let calls = fs::read_to_string(f.0.join("podman-calls"))?;
        assert_eq!(
            calls
                .lines()
                .map(|call| call.split(' ').next().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["--version", "info"],
            "{calls}"
        );
    }
    assert!(!marker.exists());
    Ok(())
}

#[test]
fn provider_restart_policy_is_opt_in_and_requires_rebuild_to_change() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","userEnvProbe":"none"}"#,
    )?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    let run = |action| {
        f.command("local")
            .args([action, "demo", "--provider", "local"])
            .output()
    };
    let up = run("up")?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(!fs::read_to_string(f.0.join("create-args"))?.contains("--restart"));
    let config = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&config)?.replacen(
        "    type: local",
        "    type: local\n    restart: unless-stopped",
        1,
    );
    fs::write(&config, contents)?;
    let drift = run("up")?;
    assert!(!drift.status.success());
    assert!(String::from_utf8(drift.stderr)?.contains("rebuild"));
    let rebuilt = run("rebuild")?;
    ensure!(
        rebuilt.status.success(),
        "{}",
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    assert!(
        fs::read_to_string(f.0.join("create-args"))?
            .lines()
            .any(|arg| arg == "--restart=unless-stopped")
    );
    Ok(())
}

#[test]
fn doctor_checks_persistent_restart_service_enablement_without_changing_it() -> Result<()> {
    let f = Fixture::new()?;
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    script(
        &f.0.join("systemctl"),
        include_str!("../fixtures/podman-restart/systemctl.sh"),
    )?;
    let config = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&config)?;
    let doctor = |state| {
        f.command("local")
            .env("UNIT_STATE", state)
            .args(["doctor", "--provider", "local", "--output", "json"])
            .output()
    };
    let label = "Podman restart service";
    let default = doctor("enabled")?;
    ensure!(
        default.status.success(),
        "{}",
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(!String::from_utf8(default.stdout)?.contains(label));
    let enabled = original.replacen(
        "    type: local",
        "    type: local\n    restart: unless-stopped",
        1,
    );
    fs::write(&config, &enabled)?;
    for (state, expected) in [
        ("enabled", "pass"),
        ("enabled-runtime", "warn"),
        ("disabled", "warn"),
    ] {
        let output = doctor(state)?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        let check = report
            .get("checks")
            .and_then(Value::as_array)
            .and_then(|checks| {
                checks
                    .iter()
                    .find(|check| check.get("check").and_then(Value::as_str) == Some(label))
            })
            .context("missing restart service check")?;
        assert_eq!(
            check.get("status").and_then(Value::as_str),
            Some(expected),
            "{check}"
        );
        if state == "disabled" {
            assert!(
                check
                    .get("detail")
                    .and_then(Value::as_str)
                    .is_some_and(|detail| detail.contains("disabled for boot"))
            );
        }
        assert_eq!(fs::read_to_string(&config)?, enabled);
    }
    Ok(())
}
