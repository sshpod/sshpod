use super::{Fixture, connect_forward, script};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
};

const LIFECYCLE: &str = include_str!("../fixtures/podman-lifecycle.sh");
const REBUILD: &str = include_str!("../fixtures/podman-rebuild.sh");

#[path = "image_acquisition.rs"]
mod acquisition;

fn fixture(runtime: &str, project: &Value) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    script(&f.0.join("custom podman"), runtime)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(project)?,
    )?;
    Ok(f)
}

fn command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut cli = f.command(provider);
    cli.args([action, "demo", "--provider", provider]);
    cli
}

fn success(command: &mut Command) -> Result<Output> {
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

#[test]
fn base_image_defaults_reach_creation_hooks_and_sessions() -> Result<()> {
    let label = json!([
        {"containerUser":"42:43","containerEnv":{"IMAGE_ONLY":"from-image","LAYER":"image"},
          "remoteEnv":{"SESSION_ONLY":"from-image","LAYER":"image","MASKED":"image","SSHPOD":"bad",
             "REMOTE_CONTAINERS":"bad"},"userEnvProbe":"none"},
        {"id":"base-feature","remoteEnv":{"SESSION_ONLY":"ignored"}}
    ]);
    for provider in ["local", "remote"] {
        let f = fixture(
            LIFECYCLE,
            &json!({
                "image":"base", "containerEnv":{"LAYER":"project"},
                "remoteEnv":{"LAYER":"project", "MASKED":null},
                "postCreateCommand":["sh","-ec",
                    "test \"$SESSION_ONLY/$LAYER/${MASKED-unset}/$SSHPOD/$REMOTE_CONTAINERS\" = from-image/project/unset/true/true"],
            }),
        )?;
        fs::write(f.0.join("container-image-label"), label.to_string())?;
        success(
            command(&f, provider, "up")
                .env("MAPPING_INFO", r#"[true,"5.6.0"]"#)
                .env("IMAGE_LABEL", json!(label.to_string()).to_string()),
        )?;
        let create = fs::read_to_string(f.0.join("create-args"))?;
        assert!(
            create.contains("--userns=keep-id:uid=42,gid=43"),
            "{create}"
        );
        assert!(create.contains("--user\n42:43\n"), "{create}");
        assert!(!create.contains("from-image"), "{create}");
        let environment = fs::read_to_string(f.0.join("create-env"))?;
        assert!(
            environment
                .lines()
                .any(|line| line == "IMAGE_ONLY=from-image")
        );
        assert!(environment.lines().any(|line| line == "LAYER=project"));
        let hook_args = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(hook_args.contains("--user\n42:43\n"), "{hook_args}");

        fs::write(f.0.join("image-missing"), "")?;
        success(&mut command(&f, provider, "up"))?;
        let exec = success(command(&f, provider, "exec").args([
            "--env",
            "LAYER=session",
            "--",
            "sh",
            "-ec",
            "printf '%s/%s/%s' \"$SESSION_ONLY\" \"$LAYER\" \"${MASKED-unset}\"",
        ]))?;
        assert_eq!(exec.stdout, b"from-image/session/unset");
        assert_eq!(
            fs::read_to_string(f.0.join("image-operations"))?,
            "inspect base\n"
        );
    }
    Ok(())
}

#[test]
fn status_escapes_project_user_only_in_human_output() -> Result<()> {
    let user = "dev\n\r\x1b\u{202e}end";
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"base","remoteUser":user,"updateRemoteUserUID":false}),
    )?;
    success(&mut command(&f, "local", "up"))?;
    let plain = String::from_utf8(success(&mut command(&f, "local", "status"))?.stdout)?;
    assert!(
        plain
            .lines()
            .any(|line| line == r"Remote user: dev\n\r\u{1b}\u{202e}end")
    );
    assert!(!plain.contains(['\r', '\x1b', '\u{202e}']));
    let status: Value = serde_json::from_slice(
        &success(command(&f, "local", "status").args(["--output", "json"]))?.stdout,
    )?;
    assert_eq!(status.get("remote_user"), Some(&json!(user)));
    Ok(())
}

#[test]
fn captures_image_user_once_and_prefers_fresh_project_settings() -> Result<()> {
    let image = "0123456789abcdef".repeat(4);
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        f.configure_linux_ssh()?;
        script(
            &f.0.join("custom podman"),
            include_str!("../fixtures/podman-lifecycle.sh"),
        )?;
        let config = f.0.join("project/.devcontainer.json");
        // The project's accepted waitFor must not enable merging label hooks.
        let mut project =
            json!({"image":"base","postCreateCommand":["true"],"waitFor":"onCreateCommand"});
        fs::write(&config, serde_json::to_vec(&project)?)?;
        if provider == "remote" {
            fs::write(f.0.join("image-missing"), "")?;
        }
        let label = json!({"remoteUser":"image-user","initializeCommand":["false"],"postCreateCommand":["false"],"privileged":true,"updateRemoteUserUID":true,"waitFor":"postStartCommand"});
        let run = |action, extra: &[&str]| -> Result<_> {
            let output = f
                .command(provider)
                .args([action, "demo", "--provider", provider])
                .args(extra)
                .env("IMAGE_ID", &image)
                .env("COMPOSE_LABEL", "planted")
                .env("IMAGE_LABEL", json!(label.to_string()).to_string())
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(output)
        };
        let created = run("up", &[])?;
        let report = String::from_utf8(created.stderr)?;
        assert!(report.contains("Applied from image metadata: remoteUser=image-user"));
        let skipped = report
            .lines()
            .find(|line| line.contains("Not applied from image metadata:"));
        assert!(skipped.is_some_and(|s| s.contains("\"initializeCommand\"")
            && s.contains("\"privileged\"")
            && s.contains("\"waitFor\"")));
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert!(args.lines().any(|s| s == image));
        assert!(args.contains("--label\ncom.docker.compose.project=\n"));
        assert!(!args.lines().any(|arg| arg == "--privileged"));
        let exec = || fs::read_to_string(f.0.join("exec-args"));
        assert!(exec()?.contains("--user\nimage-user\n"));
        run("up", &[])?;
        run("exec", &["--", "true"])?;
        assert!(exec()?.contains("--user\nimage-user\n"));
        let status = || -> Result<Value> {
            Ok(serde_json::from_slice(
                &run("status", &["--output", "json"])?.stdout,
            )?)
        };
        let recorded = status()?;
        assert_eq!(recorded.get("remote_user"), Some(&json!("image-user")));
        let text = String::from_utf8(run("status", &[])?.stdout)?;
        for row in [
            "Remote user: image-user",
            "Remote user source: image metadata",
            "Image metadata: recorded",
        ] {
            assert!(text.lines().any(|line| line == row), "{text}");
        }
        assert_eq!(recorded.get("image_metadata"), Some(&json!("recorded")));
        assert_eq!(
            recorded.get("remote_user_source"),
            Some(&json!("image metadata"))
        );
        project
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected object"))?
            .insert("remoteUser".into(), json!("project-user"));
        fs::write(&config, serde_json::to_vec(&project)?)?;
        run("exec", &["--", "true"])?;
        assert!(exec()?.contains("--user\nproject-user\n"));
        fs::remove_file(f.0.join("metadata-record"))?;
        let legacy = status()?;
        assert_eq!(legacy.get("image_metadata"), Some(&json!("legacy")));
        assert_eq!(legacy.get("remote_user_source"), Some(&json!("project")));
        assert_eq!(
            fs::read_to_string(f.0.join("image-operations"))?,
            if provider == "remote" {
                "inspect base\npull base\ninspect base\n"
            } else {
                "inspect base\n"
            }
        );
    }
    Ok(())
}

#[test]
fn records_empty_defaults_but_ignores_unauthenticated_records() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
    let run = |action: &str, args: &[&str]| success(command(&f, "local", action).args(args));
    run("up", &[])?;
    let fingerprint = fs::read_to_string(f.0.join("fingerprint"))?;
    let record = f.0.join("metadata-record");
    assert_eq!(fs::read_to_string(&record)?, format!("v1:{fingerprint}:"));
    for (case, metadata) in [
        ("empty", "recorded"),
        ("legacy", "legacy"),
        ("wrong", "legacy"),
        ("missing", "legacy"),
    ] {
        match case {
            "legacy" => {
                fs::remove_file(&record)?;
                run("down", &[])?;
                run("up", &[])?;
                assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
            }
            "wrong" => fs::write(&record, "v1:wrong:planted")?,
            "missing" => {
                fs::write(&record, format!("v1:{fingerprint}:planted"))?;
                fs::remove_file(f.0.join("fingerprint"))?;
            }
            _ => (),
        }
        let status: Value = serde_json::from_slice(&run("status", &["--output", "json"])?.stdout)?;
        assert_eq!(
            status.get("image_metadata"),
            Some(&json!(metadata)),
            "{case}"
        );
        assert_eq!(status.get("remote_user_source"), Some(&json!("default")));
        assert_eq!(status.get("remote_user"), Some(&Value::Null));
        if metadata == "legacy" {
            let text = String::from_utf8(run("status", &[])?.stdout)?;
            assert!(text.contains("Image metadata: legacy (rebuild to record image metadata)"));
        }
        run("exec", &["--", "true"])?;
        assert!(
            !fs::read_to_string(f.0.join("exec-args"))?
                .lines()
                .any(|s| s == "--user")
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("image-operations"))?,
        "inspect base\n"
    );
    Ok(())
}

#[test]
fn relays_use_the_recorded_user_until_the_project_overrides_it() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
    let provider = "remote";
    success(
        command(&f, provider, "up").env("IMAGE_LABEL", r#""{\"remoteUser\":\"image-user\"}""#),
    )?;
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    for user in ["image-user", "project-user"] {
        if user == "project-user" {
            fs::write(
                f.0.join("project/.devcontainer.json"),
                serde_json::to_vec(&json!({"image":"base","remoteUser":user}))?,
            )?;
        }
        for action in ["ssh-proxy", "ssh-config", "forward"] {
            let args = f.0.join("exec-args");
            fs::write(&args, "")?;
            let mut cmd = command(&f, provider, action);
            cmd.env("RUNTIME_RESULT", r#"{"NetworkMode":"bridge"}"#);
            match action {
                "forward" => connect_forward(&mut cmd)?,
                "ssh-config" => {
                    success(cmd.args(["--stdout", "--port", "22", "--check", "--user", user]))?;
                }
                _ => {
                    success(cmd.args(["--port", "22"]))?;
                }
            }
            let recorded = fs::read_to_string(args)?;
            let users: Vec<_> = recorded
                .lines()
                .zip(recorded.lines().skip(1))
                .filter_map(|(flag, value)| (flag == "--user").then_some(value))
                .collect();
            assert_eq!(users, [user], "{action}: {recorded}");
        }
    }
    Ok(())
}

#[test]
fn unloadable_checkout_keeps_recorded_metadata_but_not_a_guessed_session_user() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"base","remoteUser":"project-user"}),
    )?;
    success(command(&f, "local", "up").env("IMAGE_LABEL", r#""{\"remoteUser\":\"image-user\"}""#))?;
    fs::rename(f.0.join("project"), f.0.join("unavailable-project"))?;
    let status: Value = serde_json::from_slice(
        &success(command(&f, "local", "status").args(["--output", "json"]))?.stdout,
    )?;
    assert_eq!(status.get("image_metadata"), Some(&json!("recorded")));
    assert_eq!(status.get("remote_user"), Some(&Value::Null));
    assert_eq!(status.get("remote_user_source"), Some(&Value::Null));
    Ok(())
}

#[test]
fn label_run_args_do_not_change_runtime_argv() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
    let snapshot = |label: Value| -> Result<_> {
        success(
            command(&f, "local", "up").env("IMAGE_LABEL", json!(label.to_string()).to_string()),
        )?;
        success(command(&f, "local", "exec").args(["--", "true"]))?;
        assert_eq!(fs::read_to_string(f.0.join("exec-attempts"))?, "exec\n");
        // Each create stages a private environment file and uses a new nonce
        // for the encrypted creation details. Compare the runtime arguments.
        let create = fs::read_to_string(f.0.join("create-args"))?;
        let mut previous = "";
        let create = create
            .lines()
            .map(|line| {
                let masked = if previous == "--env-file" {
                    "<private>"
                } else if line.starts_with("sshpod.creation-details=") {
                    "sshpod.creation-details=<encrypted>"
                } else {
                    line
                };
                previous = line;
                masked
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok((
            create,
            fs::read(f.0.join("create-env"))?,
            fs::read(f.0.join("exec-args"))?,
        ))
    };
    let baseline = snapshot(json!({"remoteUser":"image-user"}))?;
    // Model external container removal so both creates use the same checkout and target.
    fs::remove_file(f.0.join("state"))?;
    fs::remove_file(f.0.join("exec-attempts"))?;
    let observed = snapshot(json!({
        "remoteUser":"image-user",
        "runArgs":["--privileged","--name","x","--user","0","--label","sshpod.fingerprint=x"]
    }))?;
    assert_eq!(observed, baseline);
    Ok(())
}

#[test]
fn reports_image_uid_requests_as_unapplied() -> Result<()> {
    for (project, request) in [
        (json!({"image":"base"}), true),
        (json!({"image":"base"}), false),
        (json!({"image":"base","remoteUser":"project"}), true),
    ] {
        let f = fixture(LIFECYCLE, &project)?;
        let label = json!({"remoteUser":"image-user","updateRemoteUserUID":request});
        let output = success(
            command(&f, "local", "up").env("IMAGE_LABEL", json!(label.to_string()).to_string()),
        )?;
        let report = String::from_utf8(output.stderr)?;
        assert!(
            report
                .lines()
                .any(|line| line.contains("Not applied from image metadata:")
                    && line.contains("\"updateRemoteUserUID\"")),
            "{report}"
        );
        assert!(report.contains("User mapping: not needed on rootful provider"));
        if project.get("remoteUser").is_some() {
            assert!(
                report
                    .lines()
                    .any(|s| s.contains("Not applied from image metadata:")
                        && s.contains("\"remoteUser\""))
            );
            assert!(!report.contains("Applied from image metadata:"));
        }
    }
    Ok(())
}

#[test]
fn rebuild_inspects_once_and_runs_hooks_with_replacement_identity() -> Result<()> {
    let f = fixture(
        REBUILD,
        &json!({"image":"base","waitFor":"initializeCommand","postCreateCommand":["true"],
            "postStartCommand":["sh","-c","echo start >> trace"]}),
    )?;
    success(&mut command(&f, "local", "up"))?;
    fs::remove_file(f.0.join("image-operations"))?;
    fs::remove_file(f.0.join("exec-args"))?;
    success(
        command(&f, "local", "rebuild").env("IMAGE_LABEL", r#""{\"remoteUser\":\"replacement\"}""#),
    )?;
    assert_eq!(
        fs::read_to_string(f.0.join("image-operations"))?,
        "inspect base\n"
    );
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\nreplacement\n"));
    let status: Value = serde_json::from_slice(
        &success(command(&f, "local", "status").args(["--output", "json"]))?.stdout,
    )?;
    assert_eq!(status.get("remote_user"), Some(&json!("replacement")));
    assert_eq!(status.get("image_metadata"), Some(&json!("recorded")));
    // An early waitFor still completes the replacement's start hook before promotion.
    assert_eq!(fs::read_to_string(f.0.join("trace"))?, "start\nstart\n");
    Ok(())
}

#[test]
fn nonexistent_image_user_fails_the_creation_hook_without_retry() -> Result<()> {
    let f = fixture(
        LIFECYCLE,
        &json!({"image":"base","postCreateCommand":["true"]}),
    )?;
    let output = command(&f, "local", "up")
        .env("IMAGE_LABEL", r#""{\"remoteUser\":\"nonexistent\"}""#)
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("postCreateCommand failed"));
    let args = fs::read_to_string(f.0.join("exec-args"))?;
    assert!(args.contains("--user\nnonexistent\n"));
    assert_eq!(args.lines().last(), Some("true"));
    assert_eq!(fs::read_to_string(f.0.join("exec-attempts"))?, "exec\n");
    Ok(())
}

#[test]
fn nonexistent_user_fails_without_retry() -> Result<()> {
    let f = fixture(LIFECYCLE, &json!({"image":"base"}))?;
    success(
        command(&f, "local", "up").env("IMAGE_LABEL", r#""{\"remoteUser\":\"nonexistent\"}""#),
    )?;
    let output = command(&f, "local", "exec").args(["--", "true"]).output()?;
    assert!(!output.status.success());
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\nnonexistent\n"));
    assert_eq!(fs::read_to_string(f.0.join("exec-attempts"))?, "exec\n");
    Ok(())
}
