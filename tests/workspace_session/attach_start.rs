//! Verify startup and local provisioning logs through the CLI.

use crate::Patch as _;
use std::{fs, os::unix::fs::PermissionsExt, process::Output};

use anyhow::{Context, Result, ensure};

use super::{Fixture, fixture_git, script};

fn lifecycle_fixture(config: &str) -> Result<Fixture> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    fs::write(f.0.join("project/.devcontainer.json"), config)?;
    Ok(f)
}

fn execute(f: &Fixture, provider: &str, command: &str, args: &[&str]) -> Result<Output> {
    Ok(f.command(provider)
        .env("IMAGE_LABEL", r#""{\"remoteUser\":\"attacher\"}""#)
        .args([command, "demo", "--provider", provider])
        .args(args)
        .output()?)
}

fn stdout(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn starts_a_stopped_target_and_skips_startup_for_a_ready_target() -> Result<()> {
    let f = lifecycle_fixture(
        r#"{
      "image": "alpine",
      "initializeCommand": "echo initialize >> ../trace",
      "waitFor": "initializeCommand",
      "postStartCommand": "test \"$FIXTURE_USER\" = attacher && echo start >> trace",
      "postAttachCommand": "test \"$FIXTURE_USER\" = attacher && echo attach >> trace; test \"$MODE\" = session"
    }"#,
    )?;
    stdout(execute(&f, "local", "up", &[])?)?;
    stdout(execute(&f, "local", "down", &[])?)?;
    assert!(!execute(&f, "local", "ssh", &[])?.status.success());
    for _ in 0..2 {
        stdout(execute(
            &f,
            "local",
            "ssh",
            &["--start", "--env", "MODE=session"],
        )?)?;
    }
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))?,
        "initialize\nstart\ninitialize\nstart\nattach\nattach\n"
    );
    let log = stdout(execute(&f, "local", "logs", &[])?)?;
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\nattacher\n"));
    assert_eq!(
        fs::read_to_string(f.0.join("image-operations"))?,
        "inspect alpine\n"
    );
    assert!(log.contains("Finished postStartCommand"));
    assert!(log.contains("Startup completed"));
    Ok(())
}

#[test]
fn warm_git_workspace_attach_uses_three_ssh_invocations() -> Result<()> {
    let f = lifecycle_fixture(r#"{"image":"alpine","shutdownAction":"none"}"#)?;
    f.configure_linux_ssh()?;
    let repo = f.0.join("project");
    fixture_git(&repo, &["init", "-q"])?;
    fixture_git(&repo, &["add", ".devcontainer.json"])?;
    fixture_git(&repo, &["commit", "--no-gpg-sign", "-qm", "Add workspace"])?;
    let url = "git@example.invalid:org/demo.git";
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    let (providers, _) = original
        .split_once("workspaces:")
        .context("missing workspace fixture")?;
    fs::write(&settings, providers)?;
    stdout(
        f.command("remote")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", repo.display()),
            )
            .env("GIT_CONFIG_VALUE_0", url)
            .args(["up", "demo", "--provider", "remote", "--repo", url])
            .output()?,
    )?;

    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?.patch(
        r#"exec /bin/sh -c "$6""#,
        r#"case "$6" in
    *"container inspect"*) echo inspect ;;
    *"sshpod-config"*) echo config ;;
    *"exec -i"*) echo attach ;;
    *) echo unexpected ;;
esac >> "$HOME/invocations"
exec /bin/sh -c "$6""#,
    );
    script(&ssh, &fixture)?;

    for options in [&[][..], &["--start"][..]] {
        fs::write(f.0.join("invocations"), "")?;
        stdout(execute(&f, "remote", "ssh", options)?)?;
        assert_eq!(
            fs::read_to_string(f.0.join("invocations"))?,
            "inspect\nconfig\nattach\n"
        );
    }
    Ok(())
}

#[test]
fn reports_initialize_command_exit_255_over_ssh() -> Result<()> {
    let f = lifecycle_fixture(r#"{"image":"alpine","initializeCommand":"exit 255"}"#)?;
    let failed = execute(&f, "remote", "up", &[])?;
    let error = String::from_utf8(failed.stderr)?;
    assert!(!failed.status.success());
    assert!(error.contains("initializeCommand failed"), "{error}");
    assert!(error.contains("exit status: 255"), "{error}");
    assert!(!error.contains("unreachable"), "{error}");
    Ok(())
}

#[test]
fn resumes_failed_setup_and_keeps_secret_hook_output_out_of_offline_logs() -> Result<()> {
    let f = lifecycle_fixture(
        r#"{
      "image": "alpine",
      "postCreateCommand": "printf '%s\\n' transient-hook-output >&2; test -f ready",
      "postAttachCommand": "touch attached"
    }"#,
    )?;
    let failed = execute(&f, "remote", "up", &[])?;
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)?.contains("transient-hook-output"));
    let ssh = f.0.join("ssh");
    let fixture_ssh = fs::read_to_string(&ssh)?;
    script(&ssh, "#!/bin/sh\nexit 255\n")?;
    let failed_log = stdout(execute(&f, "remote", "logs", &[])?)?;
    assert!(failed_log.contains("Running postCreateCommand"));
    assert!(failed_log.contains("postCreateCommand failed"));
    assert!(failed_log.contains("Startup failed"));
    assert!(!failed_log.contains("transient-hook-output"));
    let path = f.0.join("sshpod/logs/demo/remote.log");
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    script(&ssh, &fixture_ssh)?;
    fs::write(f.0.join("ready"), "")?;
    stdout(execute(&f, "remote", "ssh", &["--start"])?)?;
    assert!(f.0.join("attached").is_file());
    let resumed = stdout(execute(&f, "remote", "logs", &[])?)?;
    assert!(resumed.contains("Finished postCreateCommand"));
    assert!(!resumed.contains("Startup failed"));
    assert!(!resumed.contains("transient-hook-output"));
    Ok(())
}

#[test]
fn finds_the_log_of_a_first_start_that_failed_before_saving_the_workspace() -> Result<()> {
    let f =
        lifecycle_fixture(r#"{"image":"private-config-value","remoteUser":["sensitive-input"]}"#)?;
    let config = f.0.join("sshpod/config.yaml");
    let bindings = fs::read_to_string(&config)?;
    let (providers, _) = bindings
        .split_once("workspaces:")
        .ok_or_else(|| anyhow::anyhow!("missing workspace fixture"))?;
    fs::write(&config, providers)?;
    let result = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!result.status.success());
    assert!(!fs::read_to_string(config)?.contains("workspaces:"));
    let log = stdout(f.command("local").args(["logs", "demo"]).output()?)?;
    assert!(log.contains("Loading the Dev Container configuration"));
    assert!(log.contains("Could not parse the Dev Container configuration"));
    assert!(log.contains("Startup failed"));
    assert!(!log.contains("private-config-value"));
    assert!(!log.contains("sensitive-input"));
    Ok(())
}
