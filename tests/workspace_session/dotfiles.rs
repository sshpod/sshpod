//! Exercise personal setup and its retry checkpoint through the CLI.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, fixture_git, script};

#[test]
fn retries_personal_installer_without_repeating_creation_hooks() -> Result<()> {
    retry_installer(r#"[false,"5.6.0"]"#, "installer")
}

#[test]
fn personal_installer_runs_as_the_recorded_numeric_user() -> Result<()> {
    retry_installer(r#"[true,"5.6.0"]"#, "123:456")
}

fn retry_installer(info: &str, user: &str) -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_move()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    let repo = f.0.join("personal");
    fs::write(f.0.join("passwd"), "installer:x:123:456::/:/bin/sh\n")?;
    fs::create_dir(&repo)?;
    fixture_git(&repo, &["init", "-q"])?;
    fs::write(
        repo.join("bootstrap.sh"),
        "printf 'dotfiles %s\\n' \"$FIXTURE_USER\" >> \"$HOME/trace\"\ntest -f \"$HOME/ready\"\n",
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
    let incomplete = f.0.join(".local/share/sshpod/dotfiles");
    fs::create_dir_all(&incomplete)?;
    fixture_git(&incomplete, &["init", "-q"])?;
    fixture_git(
        &incomplete,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/personal.git",
        ],
    )?;
    fs::write(incomplete.join("incomplete-marker"), "preserve")?;
    let up = || {
        f.command("local")
            .env("MAPPING_INFO", info)
            .env("IMAGE_LABEL", r#""{\"remoteUser\":\"installer\"}""#)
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
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains(&format!("--user\n{user}\n")));
    assert!(fs::read_to_string(&settings)?.contains("dotfilesPending: true"));
    assert!(incomplete.join("bootstrap.sh").is_file());
    let incomplete_backups =
        fs::read_dir(incomplete.parent().unwrap_or(&f.0))?.collect::<std::io::Result<Vec<_>>>()?;
    assert!(
        incomplete_backups
            .iter()
            .any(|entry| entry.path().join("checkout/incomplete-marker").is_file())
    );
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
        format!("project\ndotfiles {user}\ndotfiles {user}\nstart\n")
    );
    // Before postCreateCommand, before the retried installer, and again
    // after it for postStartCommand; the ready target runs no hook.
    assert_eq!(
        fs::read_to_string(f.0.join("user-env-probes"))?,
        "probe\n".repeat(3)
    );
    assert!(!fs::read_to_string(&settings)?.contains("pendingHook"));
    Ok(())
}

#[test]
fn validates_the_dotfiles_url_before_running_workspace_hooks() -> Result<()> {
    let f = Fixture::new()?;
    let config = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&config)?;
    fs::write(
        config,
        format!("dotfiles:\n  repository: ./local-checkout\n{original}"),
    )?;
    let result = f.command("local").args(["provider", "list"]).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("invalid dotfiles repository"));
    Ok(())
}
