//! Verify how new SSH targets select and retain a Git ref.

use std::fs;

use anyhow::{Result, ensure};

use super::{Fixture, fixture_git};

#[test]
fn positional_git_url_selects_the_ref_before_reading_the_dev_container() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    let project = f.0.join("project");
    let config = project.join(".devcontainer.json");
    let valid_config = fs::read(&config)?;
    fs::remove_file(&config)?;
    fixture_git(&project, &["init", "-q", "-b", "main"])?;
    let commit = |message| {
        fixture_git(
            &project,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-qm",
                message,
            ],
        )
    };
    commit("Default branch has no configuration")?;
    fixture_git(&project, &["checkout", "-qb", "topic"])?;
    fs::write(&config, valid_config)?;
    fixture_git(&project, &["add", ".devcontainer.json"])?;
    commit("Add Dev Container on topic")?;
    fixture_git(&project, &["checkout", "-q", "main"])?;

    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        contents.split("workspaces:").next().unwrap_or_default(),
    )?;
    let url = "https://example.invalid/demo.git";
    let run = |reference| {
        f.command("remote")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", project.display()),
            )
            .env("GIT_CONFIG_VALUE_0", url)
            .args(["up", url, "--provider", "remote", "--ref", reference])
            .output()
    };
    let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
    for reference in ["../bad", "missing"] {
        let result = run(reference)?;
        assert!(!result.status.success());
        assert!(!checkout.exists());
    }
    let result = run("topic")?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fixture_git(&checkout, &["branch", "--show-current"])?,
        "topic"
    );
    fs::write(checkout.join("work-in-progress"), "keep")?;
    let retry = f
        .command("remote")
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert!(!run("main")?.status.success());
    assert_eq!(
        fs::read_to_string(checkout.join("work-in-progress"))?,
        "keep"
    );
    Ok(())
}
