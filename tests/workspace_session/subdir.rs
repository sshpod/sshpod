//! Verify SSH Git targets that use a checkout subdirectory as the workspace.

use crate::Patch as _;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, ensure};

use super::{DEMO_REMOTE_CHECKOUT, Fixture, fixture_git, script, source::URL};

const ROOT_CONFIG: &str = r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"root-user","forwardPorts":[8099],"remoteEnv":{"MODE":"root"},"initializeCommand":"echo root >> \"$HOME/init\"","customizations":{"tool":{"from":"root"}}}"#;
/// Records where it runs and, once `$HOME/retarget` exists, points the
/// checkout's `current` link elsewhere.
const API_CONFIG: &str = r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"api-user","forwardPorts":[8080],"remoteEnv":{"MODE":"api","FOLDER":"${localWorkspaceFolder}","BASE":"${localWorkspaceFolderBasename}"},"initializeCommand":"pwd -P >> \"$HOME/init\"; [ ! -f \"$HOME/retarget\" ] || ln -sfn services/other ../../current","customizations":{"tool":{"from":"api"}}}"#;
const PLAIN_CONFIG: &str =
    r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer"}"#;

/// A repository whose root and `services/api` hold different Dev Container
/// configurations, plus `files` and `links`, behind a stateful Podman.
fn monorepo(files: &[(&str, &str)], links: &[(&str, &str)]) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    let project = f.0.join("project");
    fs::write(project.join(".devcontainer.json"), ROOT_CONFIG)?;
    for (path, contents) in [
        ("services/api/.devcontainer/devcontainer.json", API_CONFIG),
        ("services/other/.devcontainer.json", ROOT_CONFIG),
    ]
    .iter()
    .chain(files)
    {
        let path = project.join(path);
        fs::create_dir_all(path.parent().context("fixture file has no parent")?)?;
        fs::write(path, contents)?;
    }
    for (link, destination) in [("current", "services/api")].iter().chain(links) {
        symlink(destination, project.join(link))?;
    }
    fixture_git(&project, &["init", "-q", "-b", "main"])?;
    fixture_git(&project, &["add", "-A"])?;
    fixture_git(&project, &["commit", "--no-gpg-sign", "-qm", "Monorepo"])?;

    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        contents.split("workspaces:").next().unwrap_or_default(),
    )?;
    fs::create_dir(f.0.join("runtime"))?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    Ok(f)
}

fn command(f: &Fixture) -> Command {
    let mut command = f.command("remote");
    command
        .env("RUNTIME_HOME", f.0.join("runtime"))
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("project").display()),
        )
        .env("GIT_CONFIG_VALUE_0", URL);
    command
}

fn sshpod(f: &Fixture, args: &[&str]) -> Result<Output> {
    Ok(command(f).args(args).output()?)
}

fn up(f: &Fixture, subdir: &str) -> Result<Output> {
    sshpod(f, &["up", URL, "--provider", "remote", "--subdir", subdir])
}

fn success(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn failure(output: Output) -> Result<String> {
    ensure!(
        !output.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

fn checkout(f: &Fixture) -> PathBuf {
    f.0.join(".local/share/sshpod/workspaces")
        .join(DEMO_REMOTE_CHECKOUT)
}

/// The physical checkout path the provider reports, as a string.
fn physical(f: &Fixture, relative: &str) -> Result<String> {
    let path = fs::canonicalize(checkout(f))?.join(relative);
    Ok(path
        .to_str()
        .context("fixture path is not UTF-8")?
        .to_owned())
}

fn settings(f: &Fixture) -> Result<String> {
    Ok(fs::read_to_string(f.0.join("sshpod/config.yaml"))?)
}

fn retarget(link: &Path, destination: &str) -> Result<()> {
    fs::remove_file(link)?;
    Ok(symlink(destination, link)?)
}

#[test]
fn every_command_reads_the_subdirectory_configuration() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    // A failed discovery saves nothing, so a corrected retry may choose
    // another directory.
    let missing = failure(up(&f, "services/missing")?)?;
    assert!(
        missing.contains("\"services/missing\" is not a directory"),
        "{missing}"
    );
    assert_eq!(settings(&f)?, unbound);
    assert!(success(up(&f, "current/")?)?.contains("created and started"));

    let api = physical(&f, "services/api")?;
    let saved = settings(&f)?;
    assert!(saved.contains("subdir: current\n"), "{saved}");
    assert!(saved.contains("physicalSubdir: services/api\n"), "{saved}");
    let create = fs::read_to_string(f.0.join("runtime/create-args"))?;
    assert!(
        create.contains(&format!("type=bind,source={api},target=/work tree")),
        "{create}"
    );

    for args in [
        ["up", "demo", "--provider", "remote"].as_slice(),
        &["up", URL, "--provider", "remote", "--subdir", "current"],
    ] {
        assert!(success(sshpod(&f, args)?)?.contains("reused"));
    }
    let other = failure(up(&f, "services/other")?)?;
    assert!(
        other.contains("already uses subdirectory \"current\"") && other.contains("--name"),
        "{other}"
    );
    assert_eq!(settings(&f)?, saved);

    let status = success(sshpod(&f, &["status", "demo", "--provider", "remote"])?)?;
    assert!(status.contains("Subdirectory: current"), "{status}");
    assert!(status.contains("Remote user: api-user"), "{status}");
    let customizations = success(sshpod(
        &f,
        &["customizations", "demo", "--provider", "remote"],
    )?)?;
    assert!(
        customizations.contains("\"api\"") && !customizations.contains("\"root\""),
        "{customizations}"
    );
    for args in [
        ["exec", "demo", "--provider", "remote", "--", "true"].as_slice(),
        &["ssh", "demo", "--provider", "remote", "--start"],
    ] {
        let evidence = f.0.join("runtime/exec-args");
        if evidence.exists() {
            fs::remove_file(&evidence)?;
        }
        success(sshpod(&f, args)?)?;
        let exec = fs::read_to_string(f.0.join("runtime/exec-args"))?;
        for expected in [
            "api-user".to_owned(),
            "MODE=api".to_owned(),
            format!("FOLDER={api}"),
            "BASE=api".into(),
        ] {
            assert!(
                exec.lines().any(|line| line == expected),
                "{args:?}: {exec}"
            );
        }
    }

    fs::remove_file(f.0.join("runtime/create-args"))?;
    success(sshpod(&f, &["rebuild", "demo", "--provider", "remote"])?)?;
    let rebuilt = fs::read_to_string(f.0.join("runtime/create-args"))?;
    assert!(
        rebuilt.contains(&format!("type=bind,source={api},target=/work tree")),
        "{rebuilt}"
    );
    // Every up, reuse, and rebuild ran the subdirectory's host hook there.
    let init = fs::read_to_string(f.0.join("init"))?;
    assert_eq!(init.lines().count(), 4, "{init}");
    assert!(init.lines().all(|line| line == api), "{init}");
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    fs::remove_file(f.0.join("runtime/exec-args"))?;
    super::connect_configured_forward(command(&f).env("NETWORK_MODE", "bridge").args([
        "forward",
        "demo",
        "--provider",
        "remote",
    ]))?;
    let relay = fs::read_to_string(f.0.join("runtime/exec-args"))?;
    assert!(relay.contains("TCP-CONNECT:127.0.0.1:8080,"), "{relay}");
    assert!(relay.lines().any(|line| line == "api-user"), "{relay}");

    Ok(())
}

#[test]
fn refuses_a_retargeted_internal_link_until_it_is_restored() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let link = checkout(&f).join("current");
    retarget(&link, "services/other")?;
    for args in [
        ["up", "demo", "--provider", "remote"].as_slice(),
        &["exec", "demo", "--provider", "remote", "--", "true"],
        &["ssh", "demo", "--provider", "remote", "--start"],
        &["customizations", "demo", "--provider", "remote"],
        &["rebuild", "demo", "--provider", "remote"],
    ] {
        let error = failure(sshpod(&f, args)?)?;
        assert!(
            error.contains("now leads to \"services/other\""),
            "{args:?}: {error}"
        );
    }
    let forward = failure(
        command(&f)
            .env("NETWORK_MODE", "bridge")
            .args(["forward", "demo", "--provider", "remote", "8080"])
            .output()?,
    )?;
    assert!(
        forward.contains("now leads to \"services/other\""),
        "{forward}"
    );
    // Status reports the target even when its project cannot be read.
    success(sshpod(&f, &["status", "demo", "--provider", "remote"])?)?;

    retarget(&link, "services/api")?;
    success(sshpod(
        &f,
        &["exec", "demo", "--provider", "remote", "--", "true"],
    )?)?;

    // initializeCommand runs host code that may move the link itself.
    fs::write(f.0.join("retarget"), "")?;
    let moved = failure(sshpod(&f, &["up", "demo", "--provider", "remote"])?)?;
    assert!(moved.contains("now leads to \"services/other\""), "{moved}");
    Ok(())
}

#[test]
fn rejects_directories_outside_the_workspace_before_saving_anything() -> Result<()> {
    let f = monorepo(&[], &[("top", "."), ("meta", ".git"), ("up", "..")])?;
    let unbound = settings(&f)?;
    for value in [".git", "../x", "/srv/api", "a//b", "vendor/.git/x", ""] {
        let error = failure(up(&f, value)?)?;
        assert!(error.contains("invalid --subdir"), "{value:?}: {error}");
    }
    assert!(!checkout(&f).exists());
    let local = failure(sshpod(
        &f,
        &["up", "demo", "--provider", "local", "--subdir", "current"],
    )?)?;
    assert!(
        local.contains("--subdir requires a managed Git checkout"),
        "{local}"
    );
    for (value, message) in [
        ("top", "the checkout root itself"),
        ("meta", "Git metadata directory"),
        ("up", "outside the checkout"),
        ("current/missing", "\"current/missing\" is not a directory"),
    ] {
        let error = failure(up(&f, value)?)?;
        assert!(error.contains(message), "{value}: {error}");
    }
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    Ok(())
}

#[test]
fn compose_and_refused_settings_under_a_subdirectory_save_nothing() -> Result<()> {
    let f = monorepo(
        &[
            (
                "services/compose/.devcontainer.json",
                r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/app","initializeCommand":"echo compose >> \"$HOME/init\""}"#,
            ),
            (
                "services/compose/compose.yaml",
                "services:\n  app:\n    image: alpine\n",
            ),
            (
                "services/privileged/.devcontainer.json",
                r#"{"image":"alpine","privileged":true,"initializeCommand":"echo privileged >> \"$HOME/init\""}"#,
            ),
        ],
        &[],
    )?;
    let unbound = settings(&f)?;
    for (value, message) in [
        ("services/compose", "Docker Compose"),
        ("services/privileged", "privileged"),
    ] {
        let error = failure(up(&f, value)?)?;
        assert!(error.contains(message), "{value}: {error}");
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
    }
    success(up(&f, "current")?)?;
    Ok(())
}

#[test]
fn refuses_a_checkout_replaced_by_a_link() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let checkout = checkout(&f);
    let moved = checkout.with_file_name("moved");
    fs::rename(&checkout, &moved)?;
    symlink(&moved, &checkout)?;
    for args in [
        ["exec", "demo", "--provider", "remote", "--", "true"].as_slice(),
        &["up", "demo", "--provider", "remote"],
        &["ssh", "demo", "--provider", "remote", "--start"],
    ] {
        let error = failure(sshpod(&f, args)?)?;
        assert!(!error.contains("Delete the workspace"), "{error}");
        assert!(error.contains("symbolic link"), "{args:?}: {error}");
    }
    Ok(())
}

#[test]
fn reports_a_failed_resolution_transport() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let ssh = f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?.patch(
        "exec /bin/sh",
        "case \"$6\" in *sshpod-subdir*) exit 255 ;; esac\nexec /bin/sh",
    );
    script(&ssh, &shim)?;
    let error = failure(sshpod(
        &f,
        &["exec", "demo", "--provider", "remote", "--", "true"],
    )?)?;
    assert!(
        error.contains("could not use workspace subdirectory \"current\""),
        "{error}"
    );
    Ok(())
}

#[test]
fn mount_checks_apply_to_the_physical_directory() -> Result<()> {
    for (name, refusal) in [
        ("we,ird", Some("commas")),
        ("q\"uote", Some("double quotes")),
        ("line\nbreak", Some("control characters")),
        ("-lead", None),
        ("co:lon", None),
    ] {
        let config = format!("{name}/.devcontainer.json");
        let with_hook = PLAIN_CONFIG.patch(
            "\"image\":",
            "\"initializeCommand\":\"touch \\\"$HOME/init\\\"\",\"image\":",
        );
        let f = monorepo(&[(&config, &with_hook)], &[("nice", name)])?;
        let original = settings(&f)?;
        let output = up(&f, "nice")?;
        if let Some(message) = refusal {
            let error = failure(output)?;
            assert!(error.contains(message), "{name:?}: {error}");
            assert_eq!(settings(&f)?, original);
            assert!(!f.0.join("init").exists());
            success(up(&f, "current")?)?;
            continue;
        }
        success(output)?;
        let source = physical(&f, name)?;
        let create = fs::read_to_string(f.0.join("runtime/create-args"))?;
        assert!(
            create.contains(&format!("type=bind,source={source},target=/work tree")),
            "{create}"
        );
    }
    Ok(())
}

#[test]
fn delete_keeps_the_checkout_when_the_subdirectory_vanished() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    let checkout = checkout(&f);
    fs::remove_dir_all(checkout.join("services/api"))?;
    success(sshpod(&f, &["delete", "demo", "--provider", "remote"])?)?;
    assert!(checkout.join("services/other").is_dir());
    let saved = settings(&f)?;
    assert!(!saved.contains("subdir:"), "{saved}");
    Ok(())
}

#[test]
fn builds_relative_to_the_selected_configuration() -> Result<()> {
    let f = monorepo(
        &[
            (
                "services/build/.devcontainer/devcontainer.json",
                r#"{"build":{"dockerfile":"Dockerfile","context":".."}}"#,
            ),
            ("services/build/.devcontainer/Dockerfile", "FROM base\n"),
        ],
        &[],
    )?;
    let podman = include_str!("../fixtures/podman-lifecycle.sh").patch(
        "build) echo \"$IMAGE_ID\" ;;",
        "build) printf '%s\\n' \"$@\" > build-args; echo \"$IMAGE_ID\" ;;",
    );
    ensure!(
        podman.contains("build-args"),
        "fixture build branch changed"
    );
    script(&f.0.join("custom podman"), &podman)?;
    success(
        command(&f)
            .env("IMAGE_ID", "b".repeat(64))
            .args(["up", URL, "--provider", "remote"])
            .args(["--subdir", "services/build"])
            .output()?,
    )?;
    let build = fs::read_to_string(f.0.join("build-args"))?;
    let directory = physical(&f, "services/build")?;
    assert!(
        build.contains(&format!("{directory}/.devcontainer/Dockerfile")),
        "{build}"
    );
    assert!(
        build
            .lines()
            .any(|line| line == format!("{directory}/.devcontainer/..")),
        "{build}"
    );
    Ok(())
}

#[path = "subdir_regressions.rs"]
mod regressions;
#[path = "subdir_verification.rs"]
mod verification;
