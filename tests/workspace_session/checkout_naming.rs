//! Verify how SSH Git checkouts choose their directory name.

use crate::Patch as _;
use std::{fmt::Write, fs, path::PathBuf, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{
    DEMO_REMOTE, DEMO_REMOTE_CHECKOUT, Fixture, fixture_git,
    naming::{assert_running_as, container_count},
    script,
    source::{URL, git_fixture},
};

/// Containers answer only at the legacy name of the `a.b`/`a-b` pair, owned
/// by the workspace written to `$HOME/owner`.
const OWNER_PODMAN: &str = r#"#!/bin/sh
case "$1 $2" in
'container exists') [ "$3" = sshpod-a-b-remote ] && [ -f "$HOME/owner" ];;
'container inspect')
 case "$4" in *NetworkMode*) printf '{"NetworkMode":"bridge"}'; exit 0;; esac
 [ "$5" = sshpod-a-b-remote ] && [ -f "$HOME/owner" ] || exit 125
 printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"%s","sshpod.provider":"remote"}}}]' "$CID" "$(cat "$HOME/owner")";;
*) exit 99;;
esac
"#;

pub(super) fn settings(f: &Fixture) -> PathBuf {
    f.0.join("sshpod/config.yaml")
}

pub(super) fn checkouts(f: &Fixture) -> PathBuf {
    f.0.join(".local/share/sshpod/workspaces")
}

/// Bind workspaces to the Git source the way an earlier release did, without
/// recorded names.
pub(super) fn legacy_bindings(f: &Fixture, workspaces: &[&str]) -> Result<String> {
    let mut config = fs::read_to_string(settings(f))?;
    config.push_str("workspaces:\n");
    for workspace in workspaces {
        write!(
            config,
            "  {workspace}:\n    targets:\n      remote:\n        source: '{URL}'\n        gitRef: topic\n"
        )?;
    }
    fs::write(settings(f), &config)?;
    Ok(config)
}

pub(super) fn remote(f: &Fixture, args: &[&str]) -> Result<Output> {
    Ok(f.command("remote")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("project").display()),
        )
        .env("GIT_CONFIG_VALUE_0", URL)
        .args(args)
        .output()?)
}

pub(super) fn succeed(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn status_source(f: &Fixture, workspace: &str) -> Result<String> {
    let output = succeed(remote(
        f,
        &[
            "status",
            workspace,
            "--provider",
            "remote",
            "--output",
            "json",
        ],
    )?)?;
    let status: Value = serde_json::from_str(&output)?;
    status
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .context("missing status source")
}

#[test]
fn legacy_checkout_is_reused_and_recorded() -> Result<()> {
    let f = git_fixture()?;
    let config = legacy_bindings(&f, &["demo"])?;
    succeed(remote(&f, &["up", "demo", "--provider", "remote"])?)?;
    let legacy = checkouts(&f).join("demo-remote");
    assert!(legacy.join(".devcontainer.json").is_file());
    assert!(!checkouts(&f).join(DEMO_REMOTE_CHECKOUT).exists());
    assert!(fs::read_to_string(settings(&f))?.contains("checkout: demo-remote\n"));

    fs::write(legacy.join("work-in-progress"), "keep")?;
    fs::write(settings(&f), &config)?;
    succeed(remote(&f, &["up", "demo", "--provider", "remote"])?)?;
    assert_eq!(fs::read_to_string(legacy.join("work-in-progress"))?, "keep");
    assert!(!checkouts(&f).join(DEMO_REMOTE_CHECKOUT).exists());
    Ok(())
}

#[test]
fn new_binding_records_the_hashed_checkout_and_container_name() -> Result<()> {
    let f = git_fixture()?;
    succeed(remote(
        &f,
        &["up", URL, "--provider", "remote", "--ref", "topic"],
    )?)?;
    assert!(
        checkouts(&f)
            .join(DEMO_REMOTE_CHECKOUT)
            .join(".devcontainer.json")
            .is_file()
    );
    assert!(!checkouts(&f).join("demo-remote").exists());
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("checkout: {DEMO_REMOTE_CHECKOUT}\n")),
        "{saved}"
    );
    assert!(
        saved.contains(&format!("containerName: {DEMO_REMOTE}\n")),
        "{saved}"
    );
    Ok(())
}

#[test]
fn deleted_legacy_checkout_is_cloned_again_for_the_surviving_legacy_container() -> Result<()> {
    let f = git_fixture()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    let config = legacy_bindings(&f, &["demo"])?;
    succeed(remote(&f, &["up", "demo", "--provider", "remote"])?)?;
    // Model the container an earlier release created under the legacy name.
    let container = f.0.join("containers").join(format!("{:064x}", 1));
    fs::write(container.join("name"), "sshpod-demo-remote\n")?;
    let legacy = checkouts(&f).join("demo-remote");
    fs::remove_dir_all(&legacy)?;
    fs::write(settings(&f), &config)?;

    let resumed = succeed(remote(&f, &["up", "demo", "--provider", "remote"])?)?;
    assert!(
        resumed.contains("reused on provider \"remote\" (sshpod-demo-remote)"),
        "{resumed}"
    );
    assert!(legacy.join(".devcontainer.json").is_file());
    assert!(!checkouts(&f).join(DEMO_REMOTE_CHECKOUT).exists());
    assert_running_as(&container, "sshpod-demo-remote")?;
    assert_eq!(container_count(&f)?, 1);
    let saved = fs::read_to_string(settings(&f))?;
    for record in [
        "checkout: demo-remote\n",
        "containerName: sshpod-demo-remote\n",
    ] {
        assert!(saved.contains(record), "{saved}");
    }
    Ok(())
}

#[test]
fn overlong_checkout_path_component_is_rejected_before_cloning() -> Result<()> {
    let f = git_fixture()?;
    legacy_bindings(&f, &["demo"])?;
    // The provider reports a home directory with a 256-byte component; every
    // other remote command is logged and runs locally.
    let home = format!("/home/{}", "h".repeat(256));
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.patch(
            "exec /bin/sh",
            &format!(
                "printf '%s\\n' \"$6\" >> \"$HOME/remote-commands\"\ncase \"$6\" in *sshpod-start-directory*) printf '%s\\0' '{home}'; exit 0 ;; esac\nexec /bin/sh"
            ),
        ),
    )?;
    let before = fs::read(settings(&f))?;

    let output = remote(&f, &["up", "demo", "--provider", "remote"])?;
    ensure!(!output.status.success(), "unexpected success");
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("has a name longer than 255 bytes"),
        "{error}"
    );
    let commands = fs::read_to_string(f.0.join("remote-commands"))?;
    let destination = format!("{home}/.local/share/sshpod/workspaces/demo-remote");
    assert!(
        commands
            .lines()
            .any(|command| command == format!("test -e {destination}")),
        "{commands}"
    );
    assert!(
        !commands
            .lines()
            .any(|command| command.starts_with("mkdir ") || command.contains("sshpod-clone")),
        "{commands}"
    );
    assert!(!checkouts(&f).exists());
    assert_eq!(fs::read(settings(&f))?, before);
    Ok(())
}

#[test]
fn ambiguous_legacy_checkouts_follow_the_container_owner() -> Result<()> {
    let f = git_fixture()?;
    script(&f.0.join("custom podman"), OWNER_PODMAN)?;
    legacy_bindings(&f, &["a.b", "a-b"])?;
    let before = fs::read(settings(&f))?;
    for action in ["status", "up"] {
        let output = remote(&f, &[action, "a-b", "--provider", "remote"])?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        for expected in [
            "\"a-b\" on provider \"remote\"",
            "\"a.b\" on provider \"remote\"",
            "none of them has a container",
            "sshpod delete",
        ] {
            assert!(error.contains(expected), "{action}: {error}");
        }
    }
    assert!(!checkouts(&f).exists());
    assert_eq!(fs::read(settings(&f))?, before);

    fs::write(f.0.join("owner"), "a.b")?;
    let root = checkouts(&f);
    assert_eq!(
        status_source(&f, "a.b")?,
        root.join("a-b-remote").display().to_string()
    );
    assert_eq!(
        status_source(&f, "a-b")?,
        root.join("a-b-remote.49edf62220f458b6712e0db7")
            .display()
            .to_string()
    );
    Ok(())
}

#[test]
fn absolute_ssh_sources_keep_their_path() -> Result<()> {
    let f = Fixture::new()?;
    succeed(
        f.command("remote")
            .args(["up", "demo", "--provider", "remote"])
            .output()?,
    )?;
    assert_eq!(
        status_source(&f, "demo")?,
        f.0.join("project").display().to_string()
    );
    assert!(!fs::read_to_string(settings(&f))?.contains("checkout:"));
    Ok(())
}

#[test]
fn rebuild_uses_the_resolved_legacy_checkout() -> Result<()> {
    let f = git_fixture()?;
    let project = f.0.join("project");
    fixture_git(&project, &["checkout", "-q", "topic"])?;
    fs::write(
        project.join(".devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree"}"#,
    )?;
    fixture_git(
        &project,
        &["commit", "--no-gpg-sign", "-qam", "Use the image user"],
    )?;
    fixture_git(&project, &["checkout", "-q", "main"])?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    let config = legacy_bindings(&f, &["demo"])?;
    succeed(remote(&f, &["up", "demo", "--provider", "remote"])?)?;
    fs::write(settings(&f), &config)?;

    succeed(remote(&f, &["rebuild", "demo", "--provider", "remote"])?)?;
    let arguments = fs::read_to_string(f.0.join("create-args"))?;
    let legacy = checkouts(&f).join("demo-remote").display().to_string();
    assert!(
        arguments
            .lines()
            .any(|argument| argument.contains(&format!("source={legacy},"))),
        "{arguments}"
    );
    assert!(!arguments.contains(DEMO_REMOTE_CHECKOUT), "{arguments}");
    let saved = fs::read_to_string(settings(&f))?;
    assert!(saved.contains("checkout: demo-remote\n"), "{saved}");
    assert!(
        saved.contains(&format!("containerName: {DEMO_REMOTE}\n")),
        "{saved}"
    );
    Ok(())
}
