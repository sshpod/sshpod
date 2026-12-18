//! Exercise provider inspection through the CLI and the system SSH boundary.

use crate::Patch as _;
use std::fs;

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{Fixture, script};

#[test]
fn provider_show_projects_ssh_configuration_and_only_the_targets_on_that_provider() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        format!(
            "defaultProvider: remote\n{original}  elsewhere:\n    targets:\n      local:\n        source: '{}/project'\n",
            f.0.display()
        ),
    )?;
    let ssh = f.0.join("ssh");
    let original = fs::read_to_string(&ssh)?;
    script(
        &ssh,
        &original.patch(
            "#!/bin/sh\n",
            r#"#!/bin/sh
if [ "$1" = -G ]; then
    printf '%s\n' "$@" > "$HOME/ssh-effective-args"
    printf '%s\n' 'hostname vm.example.ts.net' 'user developer' 'port 2222' \
        'proxyjump jump.example.invalid' 'identityfile SHOULD_NOT_APPEAR' \
        'proxycommand SHOULD_NOT_APPEAR' 'ignoredfield SHOULD_NOT_APPEAR'
    exit 0
fi
"#,
        ),
    )?;
    let output = f
        .command("remote")
        .args(["provider", "show", "remote", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    assert!(!stdout.contains("SHOULD_NOT_APPEAR"));
    let report: Value = serde_json::from_str(&stdout)?;
    assert_eq!(
        report.get("ssh_args"),
        Some(&json!(["-i", "identity file"]))
    );
    assert_eq!(
        report.get("effective"),
        Some(&json!({
            "hostname": "vm.example.ts.net",
            "port": 2222,
            "user": "developer",
            "proxy_jump": "jump.example.invalid"
        }))
    );
    assert_eq!(
        report.get("workspaces"),
        Some(&json!([
            {"workspace": "demo", "state":"running", "setup_pending": false}
        ]))
    );
    assert_eq!(report.get("default"), Some(&json!(true)));
    assert_eq!(report.get("forward_agent"), Some(&json!(false)));
    assert_eq!(report.get("restart"), Some(&json!("no")));
    assert_eq!(
        report.get("command").and_then(Value::as_str),
        Some(
            "ssh -i 'identity file' -oConnectTimeout=10 -oServerAliveInterval=15 -oServerAliveCountMax=3 -T -- my-alias"
        )
    );
    assert_eq!(
        fs::read_to_string(f.0.join("ssh-effective-args"))?,
        "-G\n-i\nidentity file\n-oConnectTimeout=10\n-oServerAliveInterval=15\n-oServerAliveCountMax=3\n-T\n--\nmy-alias\n"
    );

    let list = f
        .command("local")
        .args(["provider", "list", "--output", "json"])
        .output()?;
    ensure!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let providers: Vec<Value> = serde_json::from_slice(&list.stdout)?;
    assert!(providers.iter().any(|entry| {
        entry.get("name") == Some(&json!("remote"))
            && entry.get("ssh_args") == Some(&json!(["-i", "identity file"]))
            && entry.get("restart") == Some(&json!("no"))
    }));

    Ok(())
}

#[test]
fn provider_show_reports_the_restart_setting() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let configured = fs::read_to_string(&settings)?;
    let anchor = "  remote:\n    type: ssh\n";
    ensure!(configured.contains(anchor), "{configured}");
    fs::write(
        &settings,
        configured.patch(anchor, &format!("{anchor}    restart: unless-stopped\n")),
    )?;
    let text = f
        .command("remote")
        .args(["provider", "show", "remote"])
        .output()?;
    let text = String::from_utf8(text.stdout)?;
    assert!(text.contains("\nRestart: unless-stopped\n"), "{text}");
    Ok(())
}

#[test]
fn provider_show_probes_availability_once_for_multiple_workspaces() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    fs::write(
        settings,
        format!(
            "{original}  second:\n    targets:\n      remote:\n        source: '{}/project'\n",
            f.0.display()
        ),
    )?;
    let ssh = f.0.join("ssh");
    let original = fs::read_to_string(&ssh)?;
    script(
        &ssh,
        &original.patch(
            "exec /bin/sh",
            r#"
case "$6" in
    *--version*)
        echo checked >> "$HOME/provider-checks"
        if [ "${DISCONNECT:-}" = yes ]; then exit 255; fi
        ;;
    *) echo inspected >> "$HOME/container-lookups" ;;
esac
exec /bin/sh"#,
        ),
    )?;
    let checks = f.0.join("provider-checks");
    let lookups = f.0.join("container-lookups");
    for (disconnect, state) in [("no", "not-created"), ("yes", "unreachable")] {
        fs::write(&checks, "")?;
        fs::write(&lookups, "")?;
        let output = f
            .command("remote")
            .env("STATE", "missing")
            .env("DISCONNECT", disconnect)
            .args(["provider", "show", "remote", "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(
            report.get("workspaces"),
            Some(&json!([
                {"workspace":"demo","state":state,"setup_pending":false},
                {"workspace":"second","state":state,"setup_pending":false}
            ]))
        );
        assert_eq!(fs::read_to_string(&checks)?, "checked\n");
        assert_eq!(
            fs::read_to_string(&lookups)?.is_empty(),
            disconnect == "yes"
        );
    }
    Ok(())
}

// The macOS runner's filesystem rejects non-UTF-8 names before sshpod runs.
#[cfg(target_os = "linux")]
#[test]
fn provider_show_json_handles_a_non_utf8_config_path() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = Fixture::new()?;
    let root = f.0.join(OsStr::from_bytes(b"config-\xff"));
    fs::create_dir_all(root.join("sshpod"))?;
    fs::copy(
        f.0.join("sshpod/config.yaml"),
        root.join("sshpod/config.yaml"),
    )?;
    let output = f
        .command("local")
        .env("XDG_CONFIG_HOME", &root)
        .args(["provider", "show", "local", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        report.get("config"),
        Some(&json!(root.join("sshpod/config.yaml").to_string_lossy()))
    );
    Ok(())
}

#[test]
fn provider_show_keeps_the_cause_when_ssh_cannot_start() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("ssh"),
        &format!("#!{}\n", f.0.join("missing-interpreter").display()),
    )?;
    let output = f
        .command("remote")
        .env("PATH", &f.0)
        .args(["provider", "show", "remote", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report.get("effective"), Some(&Value::Null));
    let error = report
        .get("effective_error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(error.contains("start read SSH client configuration"));
    assert!(error.contains("os error 2"));
    Ok(())
}

#[test]
fn provider_show_drops_effective_fields_it_cannot_print_safely() -> Result<()> {
    let f = Fixture::new()?;
    let ssh = f.0.join("ssh");
    let original = fs::read_to_string(&ssh)?;
    // Control characters, embedded whitespace, an oversized value and ports
    // that are not ports: none of them may reach the terminal or the JSON.
    script(
        &ssh,
        &original.patch(
            "#!/bin/sh\n",
            r#"#!/bin/sh
if [ "$1" = -G ]; then
    printf 'hostname bad\033[2Jname\n'
    printf 'user two words\n'
    printf 'proxyjump %02000d\n' 0
    printf 'port 0\nport 70000\nport x\n'
    exit 0
fi
"#,
        ),
    )?;
    let output = f
        .command("remote")
        .args(["provider", "show", "remote", "--output", "json"])
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        report.get("effective"),
        Some(&json!({"hostname": null, "port": null, "user": null, "proxy_jump": null}))
    );
    let text = f
        .command("remote")
        .args(["provider", "show", "remote"])
        .output()?;
    let text = String::from_utf8(text.stdout)?;
    assert!(
        text.contains(
            "Effective: hostname unavailable, port unavailable, user unavailable, proxyjump none"
        ),
        "{text}"
    );
    assert!(!text.contains('\u{1b}'), "{text}");
    Ok(())
}
