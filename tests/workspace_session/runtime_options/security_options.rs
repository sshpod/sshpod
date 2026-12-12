//! Security creation policy across both provider transports.

use super::*;

#[path = "security_options/rebuild.rs"]
mod rebuild;
#[path = "security_options/status.rs"]
mod status;

pub(super) fn write_config(f: &Fixture, settings: &Value) -> Result<()> {
    let mut document = json!({
        "image":"base",
        "workspaceFolder":"/workspace",
        "workspaceMount":"type=bind,source=/src,target=/workspace",
    });
    document
        .as_object_mut()
        .context("document")?
        .extend(settings.as_object().context("settings")?.clone());
    if document.get("build").is_some() {
        document
            .as_object_mut()
            .context("document")?
            .remove("image");
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&document)?,
    )?;
    Ok(())
}

fn grant_provider(f: &Fixture, provider: &str) -> Result<()> {
    let path = f.0.join("sshpod/config.yaml");
    let transport = if provider == "local" { "local" } else { "ssh" };
    fs::write(
        &path,
        fs::read_to_string(&path)?.replace(
            &format!("type: {transport}"),
            &format!("type: {transport}\n    allow: [selinux-label-disable]"),
        ),
    )?;
    Ok(())
}

#[test]
fn label_disable_requires_user_approval_before_any_creation_side_effect() -> Result<()> {
    for provider in ["local", "remote"] {
        for grant in ["missing", "provider", "one-run"] {
            let f = namespace_fixture(Value::Null)?;
            let marker = f.0.join("initialize-ran");
            write_config(
                &f,
                &json!({
                    "build":{"dockerfile":"Dockerfile"},
                    "securityOpt":["label=disable"],
                    "allow":["selinux-label-disable"],
                    "initializeCommand":["touch", marker],
                }),
            )?;
            fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
            let podman = f.0.join("custom podman");
            script(
                &podman,
                &fs::read_to_string(&podman)?.replace(
                    "    create)",
                    "    build) printf '%s\\n' \"$@\" > build-args; echo \"$CID\" ;;\n    create)",
                ),
            )?;
            if grant == "provider" {
                grant_provider(&f, provider)?;
            }
            let path = f.0.join("sshpod/config.yaml");
            let before = fs::read(&path)?;
            let mut command = f.command(provider);
            command.args(["up", "demo", "--provider", provider]);
            if grant == "one-run" {
                command.args(["--allow", "selinux-label-disable"]);
            }
            let output = command.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(
                output.status.success(),
                grant != "missing",
                "{provider} {grant}: {stderr}"
            );
            if grant == "missing" {
                for required in [
                    "selinux-label-disable".to_owned(),
                    "--allow selinux-label-disable".to_owned(),
                    format!("providers.{provider}.allow"),
                    path.display().to_string(),
                ] {
                    assert!(stderr.contains(&required), "{stderr}");
                }
                assert!(!marker.exists());
                assert!(!f.0.join("build-args").exists());
                assert!(!f.0.join("create-args").exists());
                assert_eq!(fs::read(&path)?, before);
            } else {
                assert!(marker.exists());
                assert!(f.0.join("build-args").exists());
                assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
                let args = fs::read_to_string(f.0.join("create-args"))?;
                assert!(
                    args.lines()
                        .collect::<Vec<_>>()
                        .windows(2)
                        .any(|pair| pair == ["--security-opt", "label=disable"])
                );
                assert!(stderr.contains("Approved runtime setting"), "{stderr}");
                if grant == "one-run" {
                    assert!(!fs::read_to_string(&path)?.contains("allow:"));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn check_reports_security_requirements_and_provider_grants_without_creation() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.replace("    create)", "    info) exit 0 ;;\n    create)"),
    )?;
    write_config(
        &f,
        &json!({
            "securityOpt":["label=disable", "seccomp=unconfined", "apparmor=unconfined", "no-new-privileges"],
            "runArgs":["--userns=${localEnv:NS}"],
        }),
    )?;
    for provider_grant in [false, true] {
        if provider_grant {
            grant_provider(&f, "local")?;
        }
        let checked = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["check", "--provider", "local"])
            .output()?;
        ensure!(
            checked.status.success(),
            "{}",
            String::from_utf8_lossy(&checked.stderr)
        );
        let text = String::from_utf8(checked.stdout)?;
        assert!(
            text.contains(if provider_grant {
                "Approved by provider \"local\": selinux-label-disable"
            } else {
                "Requires approval: selinux-label-disable"
            }),
            "{text}"
        );
        assert!(
            text.contains("Requires approval: seccomp-unconfined"),
            "{text}"
        );
        assert!(
            text.contains("Requires approval: apparmor-unconfined"),
            "{text}"
        );
        assert!(!text.contains("Requires approval: no-new-privileges"));
        assert_eq!(
            fs::read_to_string(f.0.join("operations"))?,
            "--version\ninfo\n"
        );
        fs::remove_file(f.0.join("operations"))?;
    }
    Ok(())
}

#[test]
fn hardening_needs_no_grant_and_relaxations_keep_default_mount_relabeling() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"base","securityOpt":["label=disable","no-new-privileges"]}"#,
        )?;
        let output = f
            .command(provider)
            .args([
                "up",
                "demo",
                "--provider",
                provider,
                "--allow",
                "selinux-label-disable",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert!(
            args.lines()
                .any(|arg| arg.starts_with("type=bind,") && arg.ends_with(",relabel=shared")),
            "{args}"
        );
        let emitted = args
            .lines()
            .take_while(|arg| *arg != "--entrypoint")
            .collect::<Vec<_>>();
        assert_eq!(
            emitted
                .windows(2)
                .filter(|pair| pair.first() == Some(&"--security-opt"))
                .filter_map(|pair| pair.get(1).copied())
                .collect::<Vec<_>>(),
            ["label=disable", "no-new-privileges"]
        );

        let f = namespace_fixture(Value::Null)?;
        write_config(&f, &json!({"securityOpt":["no-new-privileges"]}))?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
    }
    Ok(())
}

#[test]
fn ssh_start_missing_container_directs_security_approval_to_up() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    write_config(&f, &json!({"securityOpt":["label=disable"]}))?;
    let output = f
        .command("local")
        .args(["ssh", "demo", "--provider", "local", "--start"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("rerun with sshpod up ... --allow selinux-label-disable"),
        "{stderr}"
    );
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn ssh_start_creates_container_with_provider_approved_security_option() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        write_config(&f, &json!({"securityOpt":["label=disable"]}))?;
        grant_provider(&f, provider)?;
        let output = f
            .command(provider)
            .args(["ssh", "demo", "--provider", provider, "--start"])
            .output()?;
        ensure!(
            output.status.success(),
            "{provider}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert_eq!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|pair| pair.first() == Some(&"--security-opt"))
                .filter_map(|pair| pair.get(1).copied())
                .collect::<Vec<_>>(),
            ["label=disable"]
        );
    }
    Ok(())
}

#[test]
fn valid_security_options_do_not_allow_split_management_arguments() -> Result<()> {
    for provider in ["local", "remote"] {
        for (option, value) in [
            ("--name", "evil"),
            ("--user", "root"),
            ("--entrypoint", "/bin/sh"),
            ("--label", "sshpod.managed=false"),
            ("--networking", "host"),
            ("--pid", "host"),
        ] {
            let f = namespace_fixture(json!([
                "--security-opt",
                "no-new-privileges",
                option,
                value
            ]))?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!output.status.success(), "{provider} {option}");
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains(&format!("runArgs[2] {option:?}: unknown runtime option")),
                "{stderr}"
            );
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn valid_security_options_do_not_allow_joined_or_short_management_arguments() -> Result<()> {
    for provider in ["local", "remote"] {
        for option in [
            "--name=evil",
            "--user=root",
            "--networking=host",
            "--label=sshpod.managed=false",
            "--rm",
            "-d",
            "--detach",
            "-dit",
        ] {
            let f = namespace_fixture(json!(["--security-opt=no-new-privileges", option]))?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!output.status.success(), "{provider} {option}");
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains(&format!("runArgs[1] {option:?}: unknown runtime option")),
                "{stderr}"
            );
            assert!(!f.0.join("create-args").exists());
            assert!(!f.0.join("state").exists());
        }
    }
    Ok(())
}

#[test]
fn merged_security_sources_emit_sorted_argument_pairs() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        write_config(
            &f,
            &json!({
                "securityOpt":["no-new-privileges"],
                "runArgs":["--security-opt=apparmor=unconfined"],
            }),
        )?;
        let output = f
            .command(provider)
            .args([
                "up",
                "demo",
                "--provider",
                provider,
                "--allow",
                "apparmor-unconfined",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let args = fs::read_to_string(f.0.join("create-args"))?;
        let args = args.lines().collect::<Vec<_>>();
        assert_eq!(
            args.iter().filter(|arg| **arg == "--security-opt").count(),
            2
        );
        assert!(args.windows(4).any(|args| args
            == [
                "--security-opt",
                "apparmor=unconfined",
                "--security-opt",
                "no-new-privileges"
            ]));
    }
    Ok(())
}

#[test]
fn up_creates_container_with_approved_seccomp_argument_pair() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        write_config(&f, &json!({"securityOpt":["seccomp=unconfined"]}))?;
        let output = f
            .command(provider)
            .args([
                "up",
                "demo",
                "--provider",
                provider,
                "--allow",
                "seccomp-unconfined",
            ])
            .output()?;
        ensure!(
            output.status.success(),
            "{provider}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert_eq!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|pair| pair.first() == Some(&"--security-opt"))
                .filter_map(|pair| pair.get(1).copied())
                .collect::<Vec<_>>(),
            ["seccomp=unconfined"]
        );
    }
    Ok(())
}

#[test]
fn compose_security_options_are_rejected_without_interpreting_values() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        let marker = f.0.join("initialize-ran");
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&json!({
                "dockerComposeFile":"compose.yaml",
                "service":"app",
                "workspaceFolder":"/workspace",
                "securityOpt":["seccomp=/host/x"],
                "initializeCommand":["touch",marker],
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
                String::from_utf8(output.stdout)?,
                String::from_utf8(output.stderr)?
            );
            assert!(
                text.contains(if action == "check" {
                    "Unsupported: securityOpt"
                } else {
                    "does not support yet: securityOpt"
                }),
                "{text}"
            );
            assert!(!text.contains("seccomp=/host/x"), "{text}");
            assert!(!text.contains("unsupported security option"), "{text}");
            assert!(!marker.exists());
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn creation_failure_propagates_without_retrying_weaker_security_options() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        write_config(
            &f,
            &json!({"securityOpt":["label=disable", "no-new-privileges"]}),
        )?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?.replace(
                "        test -s fingerprint",
                "        printf 'security creation failed\\n' >&2\n        exit 125",
            ),
        )?;
        let output = f
            .command(provider)
            .args([
                "up",
                "demo",
                "--provider",
                provider,
                "--allow",
                "selinux-label-disable",
            ])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains("security creation failed"), "{stderr}");
        let operations = fs::read_to_string(f.0.join("operations"))?;
        assert_eq!(operations.lines().filter(|op| *op == "create").count(), 1);
        assert!(!operations.lines().any(|op| op == "start"));
        assert!(!f.0.join("state").exists());
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert_eq!(
            args.lines()
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|pair| pair.first() == Some(&"--security-opt"))
                .filter_map(|pair| pair.get(1).copied())
                .collect::<Vec<_>>(),
            ["label=disable", "no-new-privileges"]
        );
    }
    Ok(())
}
