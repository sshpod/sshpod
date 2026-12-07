use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Cleanup {
    container: String,
    directory: std::path::PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _result = Command::new("podman")
            .args(["rm", "--force", &self.container])
            .output();
        let _result = fs::remove_dir_all(&self.directory);
    }
}

fn run(binary: &str, xdg: &Path, directory: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new(binary)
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
    let workspace = fixture
        .container
        .trim_start_matches("sshpod-")
        .trim_end_matches("-local")
        .to_owned();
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

fn fixture() -> anyhow::Result<Cleanup> {
    let temp = Command::new("mktemp").arg("-d").output()?;
    anyhow::ensure!(temp.status.success(), "could not create test directory");
    let directory = PathBuf::from(String::from_utf8(temp.stdout)?.trim());
    let suffix = directory
        .file_name()
        .and_then(|part| part.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid temporary directory"))?;
    let workspace = format!("live-{}", suffix.to_ascii_lowercase().replace('.', "-"));
    let container = format!("sshpod-{workspace}-local");
    let absent = Command::new("podman")
        .args(["container", "exists", &container])
        .status()?;
    anyhow::ensure!(absent.code() == Some(1), "expected unused container name");
    fs::create_dir_all(directory.join("project/.devcontainer"))?;
    Ok(Cleanup {
        container,
        directory,
    })
}

#[test]
#[ignore = "requires rootless Linux Podman with Alpine and subordinate UID/GID mappings"]
fn dockerfile_target_user_environment_and_drift() -> anyhow::Result<()> {
    let fixture = fixture()?;
    let workspace = fixture
        .container
        .trim_start_matches("sshpod-")
        .trim_end_matches("-local");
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
