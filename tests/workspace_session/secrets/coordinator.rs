use super::*;

#[test]
fn interruption_during_acquisition_releases_only_owned_resources() -> Result<()> {
    let f = fixture()?;
    let lock = f.0.join("s/.sshpod-secret-v1.lock");
    fs::create_dir(&lock)?;
    check(
        put(&f, "local").env("FAULT", "signal-lock").output()?,
        false,
    )?;
    assert!(lock.is_dir());
    fs::remove_dir(lock)?;
    for fault in ["signal-lock", "signal-init", "signal-stage", "signal-link"] {
        check(put(&f, "local").env("FAULT", fault).output()?, false)?;
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0, "{fault}");
        check(put(&f, "local").output()?, true)?;
        check(remove(&f).output()?, true)?;
    }
    Ok(())
}

#[test]
fn cancellation_before_ready_drains_late_readiness_and_checks_cleanup() -> Result<()> {
    for (signal, retained) in [(true, true), (true, false), (false, false), (false, true)] {
        let f = fixture()?;
        let mut cmd = put(&f, "local");
        cmd.env("FAULT", if retained { "ready-retained" } else { "ready" });
        let start = Instant::now();
        let error = if signal {
            interrupted(&f, &mut cmd)?
        } else {
            check(
                cmd.env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1").output()?,
                false,
            )?
        };
        ensure!(
            start.elapsed() < Duration::from_secs(6),
            "slow cancellation"
        );
        assert!(
            error.contains(if signal { "interrupted" } else { "timed out" }),
            "{error}"
        );
        assert_eq!(error.contains("cleanup incomplete"), retained, "{error}");
        assert_eq!(fs::read_to_string(f.0.join("operations"))?, "put\n");
        let pid = fs::read_to_string(f.0.join("held"))?;
        assert!(
            !Command::new("kill")
                .args(["-0", pid.trim()])
                .output()?
                .status
                .success()
        );
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), usize::from(retained));
        if retained {
            let status = recover(&f, "local", &error)?;
            assert_eq!(status.pointer("/secrets/0/current"), Some(&json!(false)));
        }
        check(put(&f, "local").output()?, true)?;
    }
    Ok(())
}

#[test]
fn unresponsive_coordinator_is_reaped_before_and_after_manifest_submission() -> Result<()> {
    for fault in ["evidence", "ready-stalled"] {
        let f = fixture()?;
        let start = Instant::now();
        let result = put(&f, "local")
            .env("FAULT", fault)
            .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
            .output()?;
        let error = check(result, false)?;
        assert!(start.elapsed() < Duration::from_secs(8));
        assert!(error.contains("timed out"), "{error}");
        assert_eq!(
            error.contains("cleanup incomplete"),
            fault == "ready-stalled",
            "{error}"
        );
        let pid = fs::read_to_string(f.0.join("held"))?;
        assert!(
            !Command::new("kill")
                .args(["-0", pid.trim()])
                .output()?
                .status
                .success()
        );
        assert!(!f.0.join("s/app").is_symlink());
    }
    Ok(())
}

#[test]
fn stalled_final_ack_or_exit_has_bounded_shutdown_and_recoverable_outcome() -> Result<()> {
    for (fault, signal) in [
        ("stalled-ack", true),
        ("stalled-ack", false),
        ("stalled-exit", true),
        ("stalled-error", true),
    ] {
        for removal in [false, true] {
            let f = fixture()?;
            let (mut cmd, expected) = if removal {
                check(put(&f, "local").output()?, true)?;
                let message = if fault == "stalled-error" {
                    "secret cleanup incomplete"
                } else {
                    "removal outcome unconfirmed"
                };
                (remove(&f), message)
            } else {
                (put(&f, "local"), "publication outcome unknown")
            };
            cmd.env("FAULT", fault);
            let start = Instant::now();
            let error = if signal {
                interrupted(&f, &mut cmd)?
            } else {
                check(
                    cmd.env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1").output()?,
                    false,
                )?
            };
            ensure!(start.elapsed() < Duration::from_secs(6), "slow shutdown");
            assert!(error.contains(expected), "{fault} {error}");
            let pid = fs::read_to_string(f.0.join("held"))?;
            assert!(
                !Command::new("kill")
                    .args(["-0", pid.trim()])
                    .output()?
                    .status
                    .success()
            );
            let status = recover(&f, "local", &error)?;
            if removal {
                assert_eq!(status.get("secrets"), Some(&json!([])));
            } else {
                assert_eq!(status.pointer("/secrets/0/current"), Some(&json!(true)));
                assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
            }
        }
    }
    Ok(())
}

#[test]
fn unreadable_mountinfo_reports_storage_failure_before_file_execution() -> Result<()> {
    let f = fixture()?;
    fs::remove_file(f.0.join("mountinfo"))?;
    let error = check(put(&f, "local").output()?, false)?;
    assert!(
        error.contains("cannot verify writable Podman tmpfs storage"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(f.0.join("operations"))?, "put\n");
    Ok(())
}

#[test]
fn successful_file_transfers_share_one_deadline() -> Result<()> {
    let f = fixture()?;
    let mut cmd = put(&f, "local");
    for name in ["third", "fourth", "fifth", "sixth"] {
        fs::write(f.0.join(name), CONTENT)?;
        cmd.arg(name);
    }
    let result = cmd
        .env("FAULT", "slow")
        .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
        .output()?;
    let error = check(result, false)?;
    assert!(
        error.contains("timed out") && !error.contains("cleanup incomplete"),
        "{error}"
    );
    let count = fs::read_to_string(f.0.join("completed"))?.lines().count();
    assert!((2..6).contains(&count));
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    Ok(())
}

#[test]
fn storage_and_verification_failures_preserve_public_generation() -> Result<()> {
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let target = f.0.join("s/app");
    let old = fs::read_link(&target)?;
    fs::write(f.0.join("input"), "different")?;
    for (fault, message) in [
        ("full", "tmpfs space and permissions"),
        ("rename", "tmpfs space and permissions"),
        ("wc-error", "failed verification"),
        ("changed-mount", "tmpfs storage"),
    ] {
        let error = check(put(&f, "local").env("FAULT", fault).output()?, false)?;
        assert!(
            error.contains(message) && !error.contains("unsupported"),
            "{fault} {error}"
        );
        assert_eq!(fs::read_link(&target)?, old);
        assert_eq!(fs::read(target.join("input"))?, CONTENT);
        if fault == "changed-mount" {
            assert!(error.contains("cleanup incomplete"), "{error}");
            fs::write(f.0.join("fdinfo"), "mnt_id: 42\n")?;
        } else {
            assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 2);
        }
    }
    check(remove(&f).output()?, true)?;
    Ok(())
}

#[test]
fn lock_release_failure_after_publication_reports_partial_success() -> Result<()> {
    let f = fixture()?;
    let error = check(put(&f, "local").env("FAULT", "unlock").output()?, false)?;
    assert!(
        error.contains("published but cleanup incomplete"),
        "{error}"
    );
    assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
    assert!(f.0.join("s/.sshpod-secret-v1.lock").is_dir());
    Ok(())
}

// Privileged runners may still be able to read or traverse the directory.
fn permission_denied<T>(result: std::io::Result<T>) -> std::io::Result<bool> {
    match result {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Ok(true),
        Err(error) => Err(error),
    }
}

#[test]
fn private_unrelated_mount_preserves_accessible_observations() -> Result<()> {
    let f = fixture()?;
    let private = f.0.join("cache");
    fs::create_dir(&private)?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000))?;
    if !permission_denied(fs::read_dir(&private))? {
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
        return Ok(());
    }
    let inspect = |args: &[&str]| {
        let result = status(&f)
            .args(args)
            .env(
                "RUNTIME_RESULT",
                json!({"Tmpfs":[&private,f.0.join("s"),null]}).to_string(),
            )
            .output()?;
        check(result, true)
    };
    for populated in [false, true] {
        if populated {
            check(put(&f, "local").output()?, true)?;
        }
        let text = inspect(&[])?;
        assert!(
            text.contains("inspection incomplete") && !text.contains("Secrets: none"),
            "{text}"
        );
        assert_eq!(text.contains("Entries: input, empty"), populated);
        let value: Value = serde_json::from_str(&inspect(&["--output", "json"])?)?;
        assert_eq!(value.get("secrets_incomplete"), Some(&json!(true)));
        if populated {
            assert_eq!(value.pointer("/secrets/0/current"), Some(&json!(true)));
        } else {
            assert_eq!(value.get("secrets"), Some(&Value::Null));
        }
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn changed_user_denied_parent_traversal_and_invalid_selector_get_reset_hint() -> Result<()> {
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let parent = f.0.join("s");
    let project = f.0.join("project/.devcontainer.json");
    for user in ["replacement", "01"] {
        fs::write(
            &project,
            json!({"image":"alpine","remoteUser":user}).to_string(),
        )?;
        if user == "replacement" {
            fs::set_permissions(&parent, fs::Permissions::from_mode(0o600))?;
            if !permission_denied(fs::metadata(parent.join("app")))? {
                fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))?;
                continue;
            }
        }
        for mut cmd in [remove(&f), status(&f)] {
            let error = check(cmd.env("FAULT", "changed").output()?, false)?;
            assert!(
                error.contains("sshpod down demo --provider local")
                    && error.contains("session user"),
                "{error}"
            );
        }
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))?;
        assert_eq!(fs::read(parent.join("app/input"))?, CONTENT);
    }
    Ok(())
}

#[test]
fn malformed_owners_are_skipped_but_other_valid_owners_block_inventory() -> Result<()> {
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let nonce = "d".repeat(32);
    let dir = f.0.join(format!("s/.sshpod-secret-v1-{nonce}"));
    fs::create_dir(&dir)?;
    let write_owner = |owner: &str| {
        fs::write(
            dir.join("meta"),
            format!("v1 {}/s/other {nonce} 123 {owner} input:1\n", f.0.display()),
        )
    };
    for owner in [
        "01",
        "o\0ther",
        "invalid:group:extra",
        "dev:00",
        "dev:",
        ":dev",
        "-x",
        "x:-y",
        "dev:4294967295",
        "4294967296",
        "@:dev",
        &"a".repeat(257),
    ] {
        write_owner(owner)?;
        let data = check(status(&f).args(["--output", "json"]).output()?, true)?;
        let value: Value = serde_json::from_str(&data)?;
        assert_eq!(value.get("secrets_skipped"), Some(&json!(true)), "{owner}");
        assert_eq!(value.pointer("/secrets/0/current"), Some(&json!(true)));
        assert!(value.pointer("/secrets/1").is_none());
    }
    let text = check(status(&f).output()?, true)?;
    assert!(text.contains("skipped incomplete") && text.contains("Entries: input, empty"));
    for owner in ["@", "0:4294967294", "01dev:._-9", &"a".repeat(256)] {
        write_owner(owner)?;
        let error = check(status(&f).output()?, false)?;
        assert!(error.contains("session user"), "{owner} {error}");
    }
    Ok(())
}

#[test]
fn out_of_range_markers_are_skipped_individually() -> Result<()> {
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let mount = f.0.join("s");
    for (digit, length, stamp) in [('a', 211, 123), ('b', 210, 999_999_999_999_i64)] {
        let nonce = digit.to_string().repeat(32);
        let dir = mount.join(format!(".sshpod-secret-v1-{nonce}"));
        fs::create_dir(&dir)?;
        let target = mount.join("x".repeat(length));
        fs::write(
            dir.join("meta"),
            format!(
                "v1 {} {nonce} {stamp} developer input:1\n",
                target.display()
            ),
        )?;
        let data = check(status(&f).args(["--output", "json"]).output()?, true)?;
        let value: Value = serde_json::from_str(&data)?;
        assert_eq!(value.get("secrets_skipped"), Some(&json!(true)));
        assert_eq!(value.pointer("/secrets/0/current"), Some(&json!(true)));
        assert!(value.pointer("/secrets/1").is_none());
        fs::remove_file(dir.join("meta"))?;
        fs::remove_dir(dir)?;
    }
    Ok(())
}

#[test]
fn scan_retries_replacement_in_same_exec_and_bounds_unstable_results() -> Result<()> {
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let child = status(&f)
        .args(["--output", "json"])
        .env("FAULT", "pause-scan")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.0.join("held").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let replacement = command(&f, "local", &["secret", "put", "demo", "empty"]).output();
    fs::write(f.0.join("release"), "")?;
    let output = child.wait_with_output()?;
    ensure!(f.0.join("held").exists(), "scan never paused");
    check(replacement?, true)?;
    let value: Value = serde_json::from_str(&check(output, true)?)?;
    assert_eq!(value.pointer("/secrets/0/current"), Some(&json!(true)));
    assert_eq!(value.pointer("/secrets/0/entries"), Some(&json!(["empty"])));
    assert_eq!(
        fs::read_to_string(f.0.join("operations"))?
            .matches("status\n")
            .count(),
        1
    );
    let text = check(status(&f).env("FAULT", "churn").output()?, true)?;
    assert!(text.contains("Secrets: unavailable"), "{text}");
    Ok(())
}

#[test]
fn file_errors_name_the_middle_argument_without_disclosing_contents() -> Result<()> {
    let f = fixture()?;
    for (path, name) in [
        ("private/missing", "missing"),
        ("input", "input"),
        ("bad\x1bname", "bad\\x1bname"),
    ] {
        let error = check(
            command(
                &f,
                "local",
                &["secret", "put", "demo", "input", path, "empty"],
            )
            .output()?,
            false,
        )?;
        assert!(
            error.contains(&format!("argument 2 \"{name}\"")) && !error.contains("private/"),
            "{error}"
        );
    }
    assert!(!f.0.join("invocations").exists());
    Ok(())
}

#[test]
fn library_caller_retains_default_signal_disposition() -> Result<()> {
    use sshpod::cli::actions::secret::{Operation, execute};
    use std::os::unix::process::ExitStatusExt;
    const CHILD: &str = "SSHPOD_TEST_LIBRARY_SIGNAL";
    if std::env::var_os(CHILD).is_some() {
        execute(
            "demo",
            Some("local"),
            &format!("{}/s/app", std::env::var("HOME")?),
            &Operation::Put(vec!["input".into()]),
        )?;
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM)?;
        anyhow::bail!("unexpectedly survived SIGTERM");
    }
    let f = fixture()?;
    let mut child = f.command_with("local", Command::new(std::env::current_exe()?));
    let output = child
        .current_dir(&f.0)
        .env(CHILD, "1")
        .env("FAULT", "")
        .env("MAPPING_INFO", "false")
        .args([
            "--exact",
            "secrets::coordinator::library_caller_retains_default_signal_disposition",
            "--nocapture",
        ])
        .output()?;
    ensure!(
        output.status.signal() == Some(signal_hook::consts::SIGTERM),
        "signal test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
    Ok(())
}
