use std::fs;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Fixture, ROOTLESS_INFO, projecting_podman, script};

const OLD: &str = include_str!("../../fixtures/podman-restart/v5.7.1.service");
const NEW: &str = include_str!("../../fixtures/podman-restart/v5.8.2.service");

fn check(report: &Value, name: &str) -> Result<(String, String)> {
    let entry = report["checks"]
        .as_array()
        .and_then(|checks| checks.iter().find(|check| check["check"] == name))
        .with_context(|| format!("missing {name} check: {report}"))?;
    let status = entry["status"].as_str().context("missing status")?;
    let detail = entry["detail"].as_str().context("missing detail")?;
    Ok((status.to_owned(), detail.to_owned()))
}

#[test]
fn doctor_grades_the_installed_restart_unit_even_with_a_conflicting_version() -> Result<()> {
    let f = Fixture::new()?;
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?.replacen(
            "    type: local",
            "    type: local\n    restart: unless-stopped",
            1,
        ),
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
    projecting_podman(&f, ROOTLESS_INFO, "--version")?;
    let podman = f.0.join("custom podman");
    let fixture = fs::read_to_string(&podman)?.replace(
        "--version) exit 0 ;;",
        "--version) printf '%s\\n' \"$PODMAN_VERSION\"; exit 0 ;;",
    );
    let passes = "starts eligible unless-stopped containers";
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
            fixture.replace(ROOTLESS_INFO, "[false,false,false,null,null]")
        };
        script(&podman, &body)?;
        fs::write(
            f.0.join("restart.service"),
            unit.unwrap_or_default()
                .replace("@@PODMAN@@", "/usr/bin/podman"),
        )?;
        let output = f
            .command("local")
            .env("SCOPE", scope)
            .env("UNIT_STATE", enabled)
            .env("UNIT_READABLE", if unit.is_some() { "yes" } else { "no" })
            .env("PODMAN_VERSION", version)
            .args(["doctor", "--provider", "local", "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        let service = check(&report, "Podman restart service")?;
        assert_eq!(
            service.0,
            if enabled == "enabled" { "pass" } else { "warn" }
        );
        let policy = check(&report, "Podman unless-stopped")?;
        assert_eq!(policy.0, status, "{scope} {enabled} {version}: {policy:?}");
        assert!(
            policy.1.contains(detail),
            "{scope} {enabled} {version}: {policy:?}"
        );
    }
    Ok(())
}
