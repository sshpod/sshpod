//! Verify SSH host entries and the stdio transport through the CLI.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, script};

#[test]
fn prints_a_host_entry_and_relays_only_to_container_loopback() -> Result<()> {
    let f = Fixture::new()?;
    let snippet = f
        .command("remote")
        .args([
            "ssh-config",
            "demo",
            "--provider",
            "remote",
            "--port",
            "2222",
            "--user",
            "developer",
        ])
        .output()?;
    ensure!(
        snippet.status.success(),
        "{}",
        String::from_utf8_lossy(&snippet.stderr)
    );
    assert_eq!(
        String::from_utf8(snippet.stdout)?,
        "Host demo.remote.sshpod\n  ForwardAgent no\n  User developer\n  ProxyCommand sshpod ssh-proxy demo --provider remote --port 2222\n"
    );
    let enabled = f
        .command("remote")
        .args([
            "ssh-config",
            "demo",
            "--provider",
            "remote",
            "--forward-agent",
        ])
        .output()?;
    assert!(enabled.status.success());
    assert!(String::from_utf8(enabled.stdout)?.contains("  ForwardAgent yes\n"));
    script(&f.0.join("socat"), "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
    let relay = f
        .command("remote")
        .args([
            "ssh-proxy",
            "demo",
            "--provider",
            "remote",
            "--port",
            "2222",
        ])
        .output()?;
    ensure!(
        relay.status.success(),
        "{}",
        String::from_utf8_lossy(&relay.stderr)
    );
    assert_eq!(
        String::from_utf8(relay.stdout)?,
        "STDIO\nTCP:127.0.0.1:2222,connect-timeout=5\n"
    );
    assert!(
        !f.command("remote")
            .args(["ssh-config", "demo", "--provider", "remote", "--port", "0"])
            .output()?
            .status
            .success()
    );
    Ok(())
}

#[test]
fn dotted_target_names_get_distinct_ssh_aliases() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("sshpod/config.yaml"),
        r"
providers:
  c: {type: ssh, host: first}
  b.c: {type: ssh, host: second}
workspaces:
  a.b:
    targets:
      c: {source: /first}
  a:
    targets:
      b.c: {source: /second}
",
    )?;
    let alias = |workspace, provider| -> Result<String> {
        let result = f
            .command("remote")
            .args(["ssh-config", workspace, "--provider", provider])
            .output()?;
        assert!(result.status.success());
        let text = String::from_utf8(result.stdout)?;
        Ok(text.lines().next().unwrap_or_default().to_owned())
    };
    assert_ne!(alias("a.b", "c")?, alias("a", "b.c")?);
    Ok(())
}
