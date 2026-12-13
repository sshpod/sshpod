use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "live/app_port.rs"]
mod app_port;
#[path = "live/capabilities.rs"]
mod capabilities;
#[path = "live/compose.rs"]
mod compose;
#[path = "live/network.rs"]
mod network;
#[path = "live/override_command.rs"]
mod override_command;
#[cfg(target_os = "linux")]
#[path = "live/purge.rs"]
mod purge;
#[path = "live/secrets.rs"]
mod secrets;
#[path = "live/security_options.rs"]
mod security_options;

/// Removes only containers whose full IDs it verified to be managed by
/// sshpod for one of this test's workspaces on the local provider, never a
/// container by name.
struct Cleanup {
    workspace: String,
    /// Further workspaces this test creates.
    shared: Vec<String>,
    directory: std::path::PathBuf,
}

impl Cleanup {
    /// The verified ID of this test's only workspace container.
    fn id(&self) -> anyhow::Result<String> {
        let mut containers = self.containers().into_iter();
        match (containers.next(), containers.next()) {
            (Some(id), None) => Ok(id),
            _ => anyhow::bail!("expected exactly one verified workspace container"),
        }
    }

    /// The containers this test's configuration recorded, by verified ID.
    fn containers(&self) -> Vec<String> {
        let Ok(settings) = fs::read_to_string(self.directory.join("xdg/sshpod/config.yaml")) else {
            return Vec::new();
        };
        settings
            .lines()
            .filter_map(|line| line.trim().strip_prefix("containerName: "))
            .filter_map(|name| self.verified(name.trim_matches('\'')))
            .collect()
    }

    fn verified(&self, name: &str) -> Option<String> {
        let output = Command::new("podman")
            .args([
                "container",
                "inspect",
                "--format",
                r#"{{.Id}} {{index .Config.Labels "sshpod.managed"}} {{index .Config.Labels "sshpod.provider"}} {{index .Config.Labels "sshpod.workspace"}}"#,
                name,
            ])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let inspection = String::from_utf8(output.stdout).ok()?;
        let fields = inspection.split_whitespace().collect::<Vec<_>>();
        let [id, "true", "local", workspace] = fields.as_slice() else {
            return None;
        };
        let owned = std::iter::once(&self.workspace)
            .chain(&self.shared)
            .any(|own| own == workspace);
        (owned && id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| (*id).to_owned())
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for id in self.containers() {
            let _result = Command::new("podman")
                .args(["rm", "--force", "--", &id])
                .output();
        }
        let _result = fs::remove_dir_all(&self.directory);
    }
}

fn run(binary: &str, xdg: &Path, directory: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new(binary)
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(args)
        .env("XDG_CONFIG_HOME", xdg)
        .current_dir(directory)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "sshpod {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).map_err(Into::into)
}

#[test]
#[ignore = "requires a working local Podman runtime and the Alpine image or network access"]
fn local_image_workspace_vertical_slice() -> anyhow::Result<()> {
    let fixture = fixture()?;
    let workspace = fixture.workspace.clone();
    let xdg = fixture.directory.join("xdg");
    let project = fixture.directory.join("project");
    let devcontainer = project.join(".devcontainer/devcontainer.json");
    fs::write(
        &devcontainer,
        r#"{
            // Exercise JSONC and a lifecycle command.
            "image": "docker.io/library/alpine:latest",
            "onCreateCommand": "cat gitconfig.fixture > ~/.gitconfig && echo create >> history",
            "postCreateCommand": ["test", "-f", "continue"],
            "postStartCommand": "echo start >> history"
        }"#,
    )?;
    let binary = env!("CARGO_BIN_EXE_sshpod");

    run(
        binary,
        &xdg,
        &project,
        &["provider", "add", "local", "--type", "local"],
    )?;
    let gitconfig = "[user]\n signingkey = ssh-ed25519 fixture-public\n[gpg \"ssh\"]\n program = /usr/bin/ssh-keygen\n allowedSignersFile = ~/.config/git/signers\n";
    fs::write(project.join("gitconfig.fixture"), gitconfig)?;
    let err = run(binary, &xdg, &project, &["up", &workspace])
        .err()
        .ok_or_else(|| anyhow::anyhow!("hook should fail"))?;
    assert!(err.to_string().contains("postCreateCommand"));
    assert!(run(binary, &xdg, &project, &["status", &workspace])?.contains("Setup: incomplete"));
    fs::write(project.join("continue"), "")?;
    run(binary, &xdg, &project, &["up", &workspace])?;
    run(binary, &xdg, &project, &["up", &workspace])?;
    assert_eq!(
        fs::read_to_string(project.join("history"))?,
        "create\nstart\n"
    );
    let directory = run(binary, &xdg, &project, &["exec", &workspace, "--", "pwd"])?;
    assert_eq!(directory.trim(), format!("/workspaces/{workspace}"));
    assert_eq!(
        run(
            binary,
            &xdg,
            &project,
            &["exec", &workspace, "--", "printf", "%s", "two words"]
        )?,
        "two words"
    );
    let listed = run(binary, &xdg, &project, &[])?;
    anyhow::ensure!(listed.contains(&format!("{workspace}\tlocal\trunning:local")));
    run(binary, &xdg, &project, &["down", &workspace])?;
    assert!(run(binary, &xdg, &project, &["status", &workspace])?.contains("State: exited"));
    run(binary, &xdg, &project, &["up", &workspace])?;
    assert_eq!(
        fs::read_to_string(project.join("history"))?,
        "create\nstart\nstart\n"
    );
    assert_eq!(
        run(
            binary,
            &xdg,
            &project,
            &["exec", &workspace, "--", "sh", "-c", "cat ~/.gitconfig"]
        )?,
        gitconfig
    );
    Ok(())
}

#[test]
#[ignore = "requires a working local Podman runtime and the Alpine image or network access"]
fn profile_path_is_visible_to_hooks_and_sessions() -> anyhow::Result<()> {
    let fixture = fixture()?;
    let workspace = fixture.workspace.as_str();
    let xdg = fixture.directory.join("xdg");
    let project = fixture.directory.join("project");
    fs::write(
        project.join(".devcontainer/Containerfile"),
        concat!(
            "FROM docker.io/library/alpine:latest\n",
            "RUN mkdir -p /opt/tool/bin \\\n",
            " && printf '#!/bin/sh\\necho tool-ok\\n' > /opt/tool/bin/sshpod-live-tool \\\n",
            " && chmod 755 /opt/tool/bin/sshpod-live-tool \\\n",
            " && printf 'export PATH=\"/opt/tool/bin:$PATH\"\\nexport PROFILE_VALUE=\"from profile\"\\n' > /etc/profile.d/sshpod-live.sh\n",
        ),
    )?;
    fs::write(
        project.join(".devcontainer/devcontainer.json"),
        r#"{
            "build": {"dockerfile": "Containerfile"},
            "userEnvProbe": "loginShell",
            "postCreateCommand": "sshpod-live-tool > hook-output && printf '%s' \"$PROFILE_VALUE\" >> hook-output"
        }"#,
    )?;
    let cli = |args: &[&str]| run(env!("CARGO_BIN_EXE_sshpod"), &xdg, &project, args);
    cli(&["provider", "add", "local", "--type", "local"])?;
    cli(&["up", workspace])?;
    assert_eq!(
        fs::read_to_string(project.join("hook-output"))?,
        "tool-ok\nfrom profile"
    );
    assert_eq!(
        cli(&["exec", workspace, "--", "sshpod-live-tool"])?,
        "tool-ok\n"
    );
    Ok(())
}

fn fixture() -> anyhow::Result<Cleanup> {
    fixture_in(None)
}

fn fixture_in(parent: Option<&Path>) -> anyhow::Result<Cleanup> {
    let mut command = Command::new("mktemp");
    command.arg("-d");
    if let Some(parent) = parent {
        command.arg(parent.join(".sshpod-selinux.XXXXXXXXXX"));
    }
    let temp = command.output()?;
    anyhow::ensure!(temp.status.success(), "could not create test directory");
    let directory = PathBuf::from(String::from_utf8(temp.stdout)?.trim());
    let suffix = directory
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid temporary directory"))?;
    let workspace = format!("live-{}", suffix.to_ascii_lowercase().replace('.', "-"));
    fs::create_dir_all(directory.join("project/.devcontainer"))?;
    Ok(Cleanup {
        workspace,
        shared: Vec::new(),
        directory,
    })
}

#[test]
#[ignore = "requires an SELinux-enforcing host, rootless Podman, and Alpine or network access"]
fn selinux_default_mount_runs_hooks() -> anyhow::Result<()> {
    if !fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|value| value.trim() == "1") {
        eprintln!("skipping SELinux test: host is not SELinux enforcing");
        return Ok(());
    }
    let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && home.is_dir())
    else {
        eprintln!("skipping SELinux test: HOME is not an existing absolute directory");
        return Ok(());
    };
    if !Command::new("podman")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
    {
        eprintln!("skipping SELinux test: Podman is not installed");
        return Ok(());
    }
    let mut fixture = fixture_in(Some(&home))?;
    let workspace = fixture.workspace.clone();
    let second = format!("{workspace}-shared");
    fixture.shared.push(second.clone());
    let project = fixture.directory.join("project");
    let xdg = fixture.directory.join("xdg");
    fs::write(project.join("payload"), "shared checkout\n")?;
    fs::write(
        project.join(".devcontainer/postcreate.sh"),
        "cat payload > hook-read\n",
    )?;
    fs::write(
        project.join(".devcontainer/devcontainer.json"),
        r#"{
        "image":"docker.io/library/alpine:latest",
        "postCreateCommand":["sh",".devcontainer/postcreate.sh"]
    }"#,
    )?;
    let cli = |args: &[&str]| run(env!("CARGO_BIN_EXE_sshpod"), &xdg, &project, args);
    cli(&["provider", "add", "local", "--type", "local"])?;
    cli(&["up", &workspace, "--provider", "local"])?;
    assert_eq!(
        fs::read_to_string(project.join("hook-read"))?,
        "shared checkout\n"
    );
    fs::remove_file(project.join("hook-read"))?;
    cli(&["up", &second, "--provider", "local"])?;
    assert_eq!(
        fs::read_to_string(project.join("hook-read"))?,
        "shared checkout\n"
    );
    // A private relabel for the second container would revoke the first's access.
    for name in [&workspace, &second] {
        assert_eq!(
            cli(&["exec", name, "--", "cat", "payload"])?,
            "shared checkout\n"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires rootless Linux Podman with Alpine and subordinate UID/GID mappings"]
fn dockerfile_target_user_environment_and_drift() -> anyhow::Result<()> {
    let fixture = fixture()?;
    let workspace = fixture.workspace.as_str();
    let xdg = fixture.directory.join("xdg");
    let project = fixture.directory.join("project");
    let dockerfile = project.join(".devcontainer/Containerfile");
    fs::write(
        &dockerfile,
        "FROM docker.io/library/alpine:latest AS dev\nARG TEXT\nENV BUILD_TEXT=$TEXT\nFROM scratch AS unused\n",
    )?;
    let uid = Command::new("id").arg("-u").output()?;
    anyhow::ensure!(uid.status.success());
    let uid = String::from_utf8(uid.stdout)?.trim().to_owned();
    let config = serde_json::json!({"build":{"dockerfile":"Containerfile","target":"dev","args":{"TEXT":"two words"}},
        "runArgs":["--userns=keep-id"], "containerUser":"0","remoteUser":uid,"workspaceFolder":"/work",
        "workspaceMount":"type=bind,source=${localWorkspaceFolder},target=/work",
        "containerEnv":{"PROJECT":"${localWorkspaceFolderBasename}"},
        "remoteEnv":{"CHECK":"${containerEnv:BUILD_TEXT}/${containerEnv:PROJECT}"}});
    fs::write(
        project.join(".devcontainer/devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    let binary = env!("CARGO_BIN_EXE_sshpod");
    let cli = |args: &[&str]| run(binary, &xdg, &project, args);
    cli(&["provider", "add", "local", "--type", "local"])?;
    cli(&["up", workspace])?;
    // util-linux script gives all three descriptors a terminal while retaining
    // the command's exit status. This test already targets rootless Linux.
    let terminal = Command::new("script")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(["-qec", r#""$SSHPOD_BIN" exec "$SSHPOD_TEST_WORKSPACE" -- sh -c 'test -t 0 && test -t 1 && test -t 2 && exit 23'"#, "/dev/null"])
        .env("SSHPOD_BIN",binary).env("SSHPOD_TEST_WORKSPACE",workspace)
        .env("XDG_CONFIG_HOME",&xdg).current_dir(&project).output()?;
    assert_eq!(
        terminal.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&terminal.stdout)
    );
    let result = cli(&[
        "exec",
        workspace,
        "--",
        "sh",
        "-c",
        r#"printf '%s:%s:%s' "$(id -u)" "$PWD" "$CHECK"; touch fixture-write"#,
    ])?;
    assert_eq!(result, format!("{uid}:/work:two words/project"));
    assert!(project.join("fixture-write").is_file());
    cli(&["up", workspace])?;
    fs::write(&dockerfile, "FROM scratch\n")?;
    let error = cli(&["up", workspace])
        .err()
        .ok_or_else(|| anyhow::anyhow!("changed Dockerfile should report drift"))?;
    assert!(error.to_string().contains("configuration drift"));
    assert!(cli(&["status", workspace])?.contains("State: running"));
    Ok(())
}
