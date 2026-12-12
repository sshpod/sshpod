//! Persistent Git sessions retain the bounded reader and recovery classification.
use super::{
    Fixture, Labels, NOTICE, SESSION, UNPARSABLE, VALID, assert_unrecovered, clean_stderr, count,
    fixture, run, session_arg, ssh_prelude,
};
use anyhow::{Context, Result};
use std::{fs, path::PathBuf};

fn saved(config: &[u8]) -> Result<(Fixture, PathBuf)> {
    let f = fixture(config)?;
    f.configure_linux_ssh()?;
    let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
    fs::create_dir_all(checkout.parent().context("checkout parent")?)?;
    fs::rename(f.0.join("project"), &checkout)?;
    let path = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&path)?;
    let (providers, _) = original.split_once("workspaces:").context("settings")?;
    fs::write(
        path,
        format!(
            "{providers}workspaces:\n  demo:\n    targets:\n      remote:\n        source: git@example.invalid:org/demo.git\n        devcontainer: .devcontainer.json\ntargetOptions:\n  demo:\n    remote:\n      checkout: demo-remote\n      containerName: sshpod-demo-remote\n"
        ),
    )?;
    ssh_prelude(
        &f,
        r#"case "$6" in *sshpod-config*) echo read >> "$HOME/reads" ;; esac"#,
    )?;
    Ok((f, checkout))
}

#[test]
fn saved_git_configuration_recovers_once_using_recorded_ids() -> Result<()> {
    let (f, _) = saved(UNPARSABLE)?;
    let output = run(
        &f,
        "remote",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    let error = clean_stderr(&output)?;
    assert!(output.status.success(), "{error}");
    assert!(error.contains(NOTICE), "{error}");
    assert_eq!(session_arg(&f, "--user")?.as_deref(), Some(SESSION));
    assert_eq!(count(&f, "reads")?, 1);
    assert_eq!(count(&f, "hooks")?, 0);
    Ok(())
}

#[test]
fn saved_git_read_failures_never_enter_recovery_or_echo_partial_output() -> Result<()> {
    for (prelude, expected) in [
        (
            r"printf 'root\000/tmp/SENTINEL\000file\000{' ; printf SENTINEL >&2; exit 255",
            "unreachable",
        ),
        (
            r"printf 'root\000/tmp/SENTINEL\000file\000{' ; exit 124",
            "deadline",
        ),
        (
            r"head -c 1100000 /dev/zero; exit 0",
            "exceeds the 1 MiB limit",
        ),
        (
            r"printf 'root\000/elsewhere\000file\000{}'; exit 0",
            "does not match the recorded checkout",
        ),
    ] {
        let (f, _) = saved(VALID.as_bytes())?;
        ssh_prelude(
            &f,
            &format!(r#"case "$6" in *sshpod-config*) {prelude} ;; esac"#),
        )?;
        let output = run(
            &f,
            "remote",
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert_unrecovered(&f, &output, expected, prelude)?;
    }
    Ok(())
}

#[test]
fn saved_git_reader_rejects_missing_and_oversized_configuration() -> Result<()> {
    for oversized in [false, true] {
        let (f, checkout) = saved(VALID.as_bytes())?;
        let config = checkout.join(".devcontainer.json");
        let expected = if oversized {
            fs::write(config, vec![b' '; 1024 * 1024 + 1])?;
            "exceeds the 1 MiB limit"
        } else {
            fs::remove_file(config)?;
            "cannot read selected Dev Container configuration"
        };
        let output = run(
            &f,
            "remote",
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert_unrecovered(&f, &output, expected, "saved configuration")?;
        assert_eq!(count(&f, "reads")?, 1);
    }
    Ok(())
}
