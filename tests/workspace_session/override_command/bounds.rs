//! Bounded Podman calls, checkpoint failures, and attach paths with
//! `overrideCommand: false`.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::json;

use super::{LIFECYCLE, failure, fixture, lines, pending_hook, run, success};
use crate::Fixture;

pub(super) const SHORT: (&str, &str) = ("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1");

fn attach(f: &Fixture, provider: &str, environment: &[(&str, &str)]) -> Result<Output> {
    Ok(f.command(provider)
        .env("SHELL", "/bin/sh")
        .envs(environment.iter().copied())
        .args(["ssh", "demo", "--provider", provider, "--start"])
        .stdin(Stdio::null())
        .output()?)
}

/// Run a command that must fail within its bound, well before the fixture's
/// 30-second hang ends.
pub(super) fn bounded(command: impl FnOnce() -> Result<Output>) -> Result<String> {
    let started = Instant::now();
    let output = command()?;
    assert!(started.elapsed() < Duration::from_secs(20));
    failure(&output)
}

#[test]
fn a_hung_start_fails_within_its_bound_and_keeps_the_checkpoint() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false,"onCreateCommand":"echo create >> hooks"}),
        )?;
        let error = bounded(|| run(&f, provider, "up", &[SHORT, ("START_HANG", "1")]))?;
        assert!(error.contains("did not finish in time"), "{error}");
        assert!(error.contains("startup outcome is unknown"), "{error}");
        assert_eq!(lines(&f.0.join("starts"))?, 1);
        assert!(!f.0.join("hooks").exists());
        assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));
    }
    Ok(())
}

#[test]
fn a_hung_ownership_inspection_fails_within_its_bound() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false,"initializeCommand":"echo initialize >> ../trace",
                "postStartCommand":"echo start >> hooks"}),
        )?;
        success(&run(&f, provider, "up", &[])?)?;
        let hang = [SHORT, ("INSPECT_HANG", "1")];
        for error in [
            bounded(|| run(&f, provider, "up", &hang))?,
            bounded(|| attach(&f, provider, &hang))?,
        ] {
            assert!(
                error.contains(&format!(
                    "podman container inspect on provider \"{provider}\" did not finish within 2 seconds"
                )),
                "{error}"
            );
        }
        assert_eq!(fs::read_to_string(f.0.join("trace"))?, "initialize\n");
        assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "start\n");
        assert_eq!(lines(&f.0.join("starts"))?, 1);
        assert_eq!(pending_hook(&f)?, None);
    }
    Ok(())
}

#[test]
fn failed_ownership_queries_never_show_podman_diagnostics() -> Result<()> {
    for provider in ["local", "remote"] {
        // A failed inspection, then a failed existence check after an
        // inspection that may mean absence.
        for (setting, operation) in [
            (("OWNERSHIP_EXIT", "3"), "podman container inspect"),
            (("CONTAINER_EXISTS_EXIT", "3"), "podman container exists"),
        ] {
            let f = fixture(
                LIFECYCLE,
                &json!({"image":"alpine","overrideCommand":false}),
            )?;
            let error = failure(&run(&f, provider, "up", &[setting])?)?;
            assert!(
                error.contains(&format!(
                    "{operation} failed on provider \"{provider}\" (exit status: 3)"
                )),
                "{error}"
            );
            let log = success(&run(&f, provider, "logs", &[])?)?;
            assert!(log.contains("Startup failed"), "{log}");
            for text in [&error, &log] {
                for diagnostic in ["ownership-sentinel", "exists-sentinel", "\u{1b}"] {
                    assert!(
                        !text.contains(diagnostic),
                        "{provider} {setting:?}: {text:?}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn a_malformed_ownership_inspection_never_shows_its_text() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false}),
        )?;
        success(&run(&f, provider, "up", &[])?)?;
        // A parser's type error would quote the string value.
        let malformed = r#"[{"Id":"inspect-sentinel","State":"inspect-sentinel"}]"#;
        let error = failure(&run(
            &f,
            provider,
            "up",
            &[("OWNERSHIP_OUTPUT", malformed)],
        )?)?;
        assert!(
            error.contains(&format!(
                "podman container inspect returned invalid output on provider \"{provider}\""
            )),
            "{error}"
        );
        let log = success(&run(&f, provider, "logs", &[])?)?;
        for text in [&error, &log] {
            assert!(!text.contains("inspect-sentinel"), "{provider}: {text:?}");
        }
    }
    Ok(())
}

#[test]
fn a_malformed_ownership_status_is_never_echoed() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false}),
    )?;
    success(&run(&f, "local", "up", &[])?)?;
    // The fixture prints the state into a JSON string, so this is an escape.
    fs::write(f.0.join("state"), "weird\\u001b[2J")?;
    let error = failure(&run(&f, "local", "up", &[])?)?;
    assert!(
        error.contains("Podman returned an invalid state for container"),
        "{error}"
    );
    assert!(
        !error.contains("weird") && !error.contains('\u{1b}'),
        "{error:?}"
    );
    Ok(())
}

#[test]
fn a_failed_checkpoint_write_keeps_its_error_when_inspection_fails() -> Result<()> {
    let user = Command::new("id").arg("-u").output()?;
    if String::from_utf8_lossy(&user.stdout).trim() == "0" {
        eprintln!("skipping: directory permissions do not restrict root");
        return Ok(());
    }
    // The hook succeeds, but the checkpoint after it cannot be written, and
    // the state probe that would explain a death fails too.
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"alpine","overrideCommand":false,
            "onCreateCommand":"chmod 500 \"$HOME/sshpod\" && touch \"$HOME/inspect-fails\""}),
    )?;
    let output = run(&f, "local", "up", &[]);
    fs::set_permissions(f.0.join("sshpod"), fs::Permissions::from_mode(0o700))?;
    let error = failure(&output?)?;
    // The state probe after the failed checkpoint was reached and failed.
    assert!(f.0.join("inspect-failed").exists());
    assert!(
        error.contains("create private temporary configuration"),
        "{error}"
    );
    assert!(!error.contains("state of container"), "{error}");
    assert!(!error.contains("probe-sentinel"), "{error}");
    assert!(!error.contains("onCreateCommand failed"), "{error}");
    assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));
    Ok(())
}

#[test]
fn ssh_start_confirms_a_stopped_container_and_skips_a_ready_one() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({"image":"alpine","overrideCommand":false,
                "initializeCommand":"echo initialize >> ../trace",
                "onCreateCommand":"test -f \"$HOME/ready\" && echo create >> hooks"}),
        )?;
        failure(&run(&f, provider, "up", &[])?)?;
        success(&run(&f, provider, "down", &[])?)?;
        assert_eq!(pending_hook(&f)?.as_deref(), Some("onCreate"));
        fs::write(f.0.join("ready"), "")?;

        // A stopped container with pending hooks starts through liveness
        // confirmation before its hooks resume.
        success(&attach(&f, provider, &[])?)?;
        assert_eq!(
            fs::read_to_string(f.0.join("trace"))?,
            "initialize\ninitialize\n"
        );
        assert_eq!(lines(&f.0.join("starts"))?, 2);
        assert_eq!(lines(&f.0.join("probes"))?, 3);
        assert_eq!(fs::read_to_string(f.0.join("hooks"))?, "create\n");
        assert_eq!(pending_hook(&f)?, None);

        // A ready running container needs no startup: its bounded ownership
        // inspection is the running check.
        success(&attach(&f, provider, &[])?)?;
        assert_eq!(
            fs::read_to_string(f.0.join("trace"))?,
            "initialize\ninitialize\n"
        );
        assert_eq!(lines(&f.0.join("starts"))?, 2);
        assert_eq!(lines(&f.0.join("probes"))?, 3);
    }
    Ok(())
}
