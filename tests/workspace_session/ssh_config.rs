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
    let supplied = std::path::PathBuf::from(env!("CARGO_BIN_EXE_sshpod"));
    let canonical = fs::canonicalize(&supplied)?;
    let snippet = String::from_utf8(snippet.stdout)?;
    assert!(snippet.contains("  ServerAliveInterval 15\n  ServerAliveCountMax 3\n"));
    assert!(snippet.starts_with("Host demo.remote.sshpod\n  ForwardAgent no\n  User developer\n"));
    assert!(
        [supplied, canonical].iter().any(|executable| {
            let path = executable
                .display()
                .to_string()
                .replace('%', "%%")
                .replace('\'', "'\\''");
            snippet.contains(&format!(
                "  ProxyCommand '{path}' ssh-proxy demo --provider remote --port 2222\n"
            ))
        }),
        "{snippet}"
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

#[test]
fn checks_the_relay_for_an_ssh_banner_before_printing_the_entry() -> Result<()> {
    let f = Fixture::new()?;
    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?.replace(
        "#!/bin/sh\n",
        "#!/bin/sh\n[ \"$1\" = -o ] && [ \"$2\" = BatchMode=yes ] || exit 98\nwhile [ \"$1\" = -o ]; do shift 2; done\n",
    );
    script(&ssh, &fixture)?;
    let probe = || {
        f.command("remote")
            .args([
                "ssh-config",
                "demo",
                "--provider",
                "remote",
                "--port",
                "2222",
                "--check",
            ])
            .output()
    };
    script(&f.0.join("socat"), "#!/bin/sh\nprintf 'not-ssh\\n'\n")?;
    let failed = probe()?;
    assert!(!failed.status.success());
    assert_eq!(failed.stdout, [] as [u8; 0]);
    assert!(String::from_utf8(failed.stderr)?.contains("SSH identification line"));
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    let verified = probe()?;
    ensure!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert!(String::from_utf8(verified.stdout)?.contains("Host demo.remote.sshpod"));
    Ok(())
}
