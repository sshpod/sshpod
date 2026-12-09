//! Verify session environment precedence and diagnostics without Podman.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, script};

#[test]
fn applies_literal_session_overrides_without_saving_them() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.0.join("local.env");
    fs::write(&file, "# local settings\nMODE=file\nEXTRA=dollar $HOME\n")?;
    // Model a host utility that accepts only a single variable name.
    script(
        &f.0.join("printenv"),
        "#!/bin/sh\nexec /usr/bin/printenv \"$1\"\n",
    )?;
    let podman = f.0.join("custom podman");
    let fixture = fs::read_to_string(&podman)?;
    let remote_check = fixture.replace(
        r#"&& [ "$6" = 'MODE=hi there' ] && [ "$7" = "$CID" ] || exit 93
 shift 7
 exec "$@""#,
        r#"|| exit 93
 shift 4
 while [ "$1" = --env ]; do export "$2"; shift 2; done
 [ "$1" = "$CID" ] || exit 93
 shift
 exec "$@""#,
    );
    ensure!(remote_check != fixture, "session fixture changed");
    script(&podman, &remote_check)?;
    let settings = f.0.join("sshpod/config.yaml");
    let before = fs::read(&settings)?;
    for provider in ["local", "remote"] {
        let output = f
            .command(provider)
            .env("CLIENT_ONLY", "client")
            .args(["exec", "demo", "--provider", provider, "--env-file"])
            .arg(&file)
            .args([
                "--env",
                "MODE=override",
                "--env",
                "CLIENT_ONLY",
                "--",
                "/bin/sh",
                "-c",
                r#"set -u; printf '%s\n' "$MODE" "$EXTRA" "$CLIENT_ONLY""#,
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"override\ndollar $HOME\nclient\n");
    }
    fs::write(&file, "invalid-secret-value")?;
    let bad = f
        .command("local")
        .args(["exec", "demo", "--provider", "local", "--env-file"])
        .arg(&file)
        .args(["--", "true"])
        .output()?;
    assert!(!bad.status.success());
    let stderr = String::from_utf8(bad.stderr)?;
    assert!(stderr.contains("line 1"));
    assert!(!stderr.contains("invalid-secret-value"));
    assert_eq!(fs::read(&settings)?, before);
    Ok(())
}
