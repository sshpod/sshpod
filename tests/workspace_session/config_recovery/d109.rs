//! Final review regressions for configuration reads and session provenance.
use super::{
    FINGERPRINT, Labels, NOTICE, SESSION, UNKNOWN_USER, UNPARSABLE, VALID, assert_unrecovered,
    clean_stderr, command, count, fixture, run, save_selection, script, session_arg, ssh_prelude,
};
use crate::Patch as _;
use anyhow::{Context, Result};
use std::{
    fmt::Write,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
    time::Instant,
};

/// Model a provider's installed utilities without modifying system directories.
/// Only the fixed read script's trusted search path is changed in the SSH shim.
pub(super) fn read_search_path(f: &super::Fixture, path: &str) -> Result<()> {
    script(
        &f.0.join("read-path.py"),
        r"import os, shlex, sys
args = shlex.split(sys.argv[1])
assert args[:2] == ['/bin/sh', '-c']
assert 'PATH=/usr/bin:/bin:/usr/sbin:/sbin' in args[2]
args[2] = args[2].replace('PATH=/usr/bin:/bin:/usr/sbin:/sbin', sys.argv[2])
os.execv(args[0], args)
",
    )?;
    ssh_prelude(
        f,
        &format!(
            "case \"$6\" in *sshpod-config*) exec /usr/bin/python3 \"$HOME/read-path.py\" \"$6\" '{path}';; esac"
        ),
    )
}

#[test]
fn checkout_programs_on_relative_path_are_never_used_for_discovery_or_reads() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    fs::create_dir_all(f.0.join("project/.devcontainer/one"))?;
    fs::rename(
        f.0.join("project/.devcontainer.json"),
        f.0.join("project/.devcontainer/one/devcontainer.json"),
    )?;
    fs::create_dir(f.0.join("project/bin"))?;
    for program in ["test", "find", "head", "timeout", "readlink"] {
        script(
            &f.0.join("project/bin").join(program),
            "#!/bin/sh\necho invoked >> \"$HOME/checkout-programs\"\nexit 99\n",
        )?;
    }
    ssh_prelude(
        &f,
        "cd \"$HOME/project\" || exit 99\nPATH=bin:$PATH\nexport PATH",
    )?;
    let output = run(&f, "remote", &Labels::default(), "exec", &["--", "true"])?;
    assert!(output.status.success(), "{}", clean_stderr(&output)?);
    assert_eq!(count(&f, "sessions")?, 1);
    assert_eq!(count(&f, "checkout-programs")?, 0);
    Ok(())
}

#[test]
fn symlinked_configurations_and_saved_selections_load_on_both_providers() -> Result<()> {
    for target in ["local", "remote"] {
        for shape in [
            "root-file",
            "nested-file",
            "profile-directory",
            "config-directory",
        ] {
            for saved in [false, true] {
                for valid in [false, true] {
                    let f = fixture(if valid { VALID.as_bytes() } else { UNPARSABLE })?;
                    let project = f.0.join("project");
                    let selected = if shape == "root-file" {
                        ".devcontainer.json"
                    } else {
                        ".devcontainer/one/devcontainer.json"
                    };
                    // Targets outside the checkout preserve the pre-existing link policy.
                    fs::create_dir(f.0.join("linked"))?;
                    fs::rename(
                        project.join(".devcontainer.json"),
                        f.0.join("linked/devcontainer.json"),
                    )?;
                    match shape {
                        "root-file" => {
                            symlink(f.0.join("linked/devcontainer.json"), project.join(selected))?;
                        }
                        "nested-file" => {
                            fs::create_dir_all(project.join(".devcontainer/one"))?;
                            symlink(f.0.join("linked/devcontainer.json"), project.join(selected))?;
                        }
                        "profile-directory" => {
                            fs::create_dir(project.join(".devcontainer"))?;
                            symlink(f.0.join("linked"), project.join(".devcontainer/one"))?;
                        }
                        _ => {
                            fs::create_dir(f.0.join("linked/one"))?;
                            fs::rename(
                                f.0.join("linked/devcontainer.json"),
                                f.0.join("linked/one/devcontainer.json"),
                            )?;
                            symlink(f.0.join("linked"), project.join(".devcontainer"))?;
                        }
                    }
                    if saved {
                        save_selection(&f, selected)?;
                    }
                    let args = if valid {
                        &["--", "true"][..]
                    } else {
                        &["--recover", "--", "true"][..]
                    };
                    let output = run(&f, target, &Labels::default(), "exec", args)?;
                    let stderr = clean_stderr(&output)?;
                    assert!(
                        output.status.success(),
                        "{target} {shape} saved={saved} valid={valid}: {stderr}"
                    );
                    assert_eq!(stderr.contains(NOTICE), !valid, "{stderr}");
                    assert_eq!(count(&f, "sessions")?, 1);
                    assert_eq!(count(&f, "hooks")?, 0);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn control_character_profile_is_escaped_in_local_read_errors_and_check() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    let relative = ".devcontainer/new\n\x1b[2J\u{202e}/devcontainer.json";
    let path = f.0.join("project").join(relative);
    fs::create_dir_all(path.parent().context("parent")?)?;
    fs::rename(f.0.join("project/.devcontainer.json"), &path)?;
    let checked = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check"])
        .output()?;
    assert!(checked.status.success(), "{}", clean_stderr(&checked)?);
    let stdout = String::from_utf8(checked.stdout)?;
    assert!(stdout.contains("new\\n\\u{1b}[2J\\u{202e}"), "{stdout:?}");
    assert!(!stdout.contains('\x1b') && !stdout.contains('\u{202e}'));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0))?;
    let failed = run(
        &f,
        "local",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    assert_unrecovered(&f, &failed, "Permission denied", "escaped I/O path")?;
    let stderr = clean_stderr(&failed)?;
    assert!(stderr.contains("new\\n\\u{1b}[2J\\u{202e}"), "{stderr}");
    assert!(!stderr.contains('\u{202e}'));
    Ok(())
}

#[test]
fn fifo_environment_file_replacement_fails_before_provider_calls() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(VALID.as_bytes())?;
        ssh_prelude(&f, "echo provider >> \"$HOME/provider-calls\"")?;
        let path = f.0.join("environment");
        fs::write(&path, "CLIENT_ONLY=value\n")?;
        let mut cli = command(&f, target, &Labels::default(), "exec", &["--env-file"])?;
        cli.arg(&path).args(["--", "true"]);
        fs::remove_file(&path)?;
        assert!(Command::new("mkfifo").arg(&path).status()?.success());
        let start = Instant::now();
        let output = cli.output()?;
        assert!(start.elapsed().as_secs() < 5);
        assert_unrecovered(
            &f,
            &output,
            "environment file must be a regular file",
            target,
        )?;
        assert_eq!(count(&f, "provider-calls")?, 0);
        assert_eq!(count(&f, "podman-calls")?, 0);
    }
    Ok(())
}

#[test]
fn ordinary_ssh_exec_requires_timeout_with_an_installation_hint() -> Result<()> {
    let f = fixture(VALID.as_bytes())?;
    fs::create_dir(f.0.join("utilities"))?;
    symlink("/usr/bin/head", f.0.join("utilities/head"))?;
    read_search_path(&f, "PATH=\"$HOME/utilities\"")?;
    let output = run(&f, "remote", &Labels::default(), "exec", &["--", "true"])?;
    assert_unrecovered(
        &f,
        &output,
        "ensure timeout (coreutils) and head are installed on the provider",
        "ordinary load",
    )?;
    assert_eq!(count(&f, "probes")?, 0);
    Ok(())
}

#[test]
fn ordinary_sessions_accept_equal_session_and_process_ids_from_existing_records() -> Result<()> {
    for target in ["local", "remote"] {
        for (origin, config) in [
            (
                "containerUser",
                br#"{"image":"alpine","containerUser":"dev"}"#.as_slice(),
            ),
            ("imageUser", br#"{"image":"alpine"}"#.as_slice()),
        ] {
            let f = fixture(config)?;
            let labels = Labels {
                mapping: Some(format!(
                    "v1:{FINGERPRINT}:auto:{SESSION}:{SESSION}:{origin}=dev"
                )),
                ..Labels::default()
            };
            let output = run(&f, target, &labels, "exec", &["--", "true"])?;
            assert!(
                output.status.success(),
                "{target} {origin}: {}",
                clean_stderr(&output)?
            );
            assert_eq!(session_arg(&f, "--user")?.as_deref(), Some(SESSION));
            assert_eq!(count(&f, "sessions")?, 1);
            assert!(!fs::read_to_string(f.0.join("podman-calls"))?.contains("image inspect"));
        }
    }
    Ok(())
}

#[test]
fn recovery_refuses_failed_malformed_or_different_image_inspections() -> Result<()> {
    for target in ["local", "remote"] {
        for response in [
            "exit 125",
            "printf malformed",
            "printf '[\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",false]'",
        ] {
            let f = fixture(UNPARSABLE)?;
            let path = f.0.join("custom podman");
            let body = fs::read_to_string(&path)?.patch(
                " 'image inspect') printf '[\"%s\",%s]' \"$CID\" \"${INHERITED_LABELS:-false}\";;",
                &format!(" 'image inspect') {response};;"),
            );
            script(&path, &body)?;
            let output = run(
                &f,
                target,
                &Labels::default(),
                "exec",
                &["--recover", "--", "true"],
            )?;
            assert!(!output.status.success());
            assert!(clean_stderr(&output)?.contains(UNKNOWN_USER));
            for record in ["sessions", "hooks", "probes"] {
                assert_eq!(count(&f, record)?, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn ssh_discovery_accepts_exactly_64_kib_and_rejects_one_more_byte() -> Result<()> {
    for extra in [false, true] {
        let f = fixture(VALID.as_bytes())?;
        fs::create_dir_all(f.0.join("project/.devcontainer/one"))?;
        fs::rename(
            f.0.join("project/.devcontainer.json"),
            f.0.join("project/.devcontainer/one/devcontainer.json"),
        )?;
        save_selection(&f, ".devcontainer/one/devcontainer.json")?;
        let record = ".devcontainer/one/devcontainer.json\0";
        let mut bytes = record.repeat(64 * 1024 / record.len() - 1);
        let remaining = 64 * 1024 - bytes.len() - ".devcontainer//devcontainer.json\0".len();
        write!(
            bytes,
            ".devcontainer/{}/devcontainer.json\0",
            "x".repeat(remaining)
        )?;
        assert_eq!(bytes.len(), 64 * 1024);
        if extra {
            bytes.push('\0');
        }
        fs::write(f.0.join("discovery"), bytes)?;
        ssh_prelude(
            &f,
            "case \"$6\" in *sshpod-discovery*find*) exec /bin/cat \"$HOME/discovery\";; esac",
        )?;
        let output = run(&f, "remote", &Labels::default(), "exec", &["--", "true"])?;
        assert_eq!(
            output.status.success(),
            !extra,
            "{}",
            clean_stderr(&output)?
        );
        if extra {
            assert!(clean_stderr(&output)?.contains("discovery exceeds the 64 KiB limit"));
        }
        assert_eq!(count(&f, "sessions")?, usize::from(!extra));
    }
    Ok(())
}
