use crate::Patch as _;
use std::{fs, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Fixture, ROOTLESS_INFO, projecting_podman, script};

const OLD: &str = include_str!("../../fixtures/podman-restart/v5.7.1.service");
const NEW: &str = include_str!("../../fixtures/podman-restart/v5.8.2.service");

fn check<'a>(report: &'a Value, name: &str) -> Result<(&'a str, &'a str)> {
    let entry = report["checks"]
        .as_array()
        .and_then(|checks| checks.iter().find(|check| check["check"] == name))
        .with_context(|| format!("missing {name} check: {report}"))?;
    let status = entry["status"].as_str().context("missing status")?;
    let detail = entry["detail"].as_str().context("missing detail")?;
    Ok((status, detail))
}

fn prepare(f: &Fixture) -> Result<String> {
    let config = f.0.join("sshpod/config.yaml");
    let raw = fs::read_to_string(&config)?;
    fs::write(
        &config,
        raw.replacen(
            "    type: local",
            "    type: local\n    restart: unless-stopped",
            1,
        )
        .replacen("custom podman", "podman", 1),
    )?;
    script(
        &f.0.join("systemctl"),
        r#"#!/bin/sh
if [ "$SCOPE" = user ]; then
    [ "$1" = --user ] || exit 96
    shift
fi
[ "$#" = 2 ] && [ "$2" = podman-restart.service ] || exit 96
case "$1" in
is-enabled) printf '%s\n' "$UNIT_STATE" ;;
cat) [ "$UNIT_READABLE" = yes ] && cat "$HOME/restart.service" ;;
*) exit 96 ;;
esac"#,
    )?;
    script(
        &f.0.join("id"),
        r#"#!/bin/sh
[ "$*" = -u ] || exit 96
case "$SCOPE" in
user) printf '1000\n' ;;
system) printf '0\n' ;;
*) exit 96 ;;
esac"#,
    )?;
    projecting_podman(f, ROOTLESS_INFO, "--version")?;
    let fixture = fs::read_to_string(f.0.join("custom podman"))?;
    Ok(fixture.patch(
        "--version) exit 0 ;;",
        "--version) printf '%s\\n' \"$PODMAN_VERSION\"; exit 0 ;;",
    ))
}

#[test]
fn doctor_grades_the_installed_restart_unit_even_with_a_conflicting_version() -> Result<()> {
    let f = Fixture::new()?;
    let fixture = prepare(&f)?;
    let podman = f.0.join("podman");
    let executable = podman
        .to_str()
        .context("fixture needs a UTF-8 Podman path")?;
    let passes = "selects eligible unless-stopped containers";
    let different_executable = NEW.replacen("@@PODMAN@@", "/opt/example/bin/podman", 1);
    let cases = [
        (
            "user",
            "enabled",
            Some(OLD),
            "podman version 6.0.0",
            "warn",
            "starts only containers",
        ),
        (
            "user",
            "disabled",
            Some(NEW),
            "podman version 5.4.2",
            "warn",
            "release does not establish support",
        ),
        (
            "user",
            "disabled",
            Some(NEW),
            "podman version 5.8.2",
            "pass",
            passes,
        ),
        (
            "system",
            "enabled",
            Some(NEW),
            "podman version 5.8.2",
            "pass",
            passes,
        ),
        (
            "user",
            "enabled",
            Some(different_executable.as_str()),
            "podman version 6.0.0",
            "warn",
            "executable differs",
        ),
        (
            "user",
            "enabled",
            Some("garbage"),
            "podman version 6.0.0",
            "warn",
            "unknown",
        ),
        (
            "user",
            "enabled",
            None,
            "podman version 5.4.2",
            "warn",
            "older than 5.8.0",
        ),
        (
            "user",
            "enabled",
            None,
            "podman version 6.0.0",
            "warn",
            "unknown",
        ),
        ("user", "enabled", None, "garbage", "warn", "unknown"),
    ];
    for (scope, enabled, unit, version, status, detail) in cases {
        let body = if scope == "user" {
            fixture.clone()
        } else {
            fixture.patch(ROOTLESS_INFO, "[false,false,false,null,null]")
        };
        script(&podman, &body)?;
        fs::write(
            f.0.join("restart.service"),
            unit.unwrap_or_default().replace("@@PODMAN@@", executable),
        )?;
        let output = doctor(&f, scope, enabled, unit.is_some(), version)?;
        verify_restart_rows(&output, enabled, status, detail)
            .with_context(|| format!("{scope} {enabled} {version}"))?;
    }
    Ok(())
}

#[test]
fn doctor_accepts_a_unit_that_names_the_executable_by_its_resolved_path() -> Result<()> {
    let f = Fixture::new()?;
    let fixture = prepare(&f)?;
    // The provider finds Podman through a link, as /bin/podman on a
    // merged-usr host, and the unit names the file it leads to.
    let real = f.0.join("real");
    fs::create_dir(&real)?;
    script(&real.join("podman"), &fixture)?;
    let link = f.0.join("podman");
    if link.exists() {
        fs::remove_file(&link)?;
    }
    std::os::unix::fs::symlink(real.join("podman"), &link)?;
    let resolved = fs::canonicalize(&link)?;
    let resolved = resolved.to_str().context("fixture needs a UTF-8 path")?;
    fs::write(
        f.0.join("restart.service"),
        NEW.patch("@@PODMAN@@", resolved),
    )?;
    let output = doctor(&f, "user", "enabled", true, "podman version 5.8.2")?;
    verify_restart_rows(
        &output,
        "enabled",
        "pass",
        "selects eligible unless-stopped containers",
    )
}

#[test]
fn doctor_keeps_unverifiable_executables_and_oversized_versions_advisory() -> Result<()> {
    let f = Fixture::new()?;
    let fixture = prepare(&f)?;
    let podman = f.0.join("podman");
    let executable = podman
        .to_str()
        .context("fixture needs a UTF-8 Podman path")?;
    fs::write(
        f.0.join("restart.service"),
        NEW.patch("@@PODMAN@@", executable),
    )?;

    script(
        &podman,
        &fixture.patch(
            "printf '%s\\n' \"$PODMAN_VERSION\"; exit 0",
            "exec head -c 70000 /dev/zero",
        ),
    )?;
    let output = doctor(&f, "user", "enabled", true, "")?;
    verify_restart_rows(
        &output,
        "enabled",
        "warn",
        "release does not establish support",
    )?;

    // A version that carries a second line cannot pose as the frame that
    // introduces the unit: it is not taken as a version at all.
    script(&podman, &fixture)?;
    let forged = "podman version 5.8.2\nsshpod-restart:unit\n/opt/example/bin/podman";
    let output = doctor(&f, "user", "enabled", true, forged)?;
    verify_restart_rows(
        &output,
        "enabled",
        "warn",
        "release does not establish support",
    )?;

    script(&f.0.join("custom podman"), &fixture)?;
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?.replacen("/podman'", "/custom podman'", 1),
    )?;
    let output = doctor(&f, "user", "enabled", true, "podman version 5.8.2")?;
    verify_restart_rows(
        &output,
        "enabled",
        "warn",
        "could not verify the provider's Podman executable path",
    )
}

fn doctor(
    f: &Fixture,
    scope: &str,
    enabled: &str,
    readable: bool,
    version: &str,
) -> std::io::Result<Output> {
    f.command("local")
        .env("SCOPE", scope)
        .env("UNIT_STATE", enabled)
        .env("UNIT_READABLE", if readable { "yes" } else { "no" })
        .env("PODMAN_VERSION", version)
        .args(["doctor", "--provider", "local", "--output", "json"])
        .output()
}

fn verify_restart_rows(output: &Output, enabled: &str, status: &str, detail: &str) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    let service = check(&report, "Podman restart service")?;
    assert_eq!(
        service.0,
        if enabled == "enabled" { "pass" } else { "warn" },
        "{service:?}"
    );
    let policy = check(&report, "Podman unless-stopped")?;
    assert_eq!(policy.0, status, "{policy:?}");
    assert!(policy.1.contains(detail), "{policy:?}");
    Ok(())
}

/// The service check alone, for the unit and enablement given.
fn service_row(f: &Fixture, unit: &str, enabled: &str, version: &str) -> Result<(String, String)> {
    fs::write(f.0.join("restart.service"), unit)?;
    let output = doctor(f, "user", enabled, true, version)?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    let (status, detail) = check(&report, "Podman restart service")?;
    Ok((status.to_owned(), detail.to_owned()))
}

#[test]
fn doctor_advises_enabling_the_service_only_when_the_unit_would_honor_the_policy() -> Result<()> {
    let f = Fixture::new()?;
    let fixture = prepare(&f)?;
    let podman = f.0.join("podman");
    script(&podman, &fixture)?;
    let executable = podman
        .to_str()
        .context("fixture needs a UTF-8 Podman path")?;
    let new = NEW.patch("@@PODMAN@@", executable);
    let old = OLD.patch("@@PODMAN@@", executable);
    let advice = "enable podman-restart.service";

    // Podman older than 5.8: the unit ignores the policy, enabled or not.
    let (status, detail) = service_row(&f, &old, "disabled", "podman version 5.4.2")?;
    assert_eq!(status, "skip", "{detail}");
    assert!(detail.contains("enabling it would not help"), "{detail}");
    assert!(!detail.contains(advice), "{detail}");
    let text = f
        .command("local")
        .env("SCOPE", "user")
        .env("UNIT_STATE", "disabled")
        .env("UNIT_READABLE", "yes")
        .env("PODMAN_VERSION", "podman version 5.4.2")
        .args(["doctor", "--provider", "local"])
        .output()?;
    let text = String::from_utf8(text.stdout)?;
    assert!(!text.contains(advice), "{text}");
    assert_eq!(text.matches("\nwarn").count(), 1, "{text}");
    assert!(
        text.contains("starts only containers with restart policy always"),
        "{text}"
    );
    let (status, detail) = service_row(&f, &old, "enabled", "podman version 5.4.2")?;
    assert_eq!(
        (status.as_str(), detail.as_str()),
        ("pass", "enabled for boot on the provider")
    );

    // A unit that honors the policy, or one sshpod cannot grade: enabling helps.
    for unit in [new.as_str(), "garbage"] {
        let (status, detail) = service_row(&f, unit, "disabled", "podman version 5.8.2")?;
        assert_eq!(status, "warn", "{detail}");
        assert!(detail.contains(advice), "{detail}");
    }
    Ok(())
}
