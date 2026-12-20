use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

fn test_directory(name: &str) -> std::path::PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("sshpod-cli-{}-{id}-{name}", process::id()))
}

#[test]
fn help_and_version_work_without_podman() -> anyhow::Result<()> {
    for (flag, expected) in [
        ("--help", "doctor"),
        ("-V", concat!("sshpod ", env!("CARGO_PKG_VERSION"), "\n")),
        (
            "--version",
            concat!("sshpod ", env!("SSHPOD_LONG_VERSION"), "\n"),
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .arg(flag)
            .env("PATH", "")
            .output()?;
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout)?;
        if flag == "--help" {
            assert!(stdout.contains(expected));
            assert!(!stdout.contains('\u{1b}'));
        } else {
            assert_eq!(stdout, expected);
        }
        assert_eq!(output.stderr, b"");
    }
    Ok(())
}

#[test]
fn exec_help_explains_interruption_without_a_terminal() -> anyhow::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .args(["exec", "--help"])
        .env("PATH", "")
        .output()?;
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout)?;
    assert!(help.contains("Podman older than 6.2"));
    assert!(help.contains("SIGINT or SIGTERM"));
    assert!(help.contains("can leave the command running in the container"));
    assert!(help.contains("signal the command's container PID"));
    assert_eq!(output.stderr, b"");
    Ok(())
}

#[test]
fn rejects_unbounded_or_invalid_forwarding_close_waits() -> anyhow::Result<()> {
    for invalid in ["0", "31", "-1", "unlimited"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .args(["forward", "demo", "--close-wait", invalid, "8080"])
            .env("PATH", "")
            .output()?;
        assert_eq!(output.status.code(), Some(2), "{invalid}");
    }
    Ok(())
}

#[test]
fn doctor_reports_missing_podman_on_stderr() -> anyhow::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .arg("doctor")
        .env("PATH", "")
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("install Podman"));
    assert!(stderr.contains("PATH"));
    Ok(())
}

#[test]
fn provider_add_list_and_delete_persist_configuration() -> anyhow::Result<()> {
    let directory = test_directory("providers");
    let config = directory.join("sshpod/config.yaml");
    let binary = env!("CARGO_BIN_EXE_sshpod");

    let added = Command::new(binary)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args([
            "provider",
            "add",
            "sandbox",
            "--type",
            "ssh",
            "--host",
            "sandbox",
            "--podman",
            "docker",
            "--ssh-arg=-A",
        ])
        .env("XDG_CONFIG_HOME", &directory)
        .output()?;
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    let contents = fs::read_to_string(&config)?;
    assert!(contents.contains("sandbox:"));
    assert!(contents.contains("host: sandbox"));
    assert!(contents.contains("podman: docker"));
    assert!(contents.contains("sshArgs:"));

    let added = Command::new(binary)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args([
            "provider",
            "add",
            "a-long-local-provider",
            "--type",
            "local",
        ])
        .env("XDG_CONFIG_HOME", &directory)
        .output()?;
    assert!(added.status.success());
    let listed = Command::new(binary)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(["provider", "list"])
        .env("XDG_CONFIG_HOME", &directory)
        .output()?;
    assert!(listed.status.success());
    let expected = format!(
        "{:<21}  {:<5}  {:<7}  {:<6}  DEFAULT  ALLOW\n{:<21}  {:<5}  {:<7}  {:<6}  -        \n{:<21}  {:<5}  {:<7}  {:<6}  -        \n",
        "NAME",
        "TYPE",
        "HOST",
        "PODMAN",
        "a-long-local-provider",
        "local",
        "-",
        "podman",
        "sandbox",
        "ssh",
        "sandbox",
        "docker"
    );
    assert_eq!(String::from_utf8(listed.stdout)?, expected);

    let deleted = Command::new(binary)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(["provider", "delete", "sandbox"])
        .env("XDG_CONFIG_HOME", &directory)
        .output()?;
    assert!(deleted.status.success());
    assert!(!fs::read_to_string(&config)?.contains("sandbox:"));
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn up_without_devcontainer_stops_before_podman_or_workspace_persistence() -> anyhow::Result<()> {
    let directory = test_directory("missing-devcontainer");
    let xdg = directory.join("xdg");
    let project = directory.join("project");
    let config = xdg.join("sshpod/config.yaml");
    fs::create_dir_all(
        config
            .parent()
            .ok_or_else(|| anyhow::anyhow!("config path has no parent"))?,
    )?;
    fs::create_dir_all(&project)?;
    fs::write(&config, "providers:\n  local:\n    type: local\n")?;

    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(["up", "demo"])
        .env("XDG_CONFIG_HOME", &xdg)
        .env("PATH", "")
        .current_dir(&project)
        .output()?;

    assert!(!output.status.success());
    assert_eq!(output.stdout, b"");
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("no Dev Container configuration found"));
    assert!(stderr.contains(".devcontainer/<folder>/devcontainer.json"));
    let persisted = fs::read_to_string(&config)?;
    assert!(!persisted.contains("workspaces:"));
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn up_persists_an_explicit_nested_devcontainer_selection() -> anyhow::Result<()> {
    let directory = test_directory("selected-devcontainer");
    let project = directory.join("project");
    let devcontainer = project.join(".devcontainer/rust/devcontainer.json");
    let binary_directory = directory.join("bin");
    let podman = binary_directory.join("podman");
    fs::create_dir_all(
        devcontainer.parent().ok_or_else(|| {
            anyhow::anyhow!("test Dev Container configuration path has no parent")
        })?,
    )?;
    fs::create_dir_all(&binary_directory)?;
    fs::write(&devcontainer, r#"{"image":"alpine"}"#)?;
    fs::write(
        &podman,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
    echo "podman version test"
elif [ "$1" = "container" ] && [ "$2" = "exists" ]; then
    exit 0
elif [ "$1" = "container" ] && [ "$2" = "inspect" ]; then
    echo '[{"Id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","State":{"Status":"running"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"local"}}}]'
else
    exit 64
fi
"#,
    )?;
    let mut permissions = fs::metadata(&podman)?.permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&podman, permissions)?;

    let xdg = directory.join("xdg");
    let config = xdg.join("sshpod/config.yaml");
    fs::create_dir_all(
        config
            .parent()
            .ok_or_else(|| anyhow::anyhow!("config path has no parent"))?,
    )?;
    fs::write(&config, "providers:\n  local:\n    type: local\n")?;
    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args([
            "up",
            "demo",
            "--config",
            ".devcontainer/rust/devcontainer.json",
        ])
        .env("XDG_CONFIG_HOME", &xdg)
        .env("PATH", &binary_directory)
        .current_dir(&project)
        .output()?;

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let persisted = fs::read_to_string(&config)?;
    assert!(persisted.contains("workspaces:"));
    assert!(persisted.contains("devcontainer: .devcontainer/rust/devcontainer.json"));
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn provider_edits_preserve_the_optional_agent_release_source() -> anyhow::Result<()> {
    let directory = test_directory("companion-config");
    let config = directory.join("sshpod/config.yaml");
    let parent = config
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing config parent"))?;
    fs::create_dir_all(parent)?;
    fs::write(&config, "sshpodAgent:\n  releaseDir: /opt/agent-releases\n")?;
    let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
        .args(["provider", "add", "local-fixture", "--type", "local"])
        .env("XDG_CONFIG_HOME", &directory)
        .output()?;
    let contents = fs::read_to_string(config);
    fs::remove_dir_all(directory)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let contents = contents?;
    assert!(contents.contains("sshpodAgent:"));
    assert!(contents.contains("releaseDir: /opt/agent-releases"));
    assert!(contents.contains("local-fixture:"));
    Ok(())
}
