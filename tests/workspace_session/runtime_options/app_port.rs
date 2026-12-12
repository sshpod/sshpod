//! `appPort` publishing on the provider's loopback across both transports.

use super::security_options::write_config;
use super::*;

#[path = "app_port/checks.rs"]
mod checks;
#[path = "app_port/lifecycle.rs"]
mod lifecycle;
#[path = "app_port/post_review.rs"]
mod post_review;
#[path = "app_port/rebuild.rs"]
mod rebuild;
#[path = "app_port/status.rs"]
mod status;

// The mapping fixture answers every other `info` call. ENGINE_REMOTE picks
// Podman's answer, a failure, a hang, or a dropped SSH connection; a hook
// can write it to `engine-remote` to switch the engine for later queries.
const ENGINE: &str = r#"if [ "$1" = info ] && [ "$#" = 3 ] && [ "$3" = '{{json .Host.ServiceIsRemote}}' ]; then
    echo info >> engine-queries
    test "$2" = --format || exit 125
    test ! -f engine-remote || ENGINE_REMOTE=$(cat engine-remote)
    case "${ENGINE_REMOTE:-false}" in
        fail) exit 125 ;;
        hang) exec sleep 30 ;;
        disconnect) exit 255 ;;
    esac
    echo "${ENGINE_REMOTE:-false}"
    exit 0
fi
"#;

// The running state comes from the container's state file unless
// PORTS_RUNNING overrides it; PORTS_RAW replaces the whole answer.
const PORTS: &str = r#"                case "$4" in *NetworkSettings.Ports*)
                    echo ports >> port-inspections
                    test -z "${PORTS_CHECK_COMMIT:-}" || cp "$HOME/sshpod/config.yaml" "$HOME/at-port-observation.yaml"
                    test -z "${PORTS_HANG:-}" || exec sleep 30
                    test -z "${PORTS_EXIT:-}" || exit "$PORTS_EXIT"
                    if [ -n "${PORTS_RAW:-}" ]; then printf '%s' "$PORTS_RAW"; exit 0; fi
                    running=false
                    [ "$(cat "${container:-.}/state")" != running ] || running=true
                    test -z "${PORTS_OVERSIZE:-}" || head -c 70000 /dev/zero | tr '\0' ' '
                    printf '{"Running":%s,"Ports":%s}' "${PORTS_RUNNING:-$running}" "${PORTS_RESULT:-null}"
                    exit 0 ;;
                esac
"#;

// Every network inspection is logged; NETWORK_HANG stalls it,
// NETWORK_OVERSIZE floods it past the byte cap, NETWORK_STARTS has another
// client start the container just before the answer, and
// NETWORK_DISCONNECT_ONCE drops the connection of the first one.
const NETWORK_HOOKS: &str = r#"                case "$4" in *NetworkMode*)
                    echo network >> network-inspections
                    test -z "${NETWORK_HANG:-}" || exec sleep 30
                    test -z "${NETWORK_OVERSIZE:-}" || head -c 70000 /dev/zero | tr '\0' ' '
                    test -z "${NETWORK_STARTS:-}" || echo running > "${container:-.}/state"
                    if [ -n "${NETWORK_DISCONNECT_ONCE:-}" ] && [ ! -f network-disconnected ]; then
                        touch network-disconnected
                        exit 255
                    fi ;;
                esac
"#;

const NETWORK: &str = "                case \"$4\" in *NetworkMode*)";
const MAPPING: &str = ". \"$MAPPING_FIXTURE\"\n";
const BINDINGS: &str = r#"{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}],"7000/tcp":[{"HostIp":"127.0.0.1","HostPort":"9000"}],"7001/tcp":[{"HostIp":"127.0.0.1","HostPort":"9001"}]}"#;

pub(super) fn publishing_podman(f: &Fixture, fixture: &str) -> Result<()> {
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fixture
            .replace(MAPPING, &format!("{ENGINE}{MAPPING}"))
            .replace(NETWORK, &format!("{PORTS}{NETWORK_HOOKS}{NETWORK}")),
    )
}

/// The rebuild fixture, logging every call's arguments to `operations`.
fn rebuild_fixture(settings: &Value) -> Result<Fixture> {
    let f = namespace_fixture(Value::Null)?;
    let podman = include_str!("../../fixtures/podman-rebuild.sh").replace(
        "case \"$1\" in",
        "printf '%s\\n' \"$*\" >> operations\ncase \"$1\" in",
    );
    publishing_podman(&f, &podman)?;
    write_config(&f, settings)?;
    Ok(f)
}

fn command_names(operations: &[String]) -> Vec<&str> {
    operations
        .iter()
        .filter_map(|line| line.split(' ').next())
        .collect()
}

fn fixture(settings: &Value) -> Result<Fixture> {
    let f = namespace_fixture(Value::Null)?;
    let podman = fs::read_to_string(f.0.join("custom podman"))?;
    publishing_podman(&f, &podman)?;
    write_config(&f, settings)?;
    Ok(f)
}

fn lines(path: &std::path::Path) -> Result<Vec<String>> {
    Ok(if path.exists() {
        fs::read_to_string(path)?
            .lines()
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    })
}

fn up(f: &Fixture, provider: &str) -> std::process::Command {
    let mut command = f.command(provider);
    command
        .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
        .env("PORTS_RESULT", BINDINGS)
        .args(["up", "demo", "--provider", provider]);
    command
}

#[test]
fn up_publishes_loopback_mappings_and_reports_them_after_start() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":["9000-9001:7000-7001", 8080, "8080:8080"]}))?;
        let output = up(&f, provider).output()?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{provider}: {stderr}");
        let args = lines(&f.0.join("create-args"))?;
        let publish: Vec<_> = args
            .windows(2)
            .filter(|pair| pair.first().is_some_and(|arg| arg == "--publish"))
            .filter_map(|pair| pair.get(1).map(String::as_str))
            .collect();
        assert_eq!(
            publish,
            [
                "127.0.0.1:8080:8080/tcp",
                "127.0.0.1:9000-9001:7000-7001/tcp"
            ]
        );
        // Before initialization, before image preparation, and right before create.
        assert_eq!(
            lines(&f.0.join("engine-queries"))?,
            ["info", "info", "info"]
        );
        assert!(
            stderr.contains(&format!(
                "Publishing appPort on provider {provider:?} loopback: 127.0.0.1:8080:8080/tcp"
            )),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "Published on provider {provider:?}: 127.0.0.1:9001->7001/tcp"
            )),
            "{stderr}"
        );
        // The mapping is part of the creation fingerprint, so resuming the
        // same configuration needs no rebuild, only the locality check that
        // precedes reusing a running container.
        fs::write(f.0.join("engine-queries"), "")?;
        let resumed = up(&f, provider).output()?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        assert_eq!(lines(&f.0.join("engine-queries"))?, ["info", "info"]);
        write_config(&f, &json!({"appPort":[8081]}))?;
        let drift = up(&f, provider).output()?;
        assert!(!drift.status.success());
        assert!(String::from_utf8(drift.stderr)?.contains("configuration drift"));
    }
    Ok(())
}

#[test]
fn remote_or_unknown_engines_fail_up_and_rebuild_before_side_effects() -> Result<()> {
    for provider in ["local", "remote"] {
        for action in ["up", "rebuild"] {
            for (engine, message) in [
                ("true", "is a remote service"),
                ("null", "could not confirm"),
                ("fail", "could not confirm"),
                ("hang", "could not confirm"),
                (
                    "disconnect",
                    if provider == "remote" {
                        "provider \"remote\" is unreachable"
                    } else {
                        "could not confirm"
                    },
                ),
                ("machine", "is a Podman machine guest"),
            ] {
                // The machine marker's absolute path can only be redirected
                // in the SSH shim.
                if engine == "machine" && provider == "local" {
                    continue;
                }
                let f = namespace_fixture(Value::Null)?;
                let podman = fs::read_to_string(f.0.join("custom podman"))?;
                publishing_podman(&f, &podman)?;
                if engine == "machine" {
                    redirect_machine_marker(&f, "podman-machine")?;
                    fs::write(f.0.join("podman-machine"), "qemu\n")?;
                }
                let marker = f.0.join("initialize-ran");
                write_config(
                    &f,
                    &json!({"appPort":[8080], "initializeCommand":["touch", marker]}),
                )?;
                if action == "rebuild" {
                    fs::write(f.0.join("state"), "running\n")?;
                    fs::write(f.0.join("fingerprint"), "v1:original")?;
                }
                let settings = f.0.join("sshpod/config.yaml");
                let before = fs::read(&settings)?;
                let output = f
                    .command(provider)
                    .env(
                        "ENGINE_REMOTE",
                        if engine == "machine" { "false" } else { engine },
                    )
                    .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
                    .args([action, "demo", "--provider", provider])
                    .output()?;
                assert!(!output.status.success());
                let stderr = String::from_utf8(output.stderr)?;
                assert!(
                    stderr.contains(message),
                    "{provider} {action} {engine}: {stderr}"
                );
                assert_eq!(lines(&f.0.join("engine-queries"))?, ["info"]);
                assert!(!marker.exists());
                assert!(!f.0.join("create-args").exists());
                assert!(
                    !lines(&f.0.join("operations"))?
                        .iter()
                        .any(|op| matches!(op.as_str(), "create" | "stop" | "start" | "rm"))
                );
                assert_eq!(fs::read(settings)?, before);
            }
        }
    }
    Ok(())
}

/// Point the SSH shim's remote command at a fixture path, relative to the
/// fixture home, for the machine marker the provider reads at its absolute
/// path.
fn redirect_machine_marker(f: &Fixture, marker: &str) -> Result<()> {
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replace(
            "exec /bin/sh -c \"$6\"",
            &format!(
                "exec /bin/sh -c \"$(printf '%s' \"$6\" | sed \"s#/etc/containers/podman-machine#$HOME/{marker}#\")\""
            ),
        ),
    )
}

#[test]
fn a_machine_guest_marker_is_ignored_when_absent() -> Result<()> {
    let f = fixture(&json!({"appPort":[8080]}))?;
    redirect_machine_marker(&f, "podman-machine")?;
    let output = up(&f, "remote").output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn a_created_container_that_cannot_publish_is_removed_before_start() -> Result<()> {
    for provider in ["local", "remote"] {
        for observed in [
            r#"{"NetworkMode":"host"}"#,
            r#"{"NetworkMode":"pod"}"#,
            r#"{"NetworkMode":"none"}"#,
            r#"{"NetworkMode":""}"#,
            r#"{"NetworkMode":" "}"#,
            r#"{"NetworkMode":"custom-project-network"}"#,
            "",
        ] {
            let f = fixture(&json!({"appPort":[8080]}))?;
            let output = f
                .command(provider)
                .env("RUNTIME_RESULT", observed)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains("appPort mappings cannot take effect"),
                "{observed}: {stderr}"
            );
            assert!(stderr.contains("it was removed"), "{stderr}");
            // Port-conflict advice belongs to Podman's create error only.
            assert!(!stderr.contains("already in use"), "{stderr}");
            let operations = lines(&f.0.join("operations"))?;
            assert!(operations.iter().any(|op| op == "rm"), "{operations:?}");
            assert!(!operations.iter().any(|op| op == "start"), "{operations:?}");
            assert!(!f.0.join("state").exists());
        }
    }
    Ok(())
}

#[test]
fn rebuild_verifies_the_replacement_network_before_stopping_the_original() -> Result<()> {
    for provider in ["local", "remote"] {
        for (mode, hang, message) in [
            ("host", false, "reports network mode host"),
            ("none", false, "reports network mode none"),
            (
                "custom-project-network",
                false,
                "reports network mode other network",
            ),
            (" ", false, "reports network mode other network"),
            ("pasta", true, "did not report a verifiable network mode"),
            // Contradictory duplicates in either order: no last value wins.
            (
                r#"host","NetworkMode":"bridge"#,
                false,
                "did not report a verifiable network mode",
            ),
            (
                r#"bridge","NetworkMode":"host"#,
                false,
                "did not report a verifiable network mode",
            ),
        ] {
            let f = rebuild_fixture(&json!({"appPort":[8080]}))?;
            let created = f
                .command(provider)
                .env("NETWORK_MODE", "pasta")
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                created.status.success(),
                "{}",
                String::from_utf8_lossy(&created.stderr)
            );
            write_config(&f, &json!({"appPort":[8081]}))?;
            fs::write(f.0.join("operations"), "")?;
            let mut rebuild = f.command(provider);
            rebuild
                .env("NETWORK_MODE", mode)
                .args(["rebuild", "demo", "--provider", provider]);
            if hang {
                rebuild
                    .env("NETWORK_HANG", "1")
                    .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1");
            }
            let output = rebuild.output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            assert!(stderr.contains(message), "{mode:?}: {stderr}");
            assert!(stderr.contains("restored original"), "{stderr}");
            assert!(!stderr.contains("already in use"), "{stderr}");
            let operations = lines(&f.0.join("operations"))?;
            assert!(
                !command_names(&operations)
                    .iter()
                    .any(|op| matches!(*op, "stop" | "start" | "rename")),
                "{operations:?}"
            );
            let original = f.0.join(format!("containers/{:064x}", 1));
            assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
            assert!(!f.0.join(format!("containers/{:064x}", 2)).exists());
            // The lock was released and the journal cleared.
            let status = f
                .command(provider)
                .args(["status", "demo", "--provider", provider])
                .output()?;
            ensure!(
                status.status.success(),
                "{}",
                String::from_utf8_lossy(&status.stderr)
            );
        }
    }
    Ok(())
}

#[test]
fn create_and_start_failures_add_state_specific_advice() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let created = up(&f, provider).env("CREATE_EXIT", "125").output()?;
        assert!(!created.status.success());
        let stderr = String::from_utf8(created.stderr)?;
        assert!(stderr.contains("if one is already in use there, free it and run sshpod up"));
        let started = up(&f, provider).env("START_FAIL", "1").output()?;
        assert!(!started.status.success());
        let stderr = String::from_utf8(started.stderr)?;
        assert!(stderr.contains("keeps the appPort mappings it was created with"));
        assert!(stderr.contains("Changing a mapping requires sshpod rebuild"));
        // A retained container keeps its mappings, so a retry only starts it.
        let retried = up(&f, provider).output()?;
        ensure!(
            retried.status.success(),
            "{}",
            String::from_utf8_lossy(&retried.stderr)
        );
        let plain = fixture(&json!({}))?;
        let output = plain
            .command(provider)
            .env("CREATE_EXIT", "125")
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!String::from_utf8(output.stderr)?.contains("appPort"));
        assert!(!plain.0.join("engine-queries").exists());
    }
    Ok(())
}

#[test]
fn status_observes_bindings_separately_from_other_runtime_fields() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let output = up(&f, provider).output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let status = |envs: &[(&str, &str)]| -> Result<Value> {
            let mut command = f.command(provider);
            command
                .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
                .env("PORTS_RESULT", BINDINGS)
                .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
                .args(["status", "demo", "--provider", provider, "--output", "json"]);
            for (key, value) in envs {
                command.env(key, value);
            }
            let output = command.output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(serde_json::from_slice(&output.stdout)?)
        };
        let observed = status(&[])?;
        assert_eq!(
            observed.get("requested_ports"),
            Some(&json!(["127.0.0.1:8080:8080/tcp"]))
        );
        let published = observed.get("published_ports").context("field")?;
        assert_eq!(
            published.get(0),
            Some(&json!({
                "host_ip":"127.0.0.1","host_port":8080,"container_port":8080,
                "protocol":"tcp","scope":"loopback"
            }))
        );
        assert_eq!(
            status(&[("PORTS_RESULT", "{}")])?.get("published_ports"),
            Some(&json!([]))
        );
        for failure in [
            [("PORTS_EXIT", "125")],
            [("PORTS_HANG", "1")],
            [("PORTS_OVERSIZE", "1")],
            [("PORTS_RESULT", "null")],
            // The container stopped after the ownership inspection.
            [("PORTS_RUNNING", "false")],
            [(
                "PORTS_RESULT",
                r#"{"80/tcp":[{"HostIp":"0.0.0.0","HostPort":"80"}],"80/tcp":[]}"#,
            )],
            [(
                "PORTS_RESULT",
                r#"{"80/tcp":[{"HostIp":"bad","HostPort":"1"}]}"#,
            )],
            // Positional fields are not an observation.
            [("PORTS_RAW", "[true,{}]")],
        ] {
            let document = status(&failure)?;
            assert_eq!(
                document.get("published_ports"),
                Some(&Value::Null),
                "{failure:?}"
            );
            assert_eq!(document.get("network_mode"), Some(&json!("pasta")));
            assert_eq!(
                document.get("requested_ports"),
                Some(&json!(["127.0.0.1:8080:8080/tcp"]))
            );
        }
        fs::write(f.0.join("port-inspections"), "")?;
        fs::write(f.0.join("state"), "exited")?;
        assert_eq!(status(&[])?.get("published_ports"), Some(&Value::Null));
        assert_eq!(lines(&f.0.join("port-inspections"))?, [] as [&str; 0]);
        let text = f
            .command(provider)
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
            .args(["status", "demo", "--provider", provider])
            .output()?;
        let text = String::from_utf8(text.stdout)?;
        assert!(
            text.contains("Requested ports: 127.0.0.1:8080:8080/tcp"),
            "{text}"
        );
        assert!(text.contains("Published ports: unavailable"), "{text}");
    }
    Ok(())
}

#[test]
fn check_reports_requested_mappings_and_the_locality_requirement() -> Result<()> {
    let f = fixture(&json!({"appPort":[8080, "9000:90"]}))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check"])
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    ensure!(output.status.success(), "{text}");
    for expected in [
        "Publishes on the provider's loopback: appPort 127.0.0.1:8080:8080/tcp",
        "Publishes on the provider's loopback: appPort 127.0.0.1:9000:90/tcp",
        "Needs provider: Podman engine local to the provider (appPort publishing)",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("Requires approval"), "{text}");
    write_config(&f, &json!({"appPort":["80", "0.0.0.0:81:81"]}))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check"])
        .output()?;
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("Unsupported: /appPort/0 \"80\""), "{text}");
    assert!(text.contains("Unsupported: /appPort/1"), "{text}");
    Ok(())
}
