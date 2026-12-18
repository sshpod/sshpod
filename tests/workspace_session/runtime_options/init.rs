//! Init creation, reuse, and failure handling through both provider transports.

use super::{Fixture, namespace_fixture, script};
use crate::Patch as _;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::fs;

fn write_config(f: &Fixture, settings: &Value) -> Result<()> {
    let mut config = json!({
        "image":"base",
        "workspaceFolder":"/workspace",
        "workspaceMount":"type=bind,source=/src two;$x,target=/workspace"
    });
    config
        .as_object_mut()
        .context("config object")?
        .extend(settings.as_object().context("settings object")?.clone());
    if config.get("build").is_some() {
        config
            .as_object_mut()
            .context("config object")?
            .remove("image");
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    Ok(())
}

#[test]
fn image_and_dockerfile_creation_merge_init_once_on_both_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        for build in [false, true] {
            for (mut settings, enabled) in [
                (json!({}), false),
                (json!({"init":false}), false),
                (json!({"init":true}), true),
                (json!({"runArgs":["--init"]}), true),
                (json!({"init":true,"runArgs":["--init"]}), true),
            ] {
                let f = namespace_fixture(Value::Null)?;
                if build {
                    settings
                        .as_object_mut()
                        .context("settings object")?
                        .insert("build".into(), json!({"dockerfile":"Dockerfile"}));
                    fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
                    let podman = f.0.join("custom podman");
                    script(
                        &podman,
                        &fs::read_to_string(&podman)?.patch(
                            "    create)",
                            "    build) printf '%s\\n' \"$@\" > build-args; echo \"$CID\" ;;\n    create)",
                        ),
                    )?;
                }
                write_config(&f, &settings)?;
                if provider == "local" && !build {
                    let checked = f
                        .command(provider)
                        .current_dir(f.0.join("project"))
                        .args(["check", "--config", ".devcontainer.json"])
                        .output()?;
                    ensure!(
                        checked.status.success(),
                        "{}",
                        String::from_utf8_lossy(&checked.stderr)
                    );
                    assert!(!f.0.join("operations").exists());
                }
                let output = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{provider} {settings}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let captured = fs::read_to_string(f.0.join("create-args"))?;
                let args: Vec<_> = captured.lines().collect();
                assert_eq!(
                    args.iter().filter(|arg| arg.starts_with("--init")).count(),
                    usize::from(enabled)
                );
                assert_eq!(
                    args.iter()
                        .take_while(|arg| **arg != "--")
                        .any(|arg| *arg == "--init"),
                    enabled
                );
                assert!(
                    args.windows(2).any(|pair| pair
                        == ["--mount", "type=bind,source=/src two;$x,target=/workspace"])
                );
                assert_eq!(f.0.join("build-args").exists(), build);
                assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
            }
        }
    }
    Ok(())
}

#[test]
fn equivalent_init_forms_resume_without_replacing_containers() -> Result<()> {
    for provider in ["local", "remote"] {
        for forms in [
            vec![
                json!({"init":true}),
                json!({"runArgs":["--init"]}),
                json!({"init":true,"runArgs":["--init"]}),
                json!({"init":true}),
            ],
            vec![json!({}), json!({"init":false}), json!({})],
        ] {
            let f = namespace_fixture(Value::Null)?;
            write_config(&f, forms.first().context("initial config")?)?;
            let created = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                created.status.success(),
                "{}",
                String::from_utf8_lossy(&created.stderr)
            );
            let fingerprint = fs::read_to_string(f.0.join("fingerprint"))?;
            fs::remove_file(f.0.join("create-args"))?;
            for settings in forms.iter().skip(1) {
                write_config(&f, settings)?;
                fs::write(f.0.join("state"), "exited\n")?;
                fs::write(f.0.join("operations"), "")?;
                let resumed = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    resumed.status.success(),
                    "{provider} {settings}: {}",
                    String::from_utf8_lossy(&resumed.stderr)
                );
                let operations = fs::read_to_string(f.0.join("operations"))?;
                assert_eq!(
                    operations
                        .lines()
                        .filter(|op| matches!(*op, "create" | "start" | "rm"))
                        .collect::<Vec<_>>(),
                    ["start"]
                );
                assert!(!f.0.join("create-args").exists());
                assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
                assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
            }
        }
    }
    Ok(())
}

#[test]
fn toggling_init_requires_rebuild_and_preserves_original_until_replacement() -> Result<()> {
    for provider in ["local", "remote"] {
        for initial in [false, true] {
            let f = namespace_fixture(Value::Null)?;
            script(
                &f.0.join("custom podman"),
                &include_str!("../../fixtures/podman-rebuild.sh").patch(
                    "case \"$1\" in",
                    "printf '%s\\n' \"$1\" >> operations\ncase \"$1\" in",
                ),
            )?;
            write_config(&f, &json!({"init":initial}))?;
            let created = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                created.status.success(),
                "{}",
                String::from_utf8_lossy(&created.stderr)
            );
            let old = f.0.join(format!("containers/{:064x}", 1));
            let fingerprint = fs::read_to_string(old.join("fingerprint"))?;
            fs::write(old.join("state"), "exited\n")?;
            fs::write(f.0.join("operations"), "")?;
            fs::remove_file(f.0.join("create-args"))?;
            write_config(&f, &json!({"init":!initial}))?;
            let drift = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!drift.status.success());
            let stderr = String::from_utf8(drift.stderr)?;
            assert!(stderr.contains("configuration drift"), "{stderr}");
            assert!(
                stderr.contains(&format!("run sshpod rebuild demo --provider {provider}")),
                "{stderr}"
            );
            assert_eq!(fs::read_to_string(old.join("fingerprint"))?, fingerprint);
            assert_eq!(fs::read_to_string(old.join("state"))?, "exited\n");
            assert!(!f.0.join("create-args").exists());
            assert!(
                !fs::read_to_string(f.0.join("operations"))?
                    .lines()
                    .any(|op| matches!(op, "create" | "start" | "stop" | "rename" | "rm"))
            );
            let rebuilt = f
                .command(provider)
                .args(["rebuild", "demo", "--provider", provider])
                .output()?;
            ensure!(
                rebuilt.status.success(),
                "{provider} {initial}: {}",
                String::from_utf8_lossy(&rebuilt.stderr)
            );
            assert!(!old.exists());
            let replacement = f.0.join(format!("containers/{:064x}", 2));
            assert_eq!(fs::read_to_string(replacement.join("state"))?, "running\n");
            assert_ne!(
                fs::read_to_string(replacement.join("fingerprint"))?,
                fingerprint
            );
            assert_eq!(fs::read_dir(f.0.join("containers"))?.count(), 1);
            assert_eq!(
                fs::read_to_string(replacement.join("create-args"))?
                    .lines()
                    .filter(|arg| *arg == "--init")
                    .count(),
                usize::from(!initial)
            );
        }
    }
    Ok(())
}

#[test]
fn init_conflicts_fail_check_up_and_rebuild_before_hooks_or_creation() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        let marker = f.0.join("initialize-ran");
        write_config(
            &f,
            &json!({
                "init":false, "runArgs":["--init"],
                "initializeCommand":["touch",marker]
            }),
        )?;
        for action in ["check", "up", "rebuild"] {
            if action == "rebuild" {
                fs::write(f.0.join("state"), "running\n")?;
                fs::write(f.0.join("fingerprint"), "v1:existing")?;
            }
            let mut command = f.command(provider);
            command.current_dir(f.0.join("project"));
            if action == "check" {
                command.args(["check", "--config", ".devcontainer.json"]);
            } else {
                command.args([action, "demo", "--provider", provider]);
            }
            let output = command.output()?;
            assert!(!output.status.success());
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let conflict = r#"runArgs[0] "--init": conflicts with explicit "init": false"#;
            assert!(text.contains(conflict), "{provider} {action}: {text}");
            if action == "check" {
                assert!(text.contains(&format!("Unsupported: {conflict}")), "{text}");
            } else {
                assert!(text.contains("does not support yet"), "{text}");
            }
            assert!(!marker.exists());
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn creation_hint_is_conditional_and_retains_missing_binary_and_unrelated_causes() -> Result<()> {
    for provider in ["local", "remote"] {
        for enabled in [false, true] {
            for cause in ["init binary catatonit not found", "storage quota exceeded"] {
                let f = namespace_fixture(Value::Null)?;
                write_config(&f, &json!({"init":enabled}))?;
                let podman = f.0.join("custom podman");
                script(&podman, &fs::read_to_string(&podman)?.patch(
                    "    create)",
                    &format!("    create) printf '%s\\n' '{cause}' >&2; exit 125 ;;\n    unused-create)"),
                ))?;
                let output = f
                    .command(provider)
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                assert!(!output.status.success());
                let stderr = String::from_utf8(output.stderr)?;
                let hint = format!(
                    "could not create container with init enabled on provider \"{provider}\"; if Podman reports a missing init binary, install catatonit on the Podman host or fix init_path in containers.conf"
                );
                assert_eq!(stderr.contains(&hint), enabled, "{stderr}");
                assert_eq!(stderr.contains("init_path"), enabled, "{stderr}");
                assert!(stderr.contains(cause), "{stderr}");
                assert!(
                    stderr.contains(&format!("custom podman failed on provider \"{provider}\"")),
                    "{stderr}"
                );
                assert!(stderr.contains("125"), "{stderr}");
                assert_eq!(
                    fs::read_to_string(f.0.join("operations"))?
                        .lines()
                        .filter(|op| *op == "create")
                        .count(),
                    1
                );
                assert!(!f.0.join("state").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn init_start_failure_has_no_creation_hint() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        write_config(&f, &json!({"init":true}))?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?.patch(
                "    start|stop)",
                "    start) echo '/run/podman-init: no such file' >&2; exit 125 ;;\n    stop)",
            ),
        )?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("/run/podman-init: no such file"),
            "{stderr}"
        );
        assert!(!stderr.contains("init_path"), "{stderr}");
        assert!(!stderr.contains("could not create container"), "{stderr}");
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "created\n");
    }
    Ok(())
}

#[test]
fn compose_init_remains_unsupported_without_running_initialize() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        let marker = f.0.join("initialize-ran");
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&json!({
                "dockerComposeFile":"compose.yaml", "service":"app",
                "workspaceFolder":"/workspace", "init":true,
                "initializeCommand":["touch",marker]
            }))?,
        )?;
        for action in ["check", "up"] {
            let mut command = f.command(provider);
            command.current_dir(f.0.join("project"));
            if action == "check" {
                command.args(["check", "--config", ".devcontainer.json"]);
            } else {
                command.args(["up", "demo", "--provider", provider]);
            }
            let output = command.output()?;
            assert!(!output.status.success());
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                text.contains(if action == "check" {
                    "Unsupported: init"
                } else {
                    "does not support yet: init"
                }),
                "{text}"
            );
            assert!(!marker.exists());
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}
