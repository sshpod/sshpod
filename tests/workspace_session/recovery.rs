//! End-to-end recovery and locking checks using disposable CLI fixtures.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, ID, script};

#[test]
fn status_prints_the_recovery_command_for_the_pending_operation() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    let hook = "        pendingHook: postStart\n";
    let rebuild = format!(
        "        rebuild:\n          token: '0123456789abcdef0123456789abcdef'\n          original: '{ID}'\n          wasRunning: true\n          committed: false\n"
    );

    for (metadata, command) in [
        (String::new(), None),
        (hook.to_owned(), Some("sshpod up demo --provider remote")),
        (
            format!("{hook}{rebuild}"),
            Some("sshpod rebuild demo --provider remote"),
        ),
    ] {
        fs::write(&settings, format!("{original}{metadata}"))?;
        let output = f
            .command("remote")
            .args(["status", "demo", "--provider", "remote"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout)?;
        let setup = stdout.lines().find(|line| line.starts_with("Setup: "));
        match (setup, command) {
            (None, None) => {}
            (Some(setup), Some(command)) => assert!(setup.contains(command), "{setup}"),
            (setup, command) => anyhow::bail!("expected {command:?}, got {setup:?}"),
        }
    }

    let interrupted = fs::read(&settings)?;
    for action in ["up", "down", "delete"] {
        let output = f
            .command("remote")
            .args([action, "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success(), "{action} bypassed recovery");
        assert!(
            String::from_utf8(output.stderr)?.contains("sshpod rebuild demo --provider remote")
        );
        assert_eq!(
            fs::read(&settings)?,
            interrupted,
            "{action} changed the journal"
        );
    }
    Ok(())
}

#[test]
fn provider_mutation_retries_after_the_lifecycle_lock_is_released() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read(&settings)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(f.0.join("sshpod/config.lock"))?;
    lock.try_lock()?;
    let args = ["provider", "add", "spare", "--type", "local"];
    let blocked = f.command("local").args(args).output()?;
    assert!(!blocked.status.success());
    assert!(String::from_utf8(blocked.stderr)?.contains("holds the configuration lock"));
    assert_eq!(fs::read(&settings)?, original);

    drop(lock);
    let retry = f.command("local").args(args).output()?;
    ensure!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    let listing = f.command("local").args(["provider", "list"]).output()?;
    assert!(listing.status.success());
    assert!(
        String::from_utf8(listing.stdout)?
            .lines()
            .any(|line| line.split_whitespace().next() == Some("spare"))
    );
    Ok(())
}

#[test]
fn rebuild_recovery_removes_the_container_selected_by_the_commit_point() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    let operations = f.0.join("recovery-operations");
    let replacement = "b".repeat(64);
    let token = "0123456789abcdef0123456789abcdef";
    script(
        &f.0.join("custom podman"),
        r#"#!/bin/sh
set -eu
case "$1 ${2-}" in
'container inspect')
    case "$5" in
        sshpod-demo-local) id=$REPLACEMENT; state=running; token=$TOKEN;;
        "sshpod-previous-$CID") id=$CID; state=exited; token=;;
        "sshpod-staging-$CID") exit 125;;
        *) exit 98;;
    esac
    printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"local","sshpod.rebuild":"%s"}}}]' "$id" "$state" "$token";;
'container exists') exit 1;;
'rm --force') [ "$3" = -- ]; printf 'rm %s\n' "$4" >> "$OPERATIONS";;
'rename --') printf 'rename %s %s\n' "$3" "$4" >> "$OPERATIONS";;
*) exit 99;;
esac
"#,
    )?;

    for committed in [false, true] {
        let with_journal = original.replacen(
            "      remote:\n",
            &format!(
                "        rebuild:\n          token: '{token}'\n          original: '{ID}'\n          wasRunning: false\n          replacement: '{replacement}'\n          committed: {committed}\n      remote:\n"
            ),
            1,
        );
        fs::write(&settings, with_journal)?;
        fs::write(&operations, "")?;
        let result = f
            .command("local")
            .env("OPERATIONS", &operations)
            .env("REPLACEMENT", &replacement)
            .env("TOKEN", token)
            .args(["rebuild", "demo", "--provider", "local"])
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let expected = if committed {
            format!("rm {ID}\n")
        } else {
            format!("rm {replacement}\nrename {ID} sshpod-demo-local\n")
        };
        assert_eq!(fs::read_to_string(&operations)?, expected);
        assert!(!fs::read_to_string(&settings)?.contains("rebuild:"));
    }
    Ok(())
}
