//! Regressions for recovery provenance and hostile configuration discovery.
use super::{
    Labels, NOTICE, UNKNOWN_USER, UNPARSABLE, VALID, assert_unrecovered, clean_stderr, command,
    count, fixture, run, script, session_arg, ssh_prelude,
};
use anyhow::Result;
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    process::Command,
};

#[test]
fn image_inherited_recovery_labels_are_not_creation_records() -> Result<()> {
    for target in ["local", "remote"] {
        for inherited in [false, true] {
            let f = fixture(UNPARSABLE)?;
            let output = command(
                &f,
                target,
                &Labels::default(),
                "exec",
                &["--recover", "--", "true"],
            )?
            .env("INHERITED_LABELS", inherited.to_string())
            .output()?;
            let stderr = clean_stderr(&output)?;
            assert_eq!(output.status.success(), !inherited, "{stderr}");
            assert_eq!(stderr.contains(UNKNOWN_USER), inherited, "{stderr}");
            let calls = fs::read_to_string(f.0.join("podman-calls"))?;
            let inspection = calls.lines().find(|line| line.starts_with("image inspect"));
            assert!(
                inspection.is_some_and(|line| line.ends_with(super::ID)),
                "{calls}"
            );
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| line.starts_with("exec "))
                    .count(),
                usize::from(!inherited)
            );
        }
    }
    Ok(())
}

#[test]
fn non_utf8_inherited_environment_never_exposes_the_value() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(UNPARSABLE)?;
        ssh_prelude(&f, "echo provider >> \"$HOME/provider-calls\"")?;
        let output = command(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--env", "CLIENT_ONLY", "--", "true"],
        )?
        .env("CLIENT_ONLY", std::ffi::OsStr::from_bytes(b"SENTINEL\xff"))
        .output()?;
        assert_unrecovered(
            &f,
            &output,
            "client environment variable CLIENT_ONLY is not valid UTF-8",
            target,
        )?;
        assert_eq!(count(&f, "podman-calls")?, 0);
        assert_eq!(count(&f, "provider-calls")?, 0);
    }
    Ok(())
}

#[test]
fn loadable_recovery_preserves_the_provisioning_log() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(UNPARSABLE)?;
        let recovered = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert!(recovered.status.success(), "{}", clean_stderr(&recovered)?);
        let path = f.0.join(format!("sshpod/logs/demo/{target}.log"));
        let before = fs::read(&path)?;
        let log = String::from_utf8(before.clone())?;
        assert!(log.contains("Configuration load for --recover"), "{log}");
        assert!(log.contains(NOTICE), "{log}");
        let before = b"Existing provisioning timeline\ncompleted successfully\n";
        fs::write(&path, before)?;
        fs::write(f.0.join("project/.devcontainer.json"), VALID)?;
        let ordinary = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert!(ordinary.status.success(), "{}", clean_stderr(&ordinary)?);
        assert_eq!(fs::read(path)?, before);
    }
    Ok(())
}

#[test]
fn unreadable_local_configuration_is_fatal() -> Result<()> {
    let f = fixture(UNPARSABLE)?;
    let path = f.0.join("project/.devcontainer.json");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0))?;
    let output = run(
        &f,
        "local",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    assert_unrecovered(&f, &output, "Permission denied", "unreadable configuration")?;
    assert_eq!(count(&f, "probes")?, 0);
    Ok(())
}

#[test]
fn unterminated_discovery_record_fails_before_reading() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    fs::create_dir(f.0.join("project/.devcontainer"))?;
    ssh_prelude(
        &f,
        r#"case "$6" in
*sshpod-discovery*find*) printf '.devcontainer/one/devcontainer.json'; exit 0;;
*sshpod-config*) echo read >> "$HOME/reads";;
esac"#,
    )?;
    let output = run(
        &f,
        "remote",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    assert_unrecovered(
        &f,
        &output,
        "unterminated Dev Container discovery record",
        "truncated find",
    )?;
    assert_eq!(count(&f, "reads")?, 0);
    Ok(())
}

#[test]
fn discovery_limits_relative_records_on_both_providers() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(VALID.as_bytes())?;
        let mut absolute_bytes = 0;
        let mut relative_bytes = ".devcontainer/devcontainer.json".len() + 1;
        fs::create_dir_all(f.0.join("project/.devcontainer"))?;
        fs::rename(
            f.0.join("project/.devcontainer.json"),
            f.0.join("project/.devcontainer/devcontainer.json"),
        )?;
        for index in 0..900 {
            let relative = format!(".devcontainer/profile-{index:04}/devcontainer.json");
            let path = f.0.join("project").join(&relative);
            fs::create_dir_all(path.parent().ok_or_else(|| anyhow::anyhow!("parent"))?)?;
            fs::write(&path, VALID)?;
            absolute_bytes += path.as_os_str().len() + 1;
            relative_bytes += relative.len() + 1;
        }
        assert!(absolute_bytes > 64 * 1024);
        assert!(relative_bytes < 64 * 1024);
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert!(
            output.status.success(),
            "{target}: {}",
            clean_stderr(&output)?
        );
        for index in 900..1600 {
            let path =
                f.0.join(format!("project/.devcontainer/profile-{index:04}"));
            fs::create_dir(&path)?;
            fs::write(path.join("devcontainer.json"), VALID)?;
        }
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert!(!output.status.success());
        assert!(clean_stderr(&output)?.contains("discovery exceeds the 64 KiB limit"));
        assert_eq!(count(&f, "sessions")?, 1);
    }
    Ok(())
}

#[test]
fn stopped_or_missing_containers_never_start_recovery_work() -> Result<()> {
    for target in ["local", "remote"] {
        for state in ["stopped", "missing"] {
            let f = fixture(UNPARSABLE)?;
            let output = command(
                &f,
                target,
                &Labels::default(),
                "exec",
                &["--recover", "--", "true"],
            )?
            .env("STATE", state)
            .output()?;
            assert!(!output.status.success(), "{target}: {state}");
            for record in ["sessions", "hooks", "probes"] {
                assert_eq!(count(&f, record)?, 0);
            }
            assert!(!clean_stderr(&output)?.contains(NOTICE));
        }
    }
    Ok(())
}

#[test]
fn ordinary_session_and_status_ignore_an_invalid_folder_label() -> Result<()> {
    for target in ["local", "remote"] {
        let f =
            fixture(br#"{"image":"alpine","remoteUser":"dev","workspaceFolder":"/configured"}"#)?;
        let labels = Labels {
            folder: Some("/bad\n\x1b[2J"),
            ..Labels::default()
        };
        let output = run(&f, target, &labels, "exec", &["--", "true"])?;
        assert!(output.status.success(), "{}", clean_stderr(&output)?);
        assert_eq!(
            session_arg(&f, "--workdir")?.as_deref(),
            Some("/configured")
        );
        let status = run(&f, target, &labels, "status", &[])?;
        assert!(status.status.success(), "{}", clean_stderr(&status)?);
        let stdout = String::from_utf8(status.stdout)?;
        assert!(!stdout.contains("/bad"), "{stdout}");
        assert!(stdout.contains("running"), "{stdout}");
    }
    Ok(())
}

#[test]
fn selected_paths_with_controls_are_safe_in_recovery_and_refusal() -> Result<()> {
    for target in ["local", "remote"] {
        for recorded in [true, false] {
            let f = fixture(UNPARSABLE)?;
            let directory = f.0.join("project/.devcontainer/new\n\x1b[2J\u{202e}");
            fs::create_dir_all(&directory)?;
            fs::rename(
                f.0.join("project/.devcontainer.json"),
                directory.join("devcontainer.json"),
            )?;
            let labels = Labels {
                mapping: if recorded {
                    Labels::default().mapping
                } else {
                    None
                },
                ..Labels::default()
            };
            let output = run(&f, target, &labels, "exec", &["--recover", "--", "true"])?;
            assert_eq!(output.status.success(), recorded);
            let stderr = clean_stderr(&output)?;
            assert!(stderr.contains("new\\n\\u{1b}[2J\\u{202e}"), "{stderr}");
            assert!(!stderr.contains('\u{202e}'));
            assert_eq!(count(&f, "sessions")?, usize::from(recorded));
        }
    }
    Ok(())
}

/// A PTY holds selection open after discovery. Replace the chosen regular file
/// before sending the selection, exercising the actual CLI without race sleeps.
const SELECT: &str = r"import os, pty, select, subprocess, sys
master, slave = pty.openpty()
p = subprocess.Popen(sys.argv[1:], stdin=slave, stdout=subprocess.PIPE, stderr=slave)
os.close(slave)
text = b''
try:
    while b'Select configuration' not in text:
        if not select.select([master], [], [], 10)[0]:
            raise RuntimeError('selection prompt did not arrive')
        text += os.read(master, 4096)
    path = os.path.join(os.environ['HOME'], 'project/.devcontainer/one/devcontainer.json')
    if os.environ.get('REPLACE_FIFO'):
        os.unlink(path)
        os.mkfifo(path, 0o600)
    os.write(master, b'1\n')
    while p.poll() is None:
        if select.select([master], [], [], 10)[0]:
            try: text += os.read(master, 4096)
            except OSError: break
        else: raise RuntimeError('configuration reader did not terminate')
    p.wait(timeout=10)
    sys.stdout.buffer.write(text)
    sys.exit(p.returncode)
finally:
    if p.poll() is None:
        p.kill()
        p.wait()
    os.close(master)
";

fn interactive(cli: &Command, replace_fifo: bool) -> Result<std::process::Output> {
    let mut driver = Command::new("python3");
    driver
        .args(["-c", SELECT])
        .arg(cli.get_program())
        .args(cli.get_args());
    for (key, value) in cli.get_envs() {
        if let Some(value) = value {
            driver.env(key, value);
        } else {
            driver.env_remove(key);
        }
    }
    if replace_fifo {
        driver.env("REPLACE_FIFO", "1");
    }
    Ok(driver.output()?)
}

#[test]
fn fifo_replacement_after_discovery_fails_without_a_reader() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(VALID.as_bytes())?;
        fs::remove_file(f.0.join("project/.devcontainer.json"))?;
        for name in ["one", "two"] {
            let directory = f.0.join("project/.devcontainer").join(name);
            fs::create_dir_all(&directory)?;
            fs::write(directory.join("devcontainer.json"), VALID)?;
        }
        script(
            &f.0.join("head"),
            "#!/bin/sh\necho reader >> \"$HOME/readers\"\nexec /usr/bin/head \"$@\"\n",
        )?;
        let output = interactive(
            &command(
                &f,
                target,
                &Labels::default(),
                "exec",
                &["--recover", "--", "true"],
            )?,
            true,
        )?;
        assert!(
            !output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        for record in ["sessions", "hooks", "probes", "readers"] {
            assert_eq!(count(&f, record)?, 0);
        }
    }
    Ok(())
}

#[test]
fn hostile_discovery_names_are_escaped_in_interactive_and_batch_selection() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(VALID.as_bytes())?;
        fs::remove_file(f.0.join("project/.devcontainer.json"))?;
        for name in ["new\n\x1b[2J", "two"] {
            let directory = f.0.join("project/.devcontainer").join(name);
            fs::create_dir_all(&directory)?;
            fs::write(directory.join("devcontainer.json"), VALID)?;
        }
        let batch = run(&f, target, &Labels::default(), "exec", &["--", "true"])?;
        assert!(!batch.status.success());
        let interactive = interactive(
            &command(&f, target, &Labels::default(), "exec", &["--", "true"])?,
            false,
        )?;
        assert!(
            interactive.status.success(),
            "{}",
            String::from_utf8_lossy(&interactive.stdout)
        );
        for bytes in [batch.stderr, interactive.stdout] {
            let display = String::from_utf8(bytes)?;
            assert!(display.contains("new\\n\\u{1b}[2J"), "{display:?}");
            assert!(!display.contains('\x1b'), "{display:?}");
        }
    }
    Ok(())
}

#[test]
fn public_candidate_loader_uses_the_same_bounded_regular_file_reader() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    let candidates = sshpod::devcontainer::discover(&f.0.join("project"))?;
    let candidate = candidates
        .first()
        .ok_or_else(|| anyhow::anyhow!("candidate"))?;
    assert!(
        sshpod::devcontainer::load_candidate(candidate)?
            .validate()
            .is_ok()
    );
    fs::write(&candidate.path, vec![b' '; 1024 * 1024 + 1])?;
    let error = sshpod::devcontainer::load_candidate(candidate)
        .err()
        .ok_or_else(|| anyhow::anyhow!("oversize must fail"))?;
    assert!(error.to_string().contains("exceeds the 1 MiB limit"));
    assert!(matches!(
        error,
        sshpod::devcontainer::DevContainerError::Io { .. }
    ));
    fs::remove_file(&candidate.path)?;
    let status = Command::new("mkfifo").arg(&candidate.path).status()?;
    assert!(status.success());
    let error = sshpod::devcontainer::load_candidate(candidate)
        .err()
        .ok_or_else(|| anyhow::anyhow!("FIFO must fail"))?;
    assert!(error.to_string().contains("not a regular file"));
    Ok(())
}

// Executes the provider read script with Linux procfs and GNU timeout.
#[cfg(target_os = "linux")]
#[test]
fn provider_deadline_terminates_a_fifo_reader_after_the_regular_file_check() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    super::d109::read_search_path(&f, "PATH=\"$HOME:/usr/bin:/bin\"")?;
    // Accelerate only the fixture's provider deadline. The production client
    // deadline remains 15 seconds, so it cannot be what terminates this reader.
    script(
        &f.0.join("timeout"),
        r#"#!/bin/sh
[ "$1" = -k ] && [ "$2" = 1 ] && [ "$3" = 5 ] || exit 99
shift 3
exec /usr/bin/timeout -k 0.1 0.1 "$@"
"#,
    )?;
    script(
        &f.0.join("head"),
        r#"#!/bin/sh
printf '%s\n' "$$" > "$HOME/reader-pid"
path="$HOME/project/.devcontainer.json"
rm -- "$path" && mkfifo -- "$path" || exit 99
exec /bin/cat "$path"
"#,
    )?;
    let output = run(
        &f,
        "remote",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    assert_unrecovered(
        &f,
        &output,
        "exceeded the provider deadline",
        "provider read deadline",
    )?;
    let pid = fs::read_to_string(f.0.join("reader-pid"))?;
    let observed = Command::new("ps")
        .args(["-p", pid.trim(), "-o", "stat="])
        .output()?;
    let state = String::from_utf8(observed.stdout)?;
    // Some init implementations reap an adopted child asynchronously. A zombie
    // has terminated and cannot hold or read the FIFO.
    assert!(
        state.trim().is_empty() || state.trim().starts_with('Z'),
        "reader survived: {state}"
    );
    assert!(observed.status.success() || observed.status.code() == Some(1));
    assert_eq!(count(&f, "probes")?, 0);
    Ok(())
}
