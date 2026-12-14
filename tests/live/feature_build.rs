//! Exercise the generated image and install scripts that the fixture builder cannot produce.
use super::{BASE_SERVICE, Cleanup, Result, Workspace, engine, fixture, fs};
use anyhow::Context;
use serde_json::{Value, json};

fn local_feature(f: &Cleanup, id: &str, properties: Value, script: &str) -> Result<()> {
    let dir = f.directory.join("project/.devcontainer").join(id);
    fs::create_dir(&dir)?;
    let mut manifest = properties;
    let fields = manifest.as_object_mut().context("Feature properties")?;
    fields.insert("id".into(), json!(id));
    fields.insert("name".into(), json!(id));
    fields.insert("version".into(), json!("1.0.0"));
    fs::write(dir.join("devcontainer-feature.json"), manifest.to_string())?;
    fs::write(
        dir.join("install.sh"),
        format!("#!/bin/sh\nset -eu\n{script}\n"),
    )?;
    Ok(())
}

fn workspace<'a>(f: &'a Cleanup, config: &Value) -> Result<Workspace<'a>> {
    let project = f.directory.join("project");
    fs::write(
        project.join(".devcontainer/devcontainer.json"),
        config.to_string(),
    )?;
    if config.get("service").is_some() {
        fs::write(project.join("compose.yaml"), BASE_SERVICE)?;
        fs::write(
            project.join(".devcontainer/devcontainer-lock.json"),
            r#"{"features":{}}"#,
        )?;
    }
    let ws = Workspace {
        fixture: f,
        name: f.workspace.clone(),
    };
    ws.run(&["provider", "add", "local", "--type", "local"])?;
    Ok(ws)
}

fn check_metadata(mut config: Value) -> Result<()> {
    let f = fixture()?;
    // Description is not persisted by the builder. Customizations are.
    let note = "It's a \"quoted\" path: C:\\docs\ncafé";
    local_feature(
        &f,
        "notes",
        json!({
            "customizations":{"example":{"note":note}},
            "containerEnv":{"FEATURE_VALUE":"installed"}
        }),
        "true",
    )?;
    let settings = config.as_object_mut().context("configuration")?;
    settings.insert("features".into(), json!({"./notes":{}}));
    settings.insert("remoteUser".into(), json!("nobody"));
    settings.insert(
        "remoteEnv".into(),
        json!({"SESSION_VALUE":"${containerEnv:FEATURE_VALUE}/session"}),
    );
    let ws = workspace(&f, &config)?;
    for restart in [false, false, true] {
        if restart {
            ws.run(&["down", &ws.name])?;
        }
        ws.run(&["up", &ws.name])?;
        let image = engine(&["container", "inspect", "--format", "{{.Image}}", &f.id()?])?;
        let label = engine(&[
            "image",
            "inspect",
            "--format",
            r#"{{index .Config.Labels "devcontainer.metadata"}}"#,
            &image,
        ])?;
        let entries: Vec<Value> = serde_json::from_str(&label)?;
        let record = entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some("./notes"))
            .context("missing notes Feature")?;
        assert_eq!(
            record.pointer("/customizations/example/note"),
            Some(&json!(note))
        );
        assert_eq!(
            ws.run(&[
                "exec",
                &ws.name,
                "--",
                "sh",
                "-ec",
                r#"id -un; printf '%s/%s' "$FEATURE_VALUE" "$SESSION_VALUE""#
            ])?,
            "nobody\ninstalled/installed/session"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a local Feature builder and Compose backend"]
fn compose_preserves_quoted_feature_metadata_on_reuse_and_restart() -> Result<()> {
    check_metadata(
        json!({"dockerComposeFile":"../compose.yaml", "service":"app",
        "workspaceFolder":"/workspaces/compose"}),
    )
}

#[test]
#[ignore = "requires a local Feature builder"]
fn image_preserves_quoted_feature_metadata_on_reuse_and_restart() -> Result<()> {
    check_metadata(json!({"image":"docker.io/library/alpine:latest"}))
}

#[test]
#[ignore = "requires a local Feature builder"]
fn standalone_reads_verified_local_feature_environment_after_restart() -> Result<()> {
    let f = fixture()?;
    local_feature(
        &f,
        "session-env",
        json!({
            "containerEnv":{"FROM_INSTALL":"installed"},
            "remoteEnv":{
                "FEATURE_SESSION":"${containerEnv:FROM_INSTALL}/caf\u{e9}-\"quoted\"",
                "REMOTE_CONTAINERS":null
            }
        }),
        "true",
    )?;
    let ws = workspace(
        &f,
        &json!({
            "image":"docker.io/library/alpine:latest",
            "features":{"./session-env":{}},
            "userEnvProbe":"none",
            "postCreateCommand":["sh","-ec",r#"test "$FEATURE_SESSION" = 'installed/café-"quoted"'; test "$REMOTE_CONTAINERS" = true"#]
        }),
    )?;
    for restart in [false, false, true] {
        if restart {
            ws.run(&["down", &ws.name])?;
        }
        ws.run(&["up", &ws.name])?;
        assert_eq!(
            ws.run(&[
                "exec",
                &ws.name,
                "--",
                "sh",
                "-ec",
                r#"printf '%s/%s' "$FEATURE_SESSION" "$SSHPOD""#
            ])?,
            r#"installed/café-"quoted"/true"#
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires a local Feature builder"]
fn feature_receives_the_remote_user_before_creating_the_account() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.directory.join("project/.devcontainer/Dockerfile"),
        "FROM docker.io/library/alpine:latest\nRUN sed -i '/^root:/!d' /etc/passwd\n",
    )?;
    local_feature(
        &f,
        "account",
        json!({}),
        r#"test "$(id -u)" = 0
if id dev >/dev/null 2>&1; then exit 1; fi
printf '%s\n' "$_REMOTE_USER" "$_REMOTE_USER_HOME" "$_CONTAINER_USER" "$_CONTAINER_USER_HOME" > /install-users
adduser -D -s /bin/sh "$_REMOTE_USER""#,
    )?;
    let ws = workspace(
        &f,
        &json!({
            "build":{"dockerfile":"Dockerfile"},
            "remoteUser":"dev","features":{"./account":{}}
        }),
    )?;
    ws.run(&["up", &ws.name])?;
    // Home lookup precedes installation: only root has a passwd entry then.
    assert_eq!(
        ws.run(&["exec", &ws.name, "--", "cat", "/install-users"])?,
        "dev\n\nroot\n/root\n"
    );
    assert_eq!(ws.run(&["exec", &ws.name, "--", "id", "-un"])?, "dev\n");
    Ok(())
}

#[test]
#[ignore = "requires a local Feature builder"]
fn dependent_installer_can_run_a_tool_on_the_dependency_path() -> Result<()> {
    for ordering in [
        json!({"dependsOn":{"./tools":{}}}),
        json!({"installsAfter":["./tools"]}),
    ] {
        let f = fixture()?;
        local_feature(
            &f,
            "tools",
            json!({"containerEnv":{"PATH":"/opt/tools/bin:${PATH}", "TOOL_VALUE":"ready"}}),
            r#"mkdir -p /opt/tools/bin
printf '%s\n' '#!/bin/sh' 'echo "$TOOL_VALUE"' > /opt/tools/bin/feature-tool
chmod 755 /opt/tools/bin/feature-tool
echo tools > /install-order"#,
        )?;
        local_feature(
            &f,
            "consumer",
            ordering.clone(),
            r"echo consumer >> /install-order
command -v feature-tool >> /install-order
feature-tool >> /install-order",
        )?;
        // Declaration order conflicts with the dependency; there is no order override.
        let ws = workspace(
            &f,
            &json!({
                "image":"docker.io/library/alpine:latest",
                "features":{"./consumer":{},"./tools":{}}
            }),
        )?;
        ws.run(&["up", &ws.name])
            .with_context(|| ordering.to_string())?;
        assert_eq!(
            ws.run(&["exec", &ws.name, "--", "cat", "/install-order"])?,
            "tools\nconsumer\n/opt/tools/bin/feature-tool\nready\n",
            "{ordering}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires rootless Podman, the Dev Container CLI, and registry access"]
fn standalone_resolves_a_transitive_oci_feature_from_the_frozen_lockfile() -> Result<()> {
    let f = fixture()?;
    local_feature(&f, "bash", json!({}), "apk add --no-cache bash")?;
    local_feature(
        &f,
        "consumer",
        json!({"dependsOn": {super::FEATURE: {"version":"os-provided", "ppa":false}}}),
        "git --version > /dependency-version",
    )?;
    let ws = workspace(
        &f,
        &json!({
            "image":super::IMAGE,
            "features":{"./consumer":{}, "./bash":{}},
            "overrideFeatureInstallOrder":["./bash"],
        }),
    )?;
    fs::write(
        f.directory
            .join("project/.devcontainer/devcontainer-lock.json"),
        include_str!("../fixtures/compose-git-feature-lock.json"),
    )?;
    ws.run(&["up", &ws.name])?;
    assert!(
        ws.run(&["exec", &ws.name, "--", "cat", "/dependency-version"])?
            .starts_with("git version ")
    );
    Ok(())
}
