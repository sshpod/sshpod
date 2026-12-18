//! Exercise provider inspection through the CLI and the system SSH boundary.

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
        &original.replace(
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
    }));
    Ok(())
}
