use super::*;
use anyhow::{Context, Result, ensure};

#[path = "feature_build.rs"]
mod feature_build;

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

// Compose Feature builds need the published dev.containers.metadata annotation,
// which this official Feature carries.
const FEATURE: &str = "ghcr.io/devcontainers/features/git@sha256:fd75977de13a9979000e0e78baf949adb0ca71d2398995fa22e0a36d7e7e7fe2";
/// The git Feature's installer runs under bash, which the Alpine base lacks,
/// so this local Feature installs bash first.
const ALPINE_BASH_MANIFEST: &str = r#"{"id":"alpine-bash","version":"1.0.0","name":"Alpine bash"}"#;
const ALPINE_BASH_INSTALL: &str = "#!/bin/sh\nset -eu\napk add --no-cache bash\n";
/// The local Feature checks the OCI Feature is installed and bakes an env var.
const CHECK_GIT_MANIFEST: &str = r#"{"id":"check-git","version":"1.0.0","options":{"message":{"type":"string","default":"unset"}},"containerEnv":{"FEATURE_BAKED_ENV":"from Feature"}}"#;
const CHECK_GIT_INSTALL: &str = "#!/bin/sh\nset -eu\ntest \"$(id -u)\" = 0\ngit --version >/dev/null\nprintf '%s\\n' \"$MESSAGE\" > /feature-message\n";
const COMPANION_CHECK: &str = "! command -v git && test -z \"${FEATURE_BAKED_ENV+x}\"";
const IMAGE: &str = "docker.io/library/alpine@sha256:2d8a11041a92082ba21e364dec73559ce44f1de69b60fa68315f6d3774e59117";

fn engine(args: &[&str]) -> Result<String> {
    let output = Command::new("podman")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()?;
    ensure!(
        output.status.success(),
        "Podman live assertion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[test]
#[ignore = "requires rootless Podman, a Compose backend, the Feature builder, and registry access"]
fn compose_oci_feature_is_private_to_the_workspace_and_survives_restart() -> Result<()> {
    let fixture = fixture()?;
    configure_compose_features(&fixture)?;
    let workspace = Workspace {
        name: fixture.workspace.clone(),
        fixture: &fixture,
    };
    workspace.run(&["provider", "add", "local", "--type", "local"])?;
    workspace.run(&["up", &workspace.name])?;
    assert!(
        workspace
            .run(&["exec", &workspace.name, "--", "git", "--version"])?
            .starts_with("git version ")
    );
    assert_eq!(
        workspace
            .run(&["exec", &workspace.name, "--", "cat", "/feature-message"])?
            .trim(),
        "compose"
    );
    assert_eq!(
        workspace
            .run(&[
                "exec",
                &workspace.name,
                "--",
                "printenv",
                "FEATURE_BAKED_ENV"
            ])?
            .trim(),
        "from Feature"
    );
    let id = fixture.id()?;
    let image = engine(&["container", "inspect", "--format", "{{.Image}}", "--", &id])?;
    let (namespace, tag) = feature_tag(&id)?;
    let tagged = engine(&["image", "inspect", "--format", "{{.Id}}", "--", &tag])?;
    assert_eq!(
        image.trim_start_matches("sha256:"),
        tagged.trim_start_matches("sha256:")
    );
    let companion = engine(&[
        "ps",
        "--all",
        "--no-trunc",
        "--filter",
        &format!("label=com.docker.compose.project={namespace}"),
        "--filter",
        "label=com.docker.compose.service=db",
        "--format",
        "{{.ID}}",
    ])?;
    ensure!(
        companion.len() == 64 && companion.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "one companion required"
    );
    engine(&["exec", &companion, "sh", "-ec", COMPANION_CHECK])?;
    let companion_image = engine(&[
        "container",
        "inspect",
        "--format",
        "{{.Image}}",
        "--",
        &companion,
    ])?;
    assert_ne!(image, companion_image);
    workspace.run(&["down", &workspace.name])?;
    engine(&["untag", "--", &tag, &tag])?;
    workspace.run(&["up", &workspace.name])?;
    assert_eq!(fixture.id()?, id);
    assert_eq!(
        engine(&["container", "inspect", "--format", "{{.Image}}", "--", &id])?,
        image
    );
    assert_eq!(
        engine(&["image", "inspect", "--format", "{{.Id}}", "--", &tag])?,
        tagged
    );
    assert!(
        workspace
            .run(&["exec", &workspace.name, "--", "git", "--version"])?
            .starts_with("git version ")
    );
    engine(&["exec", &companion, "sh", "-ec", COMPANION_CHECK])?;
    workspace.run(&["delete", &workspace.name])?;
    Ok(())
}

fn configure_compose_features(fixture: &Cleanup) -> Result<()> {
    let project = fixture.directory.join("project");
    let devcontainer = project.join(".devcontainer");
    fs::write(
        project.join("compose.yaml"),
        format!(
            "services:\n  app:\n    image: {IMAGE}\n    command: [sleep, infinity]\n  db:\n    image: {IMAGE}\n    command: [sleep, infinity]\n"
        ),
    )?;
    for (name, manifest, install) in [
        ("alpine-bash", ALPINE_BASH_MANIFEST, ALPINE_BASH_INSTALL),
        ("check-git", CHECK_GIT_MANIFEST, CHECK_GIT_INSTALL),
    ] {
        let local = devcontainer.join(name);
        fs::create_dir(&local)?;
        fs::write(local.join("devcontainer-feature.json"), manifest)?;
        fs::write(local.join("install.sh"), install)?;
    }
    fs::write(
        devcontainer.join("devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "dockerComposeFile":"../compose.yaml","service":"app","workspaceFolder":"/workspaces/compose",
            "features":{"./alpine-bash":{},FEATURE:{"version":"os-provided","ppa":false},"./check-git":{"message":"compose"}},
            "overrideFeatureInstallOrder":["./alpine-bash",FEATURE,"./check-git"]
        }))?,
    )?;
    // Compose Feature builds require the CLI-generated frozen lockfile.
    fs::write(
        devcontainer.join("devcontainer-lock.json"),
        include_str!("../fixtures/compose-git-feature-lock.json"),
    )?;
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman and a Compose backend"]
fn compose_maps_secrets_to_an_explicit_tmpfs_before_workspace_hooks() -> Result<()> {
    let f = fixture()?;
    let project = f.directory.join("project");
    fs::write(
        project.join("compose.yaml"),
        format!(
            "services:\n  app:\n    image: {IMAGE}\n    command: [sleep, infinity]\n    tmpfs: [/run/sshpod-secrets:mode=0700]\n"
        ),
    )?;
    fs::write(
        project.join(".devcontainer/devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "dockerComposeFile":"../compose.yaml","service":"app","workspaceFolder":"/works",
            "postStartCommand":["sh","-ec", "test ! -r /run/sshpod-secrets/files/example || cat /run/sshpod-secrets/files/example > observed"],
        }))?,
    )?;
    let ws = Workspace {
        name: f.workspace.clone(),
        fixture: &f,
    };
    let client = f.directory.join("input");
    fs::write(&client, b"fixture payload\n")?;
    ws.run(&["provider", "add", "local", "--type", "local"])?;
    ws.run(&["up", &ws.name])?;
    ws.run(&[
        "secret",
        "map",
        &ws.name,
        client.to_str().context("client path")?,
        "--to",
        "/run/sshpod-secrets/files/example",
    ])?;
    ws.run(&["down", &ws.name])?;
    ws.run(&["up", &ws.name])?;
    assert_eq!(fs::read(project.join("observed"))?, b"fixture payload\n");
    ws.run(&[
        "secret",
        "unmap",
        &ws.name,
        "--to",
        "/run/sshpod-secrets/files/example",
    ])?;
    ws.run(&["up", &ws.name])?;
    ws.run(&[
        "exec",
        &ws.name,
        "--",
        "sh",
        "-ec",
        "test ! -e /run/sshpod-secrets/files",
    ])?;
    Ok(())
}

fn feature_tag(id: &str) -> Result<(String, String)> {
    let namespace = engine(&[
        "container",
        "inspect",
        "--format",
        "{{index .Config.Labels \"com.docker.compose.project\"}}",
        "--",
        id,
    ])?;
    let fingerprint = engine(&[
        "container",
        "inspect",
        "--format",
        "{{index .Config.Labels \"sshpod.fingerprint\"}}",
        "--",
        id,
    ])?;
    let digest = fingerprint
        .strip_prefix("compose-features-v1:")
        .ok_or_else(|| anyhow::anyhow!("missing Feature fingerprint"))?;
    let tag = format!("localhost/sshpod-compose-{namespace}:{digest}");
    Ok((namespace, tag))
}
