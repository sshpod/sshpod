//! Verify session environment precedence and diagnostics without Podman.

use crate::Patch as _;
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
    let remote_check = fixture.patch(
        r#" case "$TARGET:$5" in
 local:--env-file) [ "$(cat "$6")" = 'MODE=hi there' ];;
 remote:--env) [ "$6" = 'MODE=hi there' ];;
 *) false;;
 esac || exit 93
 [ "$7" = "$CID" ] || exit 93
 shift 7
 exec "$@""#,
        r#" printf '%s\n' "$@" > "$HOME/session-args-$TARGET"
 shift 4
 while :; do
  case "$1" in
  --env) export "$2";;
  --env-file) while IFS= read -r line; do export "$line"; done < "$2";;
  *) break;;
  esac
  shift 2
 done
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
        let args = fs::read_to_string(f.0.join(format!("session-args-{provider}")))?;
        // Local sessions read an unlinked descriptor; interactive SSH sessions
        // keep values in arguments (documented residual).
        assert_eq!(args.contains("override"), provider == "remote");
        assert_eq!(args.contains("--env-file\n/dev/fd/"), provider == "local");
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
