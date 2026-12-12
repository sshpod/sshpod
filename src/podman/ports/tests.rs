use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    BindScope, EngineLocation, LOCATION_SCRIPT, creation_bindings_requested, location_arguments,
    parse_bindings,
};

#[test]
fn engine_location_is_unknown_unless_clearly_reported() {
    for (output, expected) in [
        ("host\nfalse\n", EngineLocation::Local),
        ("host\ntrue\n", EngineLocation::Remote),
        ("machine\ntrue\n", EngineLocation::Remote),
        ("machine\nfalse\n", EngineLocation::MachineGuest),
        // The marker lookup was indeterminate, so only a remote answer is clear.
        ("unknown\nfalse\n", EngineLocation::Unknown),
        ("unknown\ntrue\n", EngineLocation::Remote),
        ("false\n", EngineLocation::Unknown),
        ("host\n", EngineLocation::Unknown),
        ("", EngineLocation::Unknown),
        ("host\nnull", EngineLocation::Unknown),
        ("host\n\"false\"", EngineLocation::Unknown),
        ("host\nFALSE", EngineLocation::Unknown),
        ("host\nfalse\ntrue", EngineLocation::Unknown),
        ("Machine\nfalse", EngineLocation::Unknown),
        ("machine host\nfalse", EngineLocation::Unknown),
    ] {
        assert_eq!(EngineLocation::parse(output), expected, "{output:?}");
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The script runs the configured Podman with exactly Podman's template,
/// keeps its exit status, and reports the marker file without interpolating
/// either path.
#[test]
fn the_location_script_reports_the_machine_marker_and_podmans_answer() -> Result<()> {
    let output = Command::new("mktemp").arg("-d").output()?;
    ensure!(output.status.success(), "mktemp failed");
    let scratch = Scratch(PathBuf::from(String::from_utf8(output.stdout)?.trim()));
    let podman = scratch.0.join("pod'man $(touch injected)");
    fs::write(
        &podman,
        "#!/bin/sh\n[ \"$#\" = 3 ] && [ \"$1\" = info ] && [ \"$2\" = --format ] && [ \"$3\" = '{{json .Host.ServiceIsRemote}}' ] || exit 125\necho \"${ANSWER:-false}\"\nexit \"${CODE:-0}\"\n",
    )?;
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o700))?;
    let marker = scratch.0.join("podman-machine; touch injected");
    let run = |code: &str| -> Result<(Option<i32>, EngineLocation)> {
        let output = Command::new("/bin/sh")
            .args(location_arguments(
                podman.to_str().context("path")?,
                marker.to_str().context("path")?,
            ))
            .current_dir(&scratch.0)
            .env("CODE", code)
            .output()?;
        Ok((
            output.status.code(),
            EngineLocation::parse(&String::from_utf8(output.stdout)?),
        ))
    };
    assert_eq!(run("0")?, (Some(0), EngineLocation::Local));
    assert_eq!(run("7")?.0, Some(7));
    fs::write(&marker, "applehv\n")?;
    assert_eq!(run("0")?, (Some(0), EngineLocation::MachineGuest));
    assert!(!scratch.0.join("injected").exists());
    assert!(LOCATION_SCRIPT.contains("\"$1\"") && LOCATION_SCRIPT.contains("\"$2\""));
    Ok(())
}

/// `test -e` is also false when the marker's parent cannot be searched, so
/// only an absence below a searchable ancestor is reported as a host.
#[test]
fn an_unsearchable_marker_parent_leaves_the_location_unknown() -> Result<()> {
    let output = Command::new("mktemp").arg("-d").output()?;
    ensure!(output.status.success(), "mktemp failed");
    let scratch = Scratch(PathBuf::from(String::from_utf8(output.stdout)?.trim()));
    let podman = scratch.0.join("podman");
    fs::write(&podman, "#!/bin/sh\necho false\n")?;
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o700))?;
    let locate = |marker: &std::path::Path| -> Result<EngineLocation> {
        let output = Command::new("/bin/sh")
            .args(location_arguments(
                podman.to_str().context("path")?,
                marker.to_str().context("path")?,
            ))
            .output()?;
        Ok(EngineLocation::parse(&String::from_utf8(output.stdout)?))
    };
    let missing = scratch.0.join("missing/containers/podman-machine");
    assert_eq!(locate(&missing)?, EngineLocation::Local);
    let locked = scratch.0.join("locked");
    let marker = locked.join("podman-machine");
    fs::create_dir(&locked)?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let lookup = fs::symlink_metadata(&marker)
        .err()
        .map(|error| error.kind());
    let located = locate(&marker);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700))?;
    // Root searches any directory, which makes its lookup definite.
    if lookup == Some(std::io::ErrorKind::PermissionDenied) {
        assert_eq!(located?, EngineLocation::Unknown);
    }
    assert_eq!(locate(&marker)?, EngineLocation::Local);
    fs::write(&marker, "qemu\n")?;
    assert_eq!(locate(&marker)?, EngineLocation::MachineGuest);
    Ok(())
}

#[test]
fn only_a_clear_empty_answer_means_no_creation_bindings() {
    for (output, requested) in [
        ("{}", Some(false)),
        ("null", None),
        ("{}\n", Some(false)),
        (
            r#"{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}"#,
            Some(true),
        ),
        (r#"{"8080/tcp":null}"#, Some(true)),
        (r#"{"80/tcp":[],"80/tcp":[]}"#, None),
        ("[]", None),
        ("", None),
        ("not JSON", None),
    ] {
        assert_eq!(creation_bindings_requested(output), requested, "{output:?}");
    }
}

/// Wrap a ports map the way the bounded query prints it.
fn running(ports: &Value) -> String {
    json!({"Running": true, "Ports": ports}).to_string()
}

#[test]
fn reports_loopback_wildcard_ipv6_and_other_bindings_accurately() -> anyhow::Result<()> {
    let output = json!({
        "80/tcp": [
            {"HostIp": "127.0.0.1", "HostPort": "8080"},
            {"HostIp": "", "HostPort": "8081"},
            {"HostIp": "0.0.0.0", "HostPort": "8082"},
            {"HostIp": "::1", "HostPort": "8083"},
            {"HostIp": "::", "HostPort": "8084"},
            {"HostIp": "192.0.2.1", "HostPort": "8085"}
        ],
        "53/udp": [{"HostIp": "127.0.0.1", "HostPort": "5353"}],
        "443/tcp": null
    });
    let bindings =
        parse_bindings(&running(&output)).ok_or_else(|| anyhow::anyhow!("valid bindings"))?;
    let shown: Vec<_> = bindings
        .iter()
        .map(|binding| (binding.to_string(), binding.scope))
        .collect();
    assert_eq!(
        shown,
        [
            ("127.0.0.1:5353->53/udp".to_owned(), BindScope::Loopback),
            ("127.0.0.1:8080->80/tcp".to_owned(), BindScope::Loopback),
            ("*:8081->80/tcp".to_owned(), BindScope::Wildcard),
            ("0.0.0.0:8082->80/tcp".to_owned(), BindScope::Wildcard),
            ("[::1]:8083->80/tcp".to_owned(), BindScope::Loopback),
            ("[::]:8084->80/tcp".to_owned(), BindScope::Wildcard),
            ("192.0.2.1:8085->80/tcp".to_owned(), BindScope::Other),
        ]
    );
    let wildcard = serde_json::to_value(bindings.get(2))?;
    assert_eq!(
        wildcard,
        json!({"host_ip":null,"host_port":8081,"container_port":80,"protocol":"tcp","scope":"wildcard"})
    );
    let loopback = serde_json::to_value(bindings.get(4))?;
    assert_eq!(loopback.get("host_ip"), Some(&json!("::1")));
    Ok(())
}

#[test]
fn an_empty_map_is_an_observed_empty_set() {
    assert_eq!(
        parse_bindings("{\"Running\":true,\"Ports\":{}}\n"),
        Some(Vec::new())
    );
    assert_eq!(
        parse_bindings(&running(&json!({"80/tcp": null}))),
        Some(Vec::new())
    );
    assert_eq!(
        parse_bindings(&running(&json!({"80/tcp": []}))),
        Some(Vec::new())
    );
}

#[test]
fn a_stopped_container_has_no_observed_bindings() {
    let ports = json!({"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8080"}]});
    assert_eq!(
        parse_bindings(&json!({"Running": false, "Ports": ports}).to_string()),
        None
    );
    assert!(parse_bindings(&running(&ports)).is_some());
    for output in [
        json!({"Ports": ports}),
        json!({"Running": "true", "Ports": ports}),
        json!({"Running": null, "Ports": ports}),
        json!({"Running": true, "Ports": ports, "Extra": 1}),
    ] {
        assert_eq!(parse_bindings(&output.to_string()), None, "{output}");
    }
}

#[test]
fn duplicate_keys_and_non_object_bindings_are_unknown() {
    for output in [
        // A later duplicate port key could hide a wildcard binding.
        r#"{"Running":true,"Ports":{"80/tcp":[{"HostIp":"0.0.0.0","HostPort":"80"}],"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"80"}]}}"#,
        r#"{"Running":true,"Ports":{"80/tcp":[{"HostIp":"0.0.0.0","HostIp":"127.0.0.1","HostPort":"80"}]}}"#,
        r#"{"Running":true,"Running":false,"Ports":{}}"#,
        r#"{"Running":true,"Ports":{"80/tcp":[["127.0.0.1","80"]]}}"#,
        r#"{"Running":true,"Ports":{"80/tcp":[null]}}"#,
        r#"{"Running":true,"Ports":{"80/tcp":["127.0.0.1:80"]}}"#,
        r#"{"Running":true,"Ports":[["80/tcp",null]]}"#,
        // Serde reads structs from arrays too; the root must be an object.
        "[true,{}]",
        r#"[true,{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"80"}]}]"#,
    ] {
        assert_eq!(parse_bindings(output), None, "{output}");
    }
}

#[test]
fn malformed_observations_are_unknown_rather_than_partial() {
    for output in ["", "null", "not JSON", "[]", "{}"] {
        assert_eq!(parse_bindings(output), None, "{output}");
    }
    assert_eq!(
        parse_bindings(r#"{"Running":true,"Ports":{"80/tcp":[]}"#),
        None
    );
    for ports in [
        "null",
        "[]",
        r#"{"80":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}"#,
        r#"{"80/TCP":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}"#,
        r#"{"080/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"08080"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"0"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"65536"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":" 8080"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":8080}]}"#,
        r#"{"80/tcp":[{"HostIp":"localhost","HostPort":"8080"}]}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1\u001b[2J","HostPort":"8080"}]}"#,
        r#"{"80/tcp":[{"HostPort":"8080"}]}"#,
        r#"{"80/tcp":{"HostIp":"127.0.0.1","HostPort":"8080"}}"#,
        r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}],"81/tcp":[{"HostIp":"bad","HostPort":"1"}]}"#,
    ] {
        let output = format!(r#"{{"Running":true,"Ports":{ports}}}"#);
        assert_eq!(parse_bindings(&output), None, "{output}");
    }
}

#[test]
fn marker_test_errors_leave_the_location_unknown() -> Result<()> {
    let output = Command::new("mktemp").arg("-d").output()?;
    ensure!(output.status.success(), "mktemp failed");
    let scratch = Scratch(PathBuf::from(String::from_utf8(output.stdout)?.trim()));
    let podman = scratch.0.join("podman");
    fs::write(&podman, "#!/bin/sh\necho false\n")?;
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o700))?;
    for operator in ["-e", "-L", "-d", "-x"] {
        let script = format!(
            "test() {{ if [ \"$1\" = \"$FAIL_TEST\" ]; then return 2; fi; command test \"$@\"; }}\n{LOCATION_SCRIPT}"
        );
        let output = Command::new("/bin/sh")
            .args(["-c", &script, "marker-test"])
            .arg(&podman)
            .arg(scratch.0.join("absent/podman-machine"))
            .env("FAIL_TEST", operator)
            .output()?;
        ensure!(output.status.success(), "marker script failed");
        assert_eq!(
            EngineLocation::parse(&String::from_utf8(output.stdout)?),
            EngineLocation::Unknown,
            "{operator}"
        );
    }
    Ok(())
}
