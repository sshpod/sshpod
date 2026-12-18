//! Recovery must use the same verified root and descriptor as ordinary loads.
use crate::Patch as _;
use std::{fs, os::unix::fs::symlink, path::PathBuf};

use anyhow::{Context, Result};

use super::{
    Fixture, Labels, NOTICE, UNPARSABLE, VALID, assert_unrecovered, clean_stderr, count, fixture,
    run, ssh_prelude,
};

fn subdirectory(config: &[u8]) -> Result<(Fixture, PathBuf)> {
    let f = fixture(config)?;
    let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
    let root = checkout.join("services/api");
    fs::create_dir_all(root.parent().context("workspace parent")?)?;
    fs::rename(f.0.join("project"), &root)?;
    // A valid checkout-root configuration must never replace the selected one.
    fs::write(checkout.join(".devcontainer.json"), VALID)?;
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?.patch(
        &format!("      remote:\n        source: '{}/project'", f.0.display()),
        "      remote:\n        source: git@example.invalid:org/repo.git\n        devcontainer: .devcontainer.json",
    );
    fs::write(
        settings,
        format!(
            "{contents}targetOptions:\n  demo:\n    remote:\n      subdir: services/api\n      physicalSubdir: services/api\n"
        ),
    )?;
    ssh_prelude(
        &f,
        "cd \"$HOME\" || exit 2\ncase \"$6\" in *sshpod-config*) echo read >> \"$HOME/config-reads\";; esac",
    )?;
    Ok((f, root))
}

#[test]
fn recovery_reads_the_verified_subdirectory_exactly_once() -> Result<()> {
    let (f, _) = subdirectory(UNPARSABLE)?;
    let output = run(
        &f,
        "remote",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?;
    let stderr = clean_stderr(&output)?;
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains(NOTICE), "{stderr}");
    assert_eq!(count(&f, "config-reads")?, 1);
    assert_eq!(count(&f, "sessions")?, 1);
    assert_eq!(count(&f, "hooks")?, 0);
    assert_eq!(count(&f, "probes")?, 0);
    Ok(())
}

#[test]
fn recovery_never_parses_a_configuration_link_outside_the_subdirectory() -> Result<()> {
    let (f, root) = subdirectory(UNPARSABLE)?;
    fs::rename(root.join(".devcontainer.json"), f.0.join("outside.json"))?;
    symlink(f.0.join("outside.json"), root.join(".devcontainer.json"))?;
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
        "resolves outside the workspace subdirectory",
        "escaping link",
    )?;
    assert_eq!(count(&f, "config-reads")?, 1);
    Ok(())
}

#[test]
fn recovery_never_accepts_partial_bytes_after_a_deadline_or_disconnect() -> Result<()> {
    for code in [124, 137, 255] {
        let (f, _) = subdirectory(UNPARSABLE)?;
        ssh_prelude(
            &f,
            &format!(
                "case \"$6\" in *sshpod-config*) printf 'contained\\000SENTINEL'; exit {code};; esac"
            ),
        )?;
        let output = run(
            &f,
            "remote",
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        let expected = if code == 255 {
            "is unreachable"
        } else {
            "exceeded the provider deadline"
        };
        assert_unrecovered(&f, &output, expected, &format!("exit {code}"))?;
    }
    Ok(())
}
