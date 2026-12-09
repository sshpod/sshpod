//! Verify how new SSH targets select and retain a Git ref.

use std::{fs, process::Output};

use anyhow::{Result, ensure};

use super::{Fixture, fixture_git};

const URL: &str = "git@example.invalid:org/demo.git";

fn git_fixture() -> Result<Fixture> {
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
    fixture_git(&project, &["tag", "v1.0.0"])?;
    fixture_git(&project, &["checkout", "-q", "main"])?;

    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        contents.split("workspaces:").next().unwrap_or_default(),
    )?;
    Ok(f)
}

fn up_at_ref(f: &Fixture, reference: Option<&str>, name: Option<&str>) -> Result<Output> {
    let mut command = f.command("remote");
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("project").display()),
        )
        .env("GIT_CONFIG_VALUE_0", URL)
        .args(["up", URL, "--provider", "remote"]);
    if let Some(reference) = reference {
        command.args(["--ref", reference]);
    }
    if let Some(name) = name {
        command.args(["--name", name]);
    }
    Ok(command.output()?)
}

#[test]
fn positional_git_url_selects_the_ref_before_reading_the_dev_container() -> Result<()> {
    let f = git_fixture()?;
    let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
    for reference in ["../bad", "missing"] {
        let result = up_at_ref(&f, Some(reference), None)?;
        assert!(!result.status.success());
        assert!(!checkout.exists());
    }
    let result = up_at_ref(&f, Some("topic"), None)?;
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
    assert!(!up_at_ref(&f, Some("main"), None)?.status.success());
    assert_eq!(
        fs::read_to_string(checkout.join("work-in-progress"))?,
        "keep"
    );
    Ok(())
}

#[test]
fn checks_out_tags_and_commit_ids_with_a_workspace_name_override() -> Result<()> {
    for select_tag in [true, false] {
        let f = git_fixture()?;
        let commit = fixture_git(&f.0.join("project"), &["rev-parse", "topic"])?;
        let reference = if select_tag { "v1.0.0" } else { &commit };
        let mock = f.0.join("custom podman");
        let fixture = fs::read_to_string(&mock)?.replace(
            r#""sshpod.workspace":"demo""#,
            r#""sshpod.workspace":"review""#,
        );
        super::script(&mock, &fixture)?;
        let result = up_at_ref(&f, Some(reference), Some("review"))?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let checkout = f.0.join(".local/share/sshpod/workspaces/review-remote");
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, commit);
        assert_eq!(fixture_git(&checkout, &["branch", "--show-current"])?, "");
        assert!(
            !f.0.join(".local/share/sshpod/workspaces/demo-remote")
                .exists()
        );
    }
    Ok(())
}

#[test]
fn honors_git_branch_names_and_qualified_refs() -> Result<()> {
    for reference in ["feature/café", "refs/heads/topic"] {
        let f = git_fixture()?;
        fixture_git(&f.0.join("project"), &["branch", "feature/café", "topic"])?;
        let result = up_at_ref(&f, Some(reference), None)?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
        assert_eq!(
            fixture_git(&checkout, &["branch", "--show-current"])?,
            reference.trim_start_matches("refs/heads/")
        );
    }
    Ok(())
}

#[test]
fn refuses_to_reuse_a_ref_checkout_without_the_original_ref() -> Result<()> {
    let f = git_fixture()?;
    assert!(!up_at_ref(&f, Some("main"), None)?.status.success());
    let output = up_at_ref(&f, None, None)?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("repeat the original --ref"));
    Ok(())
}

#[test]
fn cleans_failed_or_abandoned_checkout_staging() -> Result<()> {
    let f = git_fixture()?;
    let path = f.0.join(".local/share/sshpod/workspaces");
    let result = up_at_ref(&f, Some("0000000000000000000000000000000000000000"), None)?;
    assert!(!result.status.success());
    assert!(!path.join("demo-remote").exists());
    let mut files = fs::read_dir(&path)?;
    let lock = files
        .next()
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("clone lock missing"))?
        .file_name();
    assert!(files.next().is_none());
    let abandoned = path.join(lock).with_extension("stage.abandoned");
    fs::create_dir(&abandoned)?;
    super::script(&f.0.join("mv"), "#!/bin/sh\nexit 97\n")?;
    assert!(!up_at_ref(&f, Some("topic"), None)?.status.success());
    assert!(!abandoned.exists());
    assert_eq!(fs::read_dir(path)?.count(), 1);
    Ok(())
}

#[test]
fn starts_the_same_workspace_on_local_and_ssh_providers() -> Result<()> {
    let f = git_fixture()?;
    let project = f.0.join("project");
    fixture_git(&project, &["checkout", "-q", "topic"])?;
    fixture_git(&project, &["remote", "add", "origin", URL])?;
    let podman = include_str!("../fixtures/podman-lifecycle.sh").replace(
        "cd \"$HOME\"",
        "mkdir -p \"$HOME/$TARGET-runtime\"\ncd \"$HOME/$TARGET-runtime\"",
    );
    super::script(&f.0.join("custom podman"), &podman)?;
    let run = |target, args: &[&str]| {
        f.command(target)
            .current_dir(&project)
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", project.display()),
            )
            .env("GIT_CONFIG_VALUE_0", URL)
            .args(args)
            .output()
    };
    let success = |output: Output| -> Result<String> {
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };

    assert!(
        success(run("local", &["up", "demo", "--provider", "local"])?)?
            .contains("created and started on provider \"local\"")
    );
    assert!(success(run("local", &["up", "demo"])?)?.contains("reused on provider \"local\""));

    assert!(
        success(run(
            "remote",
            &["up", "demo", "--provider", "remote", "--ref", "topic"]
        )?)?
        .contains("created and started on provider \"remote\"")
    );
    let checkout = f.0.join(".local/share/sshpod/workspaces/demo-remote");
    assert_eq!(
        fixture_git(&checkout, &["branch", "--show-current"])?,
        "topic"
    );
    assert!(checkout.join(".devcontainer.json").is_file());

    let ambiguous = run("local", &["up", "demo"])?;
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8(ambiguous.stderr)?.contains("multiple providers; use --provider"));

    let config = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&config)?;
    fs::write(
        &config,
        contents.replacen("---\n", "---\ndefaultProvider: remote\n", 1),
    )?;
    assert!(success(run("remote", &["up", "demo"])?)?.contains("reused on provider \"remote\""));
    assert!(
        success(run("local", &["status", "demo", "--provider", "local"])?)?
            .contains("State: running")
    );
    assert!(
        success(run("remote", &["status", "demo", "--provider", "remote"])?)?
            .contains("State: running")
    );
    Ok(())
}
