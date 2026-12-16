//! Exercise the production CLI without downloading or trusting fixture releases.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, script};

#[test]
fn companion_and_native_stdio_update_the_same_host_entry() -> Result<()> {
    let fixture = Fixture::new()?;
    for name in ["ssh", "custom podman", "curl"] {
        script(
            &fixture.0.join(name),
            "#!/bin/sh\ntouch \"$HOME/companion-accessed-provider\"\nexit 90\n",
        )?;
    }
    let host = fixture.0.join("managed-config");
    let config = || {
        let mut command = fixture.command("remote");
        command.args(["ssh-config", "demo", "--provider", "remote"]);
        command
    };
    let output = config().args(["--sshpod-agent", "--stdout"]).output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snippet = String::from_utf8(output.stdout)?;
    assert!(snippet.starts_with("Host demo.remote.sshpod\n"));
    assert!(snippet.ends_with(" ssh-proxy demo --provider remote --sshpod-agent\n"));
    for transport in ["--stdio", "--sshpod-agent", "--stdio"] {
        let output = config().arg(transport).arg("--file").arg(&host).output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = fs::read_to_string(&host)?;
        assert_eq!(text.matches("Host demo.remote.sshpod\n").count(), 1);
        assert!(text.contains(&format!(" ssh-proxy demo --provider remote {transport}\n")));
    }
    assert!(!fixture.0.join("companion-accessed-provider").exists());
    Ok(())
}

#[test]
fn companion_refuses_a_security_key_before_authorization_or_banner_check() -> Result<()> {
    let fixture = Fixture::new()?;
    let key = fixture.0.join("sk.pub");
    fs::write(
        &key,
        "sk-ssh-ed25519@openssh.com AAAAAAAAAAAAAAAA fixture\n",
    )?;
    let directory = fixture.0.join(".ssh");
    fs::create_dir(&directory)?;
    let authorized = directory.join("authorized_keys");
    let original = "# Existing OpenSSH keys\n";
    fs::write(&authorized, original)?;
    script(
        &fixture.0.join("custom podman"),
        "#!/bin/sh\ntouch \"$HOME/companion-accessed-provider\"\nexit 90\n",
    )?;
    let output = fixture
        .command("local")
        .args([
            "ssh-config",
            "demo",
            "--provider",
            "local",
            "--sshpod-agent",
            "--check",
            "--stdout",
            "--authorize-key",
        ])
        .arg(key)
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("sshpod-agent supports Ed25519, RSA, and NIST ECDSA"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(authorized)?, original);
    assert!(!fixture.0.join("companion-accessed-provider").exists());
    Ok(())
}

#[test]
fn companion_refuses_an_oversized_key_line_without_modifying_authorized_keys() -> Result<()> {
    let fixture = Fixture::new()?;
    let key = fixture.0.join("oversized.pub");
    let prefix = "ssh-ed25519 AAAAAAAAAAAAAAAA ";
    let line = format!("{prefix}{}\n", "x".repeat(8193 - prefix.len()));
    assert_eq!(line.trim_end_matches('\n').len(), 8193);
    fs::write(&key, line)?;
    let directory = fixture.0.join(".ssh");
    fs::create_dir(&directory)?;
    let authorized = directory.join("authorized_keys");
    let original = "ssh-ed25519 AAAAAAAAAAAAAAAA working\n";
    fs::write(&authorized, original)?;
    script(
        &fixture.0.join("custom podman"),
        "#!/bin/sh\ntouch \"$HOME/companion-accessed-provider\"\nexit 90\n",
    )?;
    let output = fixture
        .command("local")
        .args([
            "ssh-config",
            "demo",
            "--provider",
            "local",
            "--sshpod-agent",
            "--check",
            "--stdout",
            "--authorize-key",
        ])
        .arg(key)
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("public key line exceeds sshpod-agent's 8 KiB limit"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(authorized)?, original);
    assert!(!fixture.0.join("companion-accessed-provider").exists());
    Ok(())
}

#[test]
fn production_proxy_rejects_a_modified_local_release_manifest() -> Result<()> {
    let fixture = Fixture::new()?;
    let path = fixture.0.join("sshpod/config.yaml");
    let settings = fs::read_to_string(&path)?;
    let assets = fixture.0.join("releases");
    fs::create_dir(&assets)?;
    fs::write(
        assets.join("SHA256SUMS"),
        "fixture with a different digest\n",
    )?;
    fs::write(
        path,
        format!(
            "sshpodAgent:\n  releaseDir: '{}'\n{settings}",
            assets.display()
        ),
    )?;
    let podman = fixture.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?.replacen(
        "#!/bin/sh\n",
        "#!/bin/sh\nif [ \"$1\" = exec ] && [ \"$2\" = \"$CID\" ] && [ \"$3\" = uname ]; then printf 'x86_64\\n'; exit; fi\n",
        1,
    );
    script(&podman, &shim)?;
    script(
        &fixture.0.join("curl"),
        "#!/bin/sh\ntouch \"$HOME/unexpected-curl\"\nexit 90\n",
    )?;
    let output = fixture
        .command("local")
        .env("XDG_CACHE_HOME", fixture.0.join("cache"))
        .args(["ssh-proxy", "demo", "--provider", "local", "--sshpod-agent"])
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains("SHA256SUMS pin mismatch"), "{error}");
    assert!(!fixture.0.join("unexpected-curl").exists());
    assert!(!fixture.0.join("relay-executions").exists());
    Ok(())
}
