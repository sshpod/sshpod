use super::*;
use anyhow::{Result, ensure};

/// Removes the Compose project if an assertion fails before `delete`.
struct Workspace<'a> {
    fixture: &'a Cleanup,
    name: String,
}

impl Workspace<'_> {
    fn run(&self, args: &[&str]) -> Result<String> {
        run(
            env!("CARGO_BIN_EXE_sshpod"),
            &self.fixture.directory.join("xdg"),
            &self.fixture.directory.join("project"),
            args,
        )
    }
}

impl Drop for Workspace<'_> {
    fn drop(&mut self) {
        let _result = self.run(&["delete", &self.name]);
    }
}

const BASE_SERVICE: &str = "services:\n  app:\n    image: docker.io/library/alpine:latest\n    command: [sleep, infinity]\n    environment: {MODE: base, INHERITED: kept}\n";

/// Start a root base file and a `.devcontainer` override, then check that the
/// override wins, the base value is inherited, and `./data` resolves from the
/// base file's directory wherever it is declared.
fn base_and_override(base: &str, overlay: &str) -> Result<()> {
    let backend = Command::new("podman")
        .args(["compose", "version"])
        .output()?;
    ensure!(
        backend.status.success(),
        "requires a podman compose backend"
    );
    let fixture = fixture()?;
    let project = fixture.directory.join("project");
    let devcontainer = project.join(".devcontainer");
    // Distinct markers show which directory a relative path resolved from.
    for (directory, marker) in [
        (&project, "from-base-directory"),
        (&devcontainer, "from-override-directory"),
    ] {
        fs::create_dir_all(directory.join("data"))?;
        fs::write(directory.join("data/marker"), marker)?;
    }
    fs::write(project.join("compose.yaml"), base)?;
    fs::write(devcontainer.join("compose.dev.yml"), overlay)?;
    fs::write(
        devcontainer.join("devcontainer.json"),
        r#"{"dockerComposeFile":["../compose.yaml","compose.dev.yml"],"service":"app","workspaceFolder":"/workspaces/compose"}"#,
    )?;
    let workspace = Workspace {
        name: fixture.workspace.clone(),
        fixture: &fixture,
    };
    workspace.run(&["provider", "add", "local", "--type", "local"])?;
    workspace.run(&["up", &workspace.name])?;
    let observed = workspace.run(&[
        "exec",
        &workspace.name,
        "--",
        "sh",
        "-c",
        r#"printf '%s %s ' "$MODE" "$INHERITED"; cat /data/marker"#,
    ])?;
    assert_eq!(observed, "override kept from-base-directory");

    fs::remove_file(project.join("compose.yaml"))?;
    fs::remove_file(devcontainer.join("compose.dev.yml"))?;
    workspace.run(&["down", &workspace.name])?;
    assert!(
        workspace
            .run(&["status", &workspace.name])?
            .contains("State: exited")
    );
    workspace.run(&["delete", &workspace.name])?;
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman, a podman compose backend with config --format json, and Alpine or network access"]
fn base_and_override_files_merge_from_the_base_directory() -> Result<()> {
    base_and_override(
        &format!("{BASE_SERVICE}    volumes: [./data:/data]\n"),
        "services:\n  app:\n    environment: {MODE: override}\n",
    )
}

#[test]
#[ignore = "requires rootless Podman, a podman compose backend with config --format json, and Alpine or network access"]
fn a_relative_mount_in_the_override_resolves_from_the_base_directory() -> Result<()> {
    base_and_override(
        BASE_SERVICE,
        "services:\n  app:\n    environment: {MODE: override}\n    volumes: [./data:/data]\n",
    )
}
