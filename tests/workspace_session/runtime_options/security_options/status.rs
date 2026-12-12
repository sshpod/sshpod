use super::*;

fn status_fixture() -> Result<Fixture> {
    let f = namespace_fixture(Value::Null)?;
    let podman = f.0.join("custom podman");
    script(&podman, &fs::read_to_string(&podman)?.replace(
        "                test -f state || exit 125",
        r#"                test -f state || exit 125
                case "$4" in '{"SecurityOpt":{{json .HostConfig.SecurityOpt}},"CapAdd":{{json .HostConfig.CapAdd}},"NetworkMode":{{json .HostConfig.NetworkMode}},"UsernsMode":{{json .HostConfig.UsernsMode}},"IDMappings":{{json .HostConfig.IDMappings}},"RawRunArgs":{{json (index .Config.Labels "sshpod.raw-run-args")}},"Fingerprint":{{json (index .Config.Labels "sshpod.fingerprint")}},"AgentSources":[{{range .Mounts}}{{if and (eq .Destination "/run/sshpod-agent") (eq .Type "bind")}}{{json .Source}},{{end}}{{end}}null]}')
                    [ "$#" -eq 5 ] && [ "$3" = --format ] && [ "$5" = "$CID" ] || exit 97
                    echo observed >> security-inspections
                    case "${SECURITY_RESULT:-[]}" in
                        failure) printf 'SECRET_REMOTE\n' >&2; exit 125 ;;
                        disconnected) exit 255 ;;
                        oversized)
                            printf '{"SecurityOpt":[],"CapAdd":["NET_RAW"'
                            i=0; while [ "$i" -lt 8192 ]; do printf ',"NET_RAW"'; i=$((i+1)); done
                            printf ']}'
                            ;;
                        malformed) printf 'not json' ;;
                        array) printf '[[],[]]' ;;
                        missing) printf '{}' ;;
                        security-only) printf '{"SecurityOpt":["label=disable"]}' ;;
                        capability-only) printf '{"CapAdd":["NET_RAW"]}' ;;
                        *) printf '{"SecurityOpt":%s,"CapAdd":%s}' "${SECURITY_RESULT:-[]}" "${CAPABILITY_RESULT:-[]}" ;;
                    esac
                    exit 0
                ;; esac"#,
    ))?;
    // Observation must use the container, even when the repository cannot parse.
    fs::write(f.0.join("project/.devcontainer.json"), "not json")?;
    Ok(f)
}

#[test]
fn status_reports_observed_security_options_for_running_and_stopped_containers() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = status_fixture()?;
        fs::write(f.0.join("fingerprint"), "v1:original")?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            for (result, expected, text) in [
                (
                    r#"["label=disable","seccomp=unconfined","apparmor=unconfined","no-new-privileges"]"#,
                    json!([
                        "label=disable",
                        "seccomp=unconfined",
                        "apparmor=unconfined",
                        "no-new-privileges"
                    ]),
                    "label=disable, seccomp=unconfined, apparmor=unconfined, no-new-privileges",
                ),
                (
                    r#"["seccomp=/SECRET_REMOTE","LABEL=disable"]"#,
                    json!(["unexpected security option", "unexpected security option"]),
                    "unexpected security option, unexpected security option",
                ),
                ("[]", json!([]), "none"),
                ("null", Value::Null, "unavailable"),
                ("failure", Value::Null, "unavailable"),
                ("oversized", Value::Null, "unavailable"),
                ("{}", Value::Null, "unavailable"),
            ] {
                let output = f
                    .command(provider)
                    .env("SECURITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider, "--output", "json"])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let document: Value = serde_json::from_slice(&output.stdout)?;
                assert_eq!(document.get("security_options"), Some(&expected));
                assert_eq!(
                    document.get("state"),
                    Some(&json!(if state == "running" {
                        "running"
                    } else {
                        "stopped"
                    }))
                );
                assert!(!String::from_utf8(output.stdout)?.contains("SECRET_REMOTE"));
                assert!(!String::from_utf8(output.stderr)?.contains("SECRET_REMOTE"));
                let output = f
                    .command(provider)
                    .env("SECURITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8(output.stdout)?;
                assert!(
                    stdout.contains(&format!("Security options: {text}")),
                    "{stdout}"
                );
                assert!(!stdout.contains("SECRET_REMOTE"));
                assert!(!String::from_utf8(output.stderr)?.contains("SECRET_REMOTE"));
            }
        }
        assert!(f.0.join("security-inspections").exists());
    }
    Ok(())
}

#[test]
fn missing_container_has_unavailable_security_without_targeted_inspection() -> Result<()> {
    let f = status_fixture()?;
    let output = f
        .command("local")
        .env("SECURITY_RESULT", r#"["label=disable"]"#)
        .args(["status", "demo", "--provider", "local", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(document.get("state"), Some(&json!("not-created")));
    assert_eq!(document.get("security_options"), Some(&Value::Null));
    assert_eq!(
        document.get("observed_capability_additions"),
        Some(&Value::Null)
    );
    assert!(!f.0.join("security-inspections").exists());
    Ok(())
}

#[test]
fn status_distinguishes_absent_and_malformed_agent_mounts() -> Result<()> {
    let f = Fixture::new()?;
    for (sources, expected, text) in [
        (json!([null]), json!(false), "absent"),
        // Without sshpod's recorded generation, a bind there is not an agent mount.
        (json!(["/private", null]), json!(false), "absent"),
        (json!([]), Value::Null, "unavailable"),
        (json!([0, null]), Value::Null, "unavailable"),
        (json!(["a", "b", null]), Value::Null, "unavailable"),
        (json!(["a"]), Value::Null, "unavailable"),
    ] {
        let observation =
            json!({"AgentSources":sources,"NetworkMode":"bridge","CapAdd":["NET_RAW"]});
        for json_output in [false, true] {
            let mut cmd = f.command("local");
            cmd.env("RUNTIME_RESULT", observation.to_string()).args([
                "status",
                "demo",
                "--provider",
                "local",
            ]);
            if json_output {
                cmd.args(["--output", "json"]);
            }
            let out = cmd.output()?;
            ensure!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            if json_output {
                let doc: Value = serde_json::from_slice(&out.stdout)?;
                assert_eq!(doc.get("agent_mount"), Some(&expected));
                assert_eq!(
                    doc.get("observed_capability_additions"),
                    Some(&json!(["NET_RAW"]))
                );
            } else {
                assert!(String::from_utf8(out.stdout)?.contains(&format!("Agent mount: {text}")));
            }
        }
    }
    Ok(())
}

#[test]
fn capability_observation_uses_one_bounded_inspect_and_never_configuration() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = status_fixture()?;
        fs::write(f.0.join("fingerprint"), "v1:original")?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            for (result, expected, text) in [
                (
                    r#"["CAP_NET_RAW","net_admin","cAp_ChOwN"]"#,
                    json!(["NET_RAW", "NET_ADMIN", "CHOWN"]),
                    "NET_RAW, NET_ADMIN, CHOWN",
                ),
                (
                    r#"["CAP_ALL","CAP_SYS_ADMIN","21","SECRET_REMOTE","NET_RAW,NET_ADMIN"]"#,
                    json!([
                        "ALL",
                        "SYS_ADMIN",
                        "unexpected capability",
                        "unexpected capability",
                        "unexpected capability"
                    ]),
                    "ALL, SYS_ADMIN, unexpected capability, unexpected capability, unexpected capability",
                ),
                ("[]", json!([]), "none"),
                ("null", Value::Null, "unavailable"),
                ("{}", Value::Null, "unavailable"),
            ] {
                fs::write(f.0.join("security-inspections"), "")?;
                let output = f
                    .command(provider)
                    .env("CAPABILITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider, "--output", "json"])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let document: Value = serde_json::from_slice(&output.stdout)?;
                assert_eq!(
                    document.get("observed_capability_additions"),
                    Some(&expected)
                );
                assert_eq!(
                    fs::read_to_string(f.0.join("security-inspections"))?,
                    "observed\n"
                );
                assert!(!String::from_utf8(output.stdout)?.contains("SECRET_REMOTE"));
                let output = f
                    .command(provider)
                    .env("CAPABILITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    String::from_utf8(output.stdout)?
                        .contains(&format!("Observed capability additions: {text}"))
                );
            }
        }
        // An explicit default capability may be absent from Podman's observation.
        write_config(&f, &json!({"capAdd":["CHOWN","NET_RAW"]}))?;
        for result in [
            "[]",
            "failure",
            "oversized",
            "malformed",
            "missing",
            "array",
        ] {
            let output = f
                .command(provider)
                .env("SECURITY_RESULT", result)
                .args(["status", "demo", "--provider", provider, "--output", "json"])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let document: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(
                document.get("observed_capability_additions"),
                Some(&if result == "[]" {
                    json!([])
                } else {
                    Value::Null
                })
            );
            assert!(!String::from_utf8(output.stdout)?.contains("CHOWN"));
        }
    }
    Ok(())
}

#[test]
fn partial_observations_preserve_the_present_field_and_leave_the_other_unavailable() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = status_fixture()?;
        fs::write(f.0.join("fingerprint"), "v1:original")?;
        for state in ["running", "exited"] {
            fs::write(f.0.join("state"), state)?;
            for (result, security, capabilities, security_text, capability_text) in [
                (
                    "security-only",
                    json!(["label=disable"]),
                    Value::Null,
                    "label=disable",
                    "unavailable",
                ),
                (
                    "capability-only",
                    Value::Null,
                    json!(["NET_RAW"]),
                    "unavailable",
                    "NET_RAW",
                ),
            ] {
                let output = f
                    .command(provider)
                    .env("SECURITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider, "--output", "json"])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let document: Value = serde_json::from_slice(&output.stdout)?;
                assert_eq!(document.get("security_options"), Some(&security));
                assert_eq!(
                    document.get("observed_capability_additions"),
                    Some(&capabilities)
                );
                let output = f
                    .command(provider)
                    .env("SECURITY_RESULT", result)
                    .args(["status", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let stdout = String::from_utf8(output.stdout)?;
                assert!(stdout.contains(&format!("Security options: {security_text}\n")));
                assert!(stdout.contains(&format!(
                    "Observed capability additions: {capability_text}\n"
                )));
            }
        }
    }
    Ok(())
}

#[test]
fn observation_disconnect_propagates_to_unreachable_status() -> Result<()> {
    let f = status_fixture()?;
    fs::write(f.0.join("fingerprint"), "v1:original")?;
    fs::write(f.0.join("state"), "running")?;
    let output = f
        .command("remote")
        .env("SECURITY_RESULT", "disconnected")
        .args(["status", "demo", "--provider", "remote", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(document.get("state"), Some(&json!("unreachable")));
    assert_eq!(document.get("security_options"), Some(&Value::Null));
    assert_eq!(
        document.get("observed_capability_additions"),
        Some(&Value::Null)
    );
    Ok(())
}
