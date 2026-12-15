//! What `status` and `up` report about requested and observed ports.

use std::process::{Command, Stdio};

use super::*;

const EXPOSED: &str =
    r#"{"8080/tcp":[{"HostIp":"0.0.0.0","HostPort":"8080"},{"HostIp":"::","HostPort":"8080"}]}"#;

fn status_json(f: &Fixture, provider: &str, envs: &[(&str, &str)]) -> Result<Value> {
    let output = f
        .command(provider)
        .env("RUNTIME_RESULT", r#"{"NetworkMode":"pasta"}"#)
        .envs(envs.iter().copied())
        .current_dir(f.0.join("project"))
        .args(["status", "demo", "--provider", provider, "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn wildcard_and_ipv6_bindings_are_reported_as_wildcard_warnings() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"appPort":[8080]}))?;
        let output = up(&f, provider).env("PORTS_RESULT", EXPOSED).output()?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{stderr}");
        for shown in ["0.0.0.0:8080->8080/tcp", "[::]:8080->8080/tcp"] {
            let line = format!("Published on provider {provider:?}: {shown}");
            assert!(
                stderr
                    .lines()
                    .any(|row| row.contains(" warn ") && row.contains(&line)),
                "{stderr}"
            );
        }
        let status = status_json(&f, provider, &[("PORTS_RESULT", EXPOSED)])?;
        let published = status
            .get("published_ports")
            .and_then(Value::as_array)
            .context("published ports")?;
        let observed: Vec<_> = published
            .iter()
            .map(|binding| (binding.get("host_ip"), binding.get("scope")))
            .collect();
        assert_eq!(
            observed,
            [
                (Some(&json!("0.0.0.0")), Some(&json!("wildcard"))),
                (Some(&json!("::")), Some(&json!("wildcard"))),
            ]
        );
    }
    Ok(())
}

#[test]
fn status_reads_a_checkout_without_a_container_in_fixed_round_trips() -> Result<()> {
    let f = fixture(&json!({"appPort":[8080]}))?;
    let ssh = f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?;
    let logged = shim.replacen(
        "exec /bin/sh -c \"$6\"",
        "printf '%s\\n' \"$(printf '%s' \"$6\" | tr '\\n' ' ' | cut -c 1-160)\" >> \"$HOME/ssh-calls\"\nexec /bin/sh -c \"$6\"",
        1,
    );
    ensure!(logged != shim, "unexpected SSH shim");
    script(&ssh, &logged)?;
    let status = status_json(&f, "remote", &[])?;
    assert_eq!(status.get("state"), Some(&json!("not-created")));
    assert_eq!(
        status.get("requested_ports"),
        Some(&json!(["127.0.0.1:8080:8080/tcp"]))
    );
    // Four resolve the container under its hashed and legacy names; four
    // read the checkout: three discovery probes and the configuration.
    let calls = lines(&f.0.join("ssh-calls"))?;
    assert_eq!(calls.len(), 8, "{calls:#?}");
    let checkout = calls
        .iter()
        .filter(|call| call.starts_with("/bin/sh "))
        .count();
    assert_eq!(checkout, 4, "{calls:#?}");
    Ok(())
}

#[test]
fn status_never_prompts_for_an_ambiguous_configuration() -> Result<()> {
    let f = fixture(&json!({}))?;
    fs::remove_file(f.0.join("project/.devcontainer.json"))?;
    for name in ["go", "rust"] {
        let directory = f.0.join(format!("project/.devcontainer/{name}"));
        fs::create_dir_all(&directory)?;
        fs::write(
            directory.join("devcontainer.json"),
            serde_json::to_vec(&json!({"image":"base","appPort":[8080]}))?,
        )?;
    }
    // The wrapper fails unless its stdin is a terminal, which is what would
    // let a configuration prompt wait for input.
    let wrapper = f.0.join("status-in-terminal");
    script(
        &wrapper,
        "#!/bin/sh\n[ -t 0 ] || exit 90\nexec \"$SSHPOD_BIN\" status demo --provider local --output json > \"$HOME/status.json\"\n",
    )?;
    let template = f.command("local");
    let mut terminal = Command::new(crate::provider_fixture::host_tool("script")?);
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => terminal.env(key, value),
            None => terminal.env_remove(key),
        };
    }
    if cfg!(target_os = "macos") {
        terminal.args(["-q", "/dev/null"]).arg(&wrapper);
    } else {
        terminal
            .args(["-q", "-e", "-c"])
            .arg(&wrapper)
            .arg("/dev/null");
    }
    let output = terminal
        .env("SHELL", "/bin/sh")
        .env("SSHPOD_BIN", env!("CARGO_BIN_EXE_sshpod"))
        .stdin(Stdio::null())
        .output()?;
    let shown = String::from_utf8_lossy(&output.stdout);
    ensure!(output.status.success(), "{shown}");
    assert!(!shown.contains("Select configuration"), "{shown}");
    let status: Value = serde_json::from_slice(&fs::read(f.0.join("status.json"))?)?;
    assert_eq!(status.get("state"), Some(&json!("not-created")));
    assert_eq!(status.get("requested_ports"), Some(&Value::Null));
    Ok(())
}

#[test]
fn compose_reports_no_requested_or_observed_ports() -> Result<()> {
    let f = crate::compose::fixture()?;
    let podman = f.0.join("custom podman");
    let original = fs::read_to_string(&podman)?;
    let observed = original.replacen(
        "#!/bin/sh\n",
        "#!/bin/sh\ncase \"$*\" in *NetworkSettings.Ports*)\n    echo ports >> \"$HOME/port-inspections\"\n    printf '{\"Running\":true,\"Ports\":{\"80/tcp\":[{\"HostIp\":\"127.0.0.1\",\"HostPort\":\"8080\"}]}}'\n    exit 0 ;;\nesac\n",
        1,
    );
    ensure!(observed != original, "unexpected Compose fixture");
    script(&podman, &observed)?;
    // Before the first `up` nothing records the target as Compose.
    let before = status_json(&f, "local", &[])?;
    assert_eq!(before.get("requested_ports"), Some(&Value::Null));
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after = status_json(&f, "local", &[])?;
    assert_eq!(after.get("state"), Some(&json!("running")));
    assert_eq!(after.get("requested_ports"), Some(&Value::Null));
    assert_eq!(after.get("published_ports"), Some(&Value::Null));
    assert!(!f.0.join("port-inspections").exists());
    Ok(())
}
