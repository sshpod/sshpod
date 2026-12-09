//! Exercise personal setup and its retry checkpoint through the CLI.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, fixture_git, script};

#[test]
fn retries_personal_installer_without_repeating_creation_hooks() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    let repo = f.0.join("personal");
    fs::create_dir(&repo)?;
    fixture_git(&repo, &["init", "-q"])?;
    fs::write(
        repo.join("bootstrap.sh"),
        "printf 'dotfiles\\n' >> \"$HOME/trace\"\ntest -f \"$HOME/ready\"\n",
    )?;
    fixture_git(&repo, &["add", "bootstrap.sh"])?;
    fixture_git(
        &repo,
        &["commit", "--no-gpg-sign", "-qm", "Add personal setup"],
    )?;
    let settings = f.0.join("sshpod/config.yaml");
    let initial = fs::read_to_string(&settings)?;
    let settings_body = initial.replacen("        source:", "        dotfiles:\n          repository: https://example.invalid/personal.git\n          script: bootstrap.sh\n        source:", 1);
    fs::write(&settings, settings_body)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        br#"{"image":"alpine","postCreateCommand":"echo project >> trace","postStartCommand":"echo start >> trace"}"#,
    )?;
    let up = || {
        f.command("local")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", repo.display()),
            )
            .env("GIT_CONFIG_VALUE_0", "https://example.invalid/personal.git")
            .args(["up", "demo", "--provider", "local"])
            .output()
    };
    let failed = up()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("dotfiles installer failed"));
    assert!(fs::read_to_string(&settings)?.contains("pendingHook: dotfiles"));
    fs::write(f.0.join("ready"), "")?;
    for _ in 0..2 {
        let output = up()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))?,
        "project\ndotfiles\ndotfiles\nstart\n"
    );
    assert!(!fs::read_to_string(&settings)?.contains("pendingHook"));
    Ok(())
}
