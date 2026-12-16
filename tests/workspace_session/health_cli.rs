//! Check the production CLI's opt-in and verified-release boundaries.

use std::fs;

use anyhow::{Result, ensure};
use serde_json::Value;

use super::{Fixture, script};

#[test]
fn status_health_is_opt_in_and_does_not_stage_when_stopped_or_missing() -> Result<()> {
    let f = Fixture::new()?;
    let podman = f.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?.replacen(
        "#!/bin/sh\n",
        "#!/bin/sh\nif [ \"$1\" = exec ]; then touch \"$HOME/companion-exec\"; exit 99; fi\n",
        1,
    );
    script(&podman, &shim)?;
    for provider in ["local", "remote"] {
        for (state, health) in [("running", false), ("exited", true), ("missing", true)] {
            let mut command = f.command(provider);
            command.env("STATE", state).args([
                "status",
                "demo",
                "--provider",
                provider,
                "--output",
                "json",
            ]);
            if health {
                command.arg("--health");
            }
            let result = command.output()?;
            ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let document: Value = serde_json::from_slice(&result.stdout)?;
            if health {
                assert_eq!(document.get("workspace_health"), Some(&Value::Null));
            } else {
                assert!(document.get("workspace_health").is_none());
            }
        }
    }
    assert!(!f.0.join("companion-exec").exists());
    Ok(())
}

#[test]
fn monitor_uses_the_configured_mirror_and_verifies_its_manifest() -> Result<()> {
    let f = Fixture::new()?;
    let releases = f.0.join("releases");
    fs::create_dir(&releases)?;
    fs::write(releases.join("SHA256SUMS"), "tampered release\n")?;
    let path = f.0.join("sshpod/config.yaml");
    let config = fs::read_to_string(&path)?;
    fs::write(
        path,
        format!(
            "sshpodAgent:\n  releaseDir: '{}'\n{config}",
            releases.display()
        ),
    )?;
    let podman = f.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?.replacen(
        "#!/bin/sh\n",
        "#!/bin/sh\nif [ \"$1\" = exec ] && [ \"$2\" = \"$CID\" ] && [ \"$3\" = uname ]; then printf 'x86_64\\n'; exit; fi\n",
        1,
    );
    script(&podman, &shim)?;
    script(
        &f.0.join("curl"),
        "#!/bin/sh\ntouch \"$HOME/unexpected-curl\"\nexit 90\n",
    )?;
    let output = f
        .command("local")
        .env("XDG_CACHE_HOME", f.0.join("cache"))
        .args([
            "monitor",
            "demo",
            "--provider",
            "local",
            "--once",
            "--output",
            "json",
        ])
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains("SHA256SUMS pin mismatch"), "{error}");
    assert!(!f.0.join("unexpected-curl").exists());
    assert!(!f.0.join("relay-executions").exists());
    Ok(())
}
