//! `overrideCommand: false` against a real Podman runtime.

use super::*;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

const SECRET: &str = "sshpod-live-secret-sentinel";

struct Workspace {
    fixture: Cleanup,
    name: String,
}

impl Workspace {
    fn new(config: &Value, files: &[(&str, &str)]) -> Result<Self> {
        let fixture = fixture()?;
        let name = fixture.workspace.clone();
        let devcontainer = fixture.directory.join("project/.devcontainer");
        for (file, contents) in files {
            fs::write(devcontainer.join(file), contents)?;
        }
        fs::write(
            devcontainer.join("devcontainer.json"),
            serde_json::to_vec(config)?,
        )?;
        let workspace = Self { fixture, name };
        workspace.cli(&["provider", "add", "local", "--type", "local"])?;
        Ok(workspace)
    }

    fn command(&self, args: &[&str]) -> Result<std::process::Output> {
        let output = Command::new(env!("CARGO_BIN_EXE_sshpod"))
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .args(args)
            .env("XDG_CONFIG_HOME", self.fixture.directory.join("xdg"))
            .current_dir(self.fixture.directory.join("project"))
            .output()?;
        Ok(output)
    }

    fn cli(&self, args: &[&str]) -> Result<String> {
        run(
            env!("CARGO_BIN_EXE_sshpod"),
            &self.fixture.directory.join("xdg"),
            &self.fixture.directory.join("project"),
            args,
        )
    }

    fn up_failure(&self) -> Result<String> {
        let output = self.command(&["up", &self.name])?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        ensure!(!output.status.success(), "up should fail: {text}");
        ensure!(!text.contains(SECRET), "container output leaked: {text}");
        let log = self.cli(&["logs", &self.name])?;
        ensure!(!log.contains(SECRET), "container output was logged: {log}");
        Ok(text)
    }
}

fn podman_available() -> bool {
    Command::new("podman")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
#[ignore = "requires a working local Podman runtime and the Alpine image or network access"]
fn image_entrypoints_that_exit_report_their_status_before_hooks() -> Result<()> {
    if !podman_available() {
        eprintln!("skipping: Podman is not installed");
        return Ok(());
    }
    let containerfile = format!(
        "FROM docker.io/library/alpine:latest\nENTRYPOINT [\"/bin/sh\", \"-c\", \"echo {SECRET}; echo {SECRET} >&2; exit 42\"]\n"
    );
    // Alpine's own CMD is a shell that exits at once without a terminal.
    for (config, files, code) in [
        (
            json!({"build":{"dockerfile":"Containerfile"},"overrideCommand":false,
                "onCreateCommand":"touch hook-ran"}),
            vec![("Containerfile", containerfile.as_str())],
            42,
        ),
        (
            json!({"image":"docker.io/library/alpine:latest","overrideCommand":false,
                "onCreateCommand":"touch hook-ran"}),
            vec![],
            0,
        ),
    ] {
        let workspace = Workspace::new(&config, &files)?;
        let error = workspace.up_failure()?;
        assert!(
            error.contains(&format!("exited during startup (exit code {code})")),
            "{error}"
        );
        assert!(error.contains("logs --tail 20"), "{error}");
        assert!(
            !workspace
                .fixture
                .directory
                .join("project/hook-ran")
                .exists()
        );
        assert!(
            workspace
                .cli(&["status", &workspace.name])?
                .contains("Setup: incomplete")
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a working local Podman runtime and the Alpine image or network access"]
fn a_foreground_entrypoint_keeps_its_command_and_handles_stop() -> Result<()> {
    if !podman_available() {
        eprintln!("skipping: Podman is not installed");
        return Ok(());
    }
    // The entrypoint runs only with the image's distinctive CMD argument and
    // exits cleanly on the stop signal.
    let entrypoint = "[ \"$1\" = sshpod-distinctive-arg ] || exit 3\ntrap 'exit 0' TERM INT\nwhile :; do sleep 1000 & wait $!; done\n";
    let containerfile = "FROM docker.io/library/alpine:latest\nCOPY entrypoint.sh /entrypoint.sh\nENTRYPOINT [\"/bin/sh\", \"/entrypoint.sh\"]\nCMD [\"sshpod-distinctive-arg\"]\n";
    let workspace = Workspace::new(
        &json!({"build":{"dockerfile":"Containerfile"},"overrideCommand":false,
            "onCreateCommand":"echo create >> hooks","postStartCommand":"echo start >> hooks"}),
        &[
            ("Containerfile", containerfile),
            ("entrypoint.sh", entrypoint),
        ],
    )?;
    let up = workspace.command(&["up", &workspace.name])?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let id = workspace.fixture.id()?;
    let id = id.as_str();
    let command = workspace.cli(&["exec", &workspace.name, "--", "cat", "/proc/1/cmdline"])?;
    assert_eq!(
        command.split('\0').collect::<Vec<_>>(),
        ["/bin/sh", "/entrypoint.sh", "sshpod-distinctive-arg", ""]
    );
    workspace.cli(&["down", &workspace.name])?;
    let exit = Command::new("podman")
        .args([
            "container",
            "inspect",
            "--format",
            "{{.State.ExitCode}}",
            id,
        ])
        .output()?;
    assert_eq!(String::from_utf8(exit.stdout)?.trim(), "0");
    workspace.cli(&["up", &workspace.name])?;
    assert_eq!(
        fs::read_to_string(workspace.fixture.directory.join("project/hooks"))?,
        "create\nstart\nstart\n"
    );
    Ok(())
}
