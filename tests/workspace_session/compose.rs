//! Verify Compose lifecycle and workspace service configuration at the CLI boundary.

use std::{fs, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Fixture, script};

pub(super) const CONFIG: &str = r#"{
  "dockerComposeFile": "../compose.yaml", "service": "app", "runServices": ["db"],
  "workspaceFolder": "/works", "containerEnv": {"COST": "$42"}, "waitFor": "onCreateCommand",
  "postCreateCommand": "echo create >> trace", "postStartCommand": "echo start >> trace"
}"#;
const SERVICES: &str = "services:\n  app: {image: alpine}\n  db: {image: alpine}\n";

pub(super) fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-compose.sh"),
    )?;
    fs::remove_file(f.0.join("project/.devcontainer.json"))?;
    fs::create_dir(f.0.join("project/.devcontainer"))?;
    fs::write(f.0.join("project/.devcontainer/devcontainer.json"), CONFIG)?;
    fs::write(f.0.join("project/compose.yaml"), SERVICES)?;
    // Model the Linux provider utility even when a macOS host runs the test.
    // Options other than `--` are rejected, as a minimal realpath would.
    // A test can override a path's result with a sourced hook.
    script(
        &f.0.join("realpath"),
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = -- ] || exit 96
path=$2
if [ -f "$HOME/realpath-hook" ]; then . "$HOME/realpath-hook"; fi
[ -e "$path" ] || exit 1
while [ -L "$path" ]; do
    target=$(readlink -- "$path")
    case "$target" in /*) path=$target ;; *) path=$(dirname -- "$path")/$target ;; esac
done
if [ -d "$path" ]; then
    cd -- "$path" && pwd -P
else
    cd -- "$(dirname -- "$path")" && printf '%s/%s\n' "$(pwd -P)" "$(basename -- "$path")"
fi
"#,
    )?;
    Ok(f)
}

pub(super) fn workspace_command(
    f: &Fixture,
    target: &str,
    command: &str,
    args: &[&str],
) -> Result<Output> {
    Ok(f.command(target)
        .current_dir(f.0.join("project"))
        .args([command, "demo", "--provider", target])
        .args(args)
        .output()?)
}

#[test]
fn compose_agent_mount_requires_explicit_creation_and_survives_plain_up() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    for explicit in [false, true] {
        let f = fixture()?;
        let runtime = f.0.join("runtime");
        fs::DirBuilder::new().mode(0o700).create(&runtime)?;
        let config = f.0.join("project/.devcontainer/devcontainer.json");
        fs::write(
            &config,
            r#"{"dockerComposeFile":"../compose.yaml","service":"app","workspaceFolder":"/works"}"#,
        )?;
        let invoke = |args: &[&str]| -> Result<Output> {
            Ok(f.command("local")
                .env("XDG_RUNTIME_DIR", &runtime)
                .args(["up", "demo", "--provider", "local"])
                .args(args)
                .output()?)
        };
        let started = invoke(if explicit { &["--forward-agent"] } else { &[] })?;
        ensure!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
        let path = f.0.join("compose-override");
        let original = fs::read_to_string(&path)?;
        assert_eq!(
            original.contains("/run/sshpod-agent"),
            explicit,
            "{original}"
        );
        if explicit {
            let resumed = invoke(&[])?;
            ensure!(
                resumed.status.success(),
                "{}",
                String::from_utf8_lossy(&resumed.stderr)
            );
            assert_eq!(fs::read_to_string(&path)?, original);
        } else {
            let refused = invoke(&["--forward-agent"])?;
            assert!(!refused.status.success());
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(
                stderr.contains("requires a Compose service created with --forward-agent"),
                "{stderr}"
            );
            assert_eq!(fs::read_to_string(&path)?, original);
        }
    }
    Ok(())
}

#[test]
fn failed_compose_agent_creation_leaves_no_mount_on_opt_out_retry() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let f = fixture()?;
    let runtime = f.0.join("runtime");
    fs::DirBuilder::new().mode(0o700).create(&runtime)?;
    let up = |option: &str| {
        let mut command = f.command("local");
        command.env("XDG_RUNTIME_DIR", &runtime).args([
            "up",
            "demo",
            "--provider",
            "local",
            option,
        ]);
        command
    };
    let failed = up("--forward-agent")
        .env("COMPOSE_FAIL_START", "1")
        .output()?;
    assert!(!failed.status.success());
    assert!(!f.0.join("compose-state").exists());
    let original: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
    let volumes = original
        .pointer("/services/app/volumes")
        .and_then(Value::as_array)
        .context("missing Compose volumes")?;
    let generation = volumes
        .iter()
        .find(|volume| volume["target"] == "/run/sshpod-agent")
        .and_then(|volume| volume.get("source"))
        .and_then(Value::as_str)
        .context("missing attempted agent generation")?;
    succeeded(up("--no-forward-agent").output()?)?;
    let retry = fs::read_to_string(f.0.join("compose-override"))?;
    assert!(!retry.contains("/run/sshpod-agent"), "{retry}");
    assert!(!retry.contains("sshpod.agent-generation"), "{retry}");
    assert!(
        !std::path::Path::new(generation).exists(),
        "orphaned agent generation"
    );
    Ok(())
}

#[test]
fn compose_relabels_only_the_new_checkout_bind_on_selinux_providers() -> Result<()> {
    let f = fixture()?;
    let flag = f.0.join("selinux-enforce");
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replace(
            "exec /bin/sh -c \"$6\"",
            r#"command=$(printf '%s' "$6" | sed "s|/sys/fs/selinux/enforce|$HOME/selinux-enforce|g")
exec /bin/sh -c "$command""#,
        ),
    )?;
    fs::write(&flag, "1")?;
    let run = || workspace_command(&f, "remote", "up", &[]);
    let rendered = || -> Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            f.0.join("compose-override"),
        )?)?)
    };
    let started = run()?;
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let original = rendered()?;
    assert_eq!(
        original.pointer("/services/app/volumes/0/bind/selinux"),
        Some(&Value::String("z".into()))
    );
    assert!(original.pointer("/services/db").is_none());
    fs::remove_file(flag)?;
    let resumed = run()?;
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(rendered()?, original);
    Ok(())
}

#[test]
fn compose_recovery_uses_only_the_recorded_numeric_user_and_container() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        let path = f.0.join("project/.devcontainer/devcontainer.json");
        let mut config: serde_json::Map<String, Value> = serde_json::from_str(CONFIG)?;
        config.insert("remoteUser".into(), Value::String("1234:2345".into()));
        config.insert("postAttachCommand".into(), Value::String("exit 90".into()));
        fs::write(&path, serde_json::to_vec(&config)?)?;
        let started = workspace_command(&f, provider, "up", &[])?;
        ensure!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
        fs::write(&path, "{")?;
        let recovered = workspace_command(&f, provider, "exec", &["--recover", "--", "true"])?;
        ensure!(
            recovered.status.success(),
            "{}",
            String::from_utf8_lossy(&recovered.stderr)
        );
        let args = fs::read_to_string(f.0.join("compose-exec-args"))?;
        assert!(args.contains("--user\n1234:2345\n"), "{args}");
        assert!(args.contains("--workdir\n/works\n"), "{args}");
        let path = f.0.join("sshpod/config.yaml");
        let config = fs::read_to_string(&path)?;
        let changed = config
            .lines()
            .map(|line| {
                let trimmed = line.trim_start();
                if trimmed.starts_with("container: ") {
                    format!(
                        "{:width$}container: {}",
                        "",
                        "f".repeat(64),
                        width = line.len() - trimmed.len()
                    )
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_ne!(config, changed);
        fs::write(&path, changed)?;
        let refused = workspace_command(&f, provider, "exec", &["--recover", "--", "true"])?;
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("session user of this Compose container is unknown"),
            "{stderr}"
        );
    }
    Ok(())
}

#[test]
fn opting_out_suppresses_the_compose_mapping_notice_in_check_and_up() -> Result<()> {
    let f = fixture()?;
    let mut config: serde_json::Map<String, Value> = serde_json::from_str(CONFIG)?;
    config.insert("updateRemoteUserUID".into(), Value::Bool(false));
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    let check = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    let report = String::from_utf8_lossy(&check.stdout);
    for line in [
        "Accepted: waitFor=onCreateCommand; sshpod waits through postStartCommand",
        "Image metadata is not applied to Compose workspaces.",
    ] {
        assert!(report.lines().any(|row| row == line), "{report}");
    }
    let up = workspace_command(&f, "local", "up", &[])?;
    for output in [check, up] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        for stream in [stderr, String::from_utf8_lossy(&output.stdout)] {
            assert!(!stream.contains("automatic user mapping"), "{stream}");
        }
    }
    Ok(())
}

#[test]
fn host_requirements_warn_once_per_compose_project() -> Result<()> {
    let f = fixture()?;
    let mut config: serde_json::Map<String, Value> = serde_json::from_str(CONFIG)?;
    config.insert(
        "hostRequirements".into(),
        serde_json::json!({"cpus": 4_294_967_295_u32, "gpu": true}),
    );
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    let output = workspace_command(&f, "local", "up", &[])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    for warning in [
        "hostRequirements.cpus requires 4294967295",
        "sshpod does not configure GPU access",
    ] {
        assert_eq!(stderr.matches(warning).count(), 1, "{stderr}");
    }
    Ok(())
}

#[test]
fn compose_named_network_keeps_ssh_relay_access() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        succeeded(workspace_command(&f, provider, "up", &[])?)?;
        script(
            &f.0.join("socat"),
            "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
        )?;
        let output = succeeded(workspace_command(
            &f,
            provider,
            "ssh-config",
            &["--stdout", "--port", "22", "--check"],
        )?)?;
        assert!(output.contains("ProxyCommand"));
    }
    Ok(())
}

#[test]
fn compose_ignores_even_a_matching_image_metadata_record() -> Result<()> {
    let f = fixture()?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    succeeded(workspace_command(&f, "local", "exec", &["--", "true"])?)?;
    let argv = fs::read_to_string(f.0.join("compose-exec-args"))?;
    assert!(!argv.lines().any(|arg| arg == "--user"), "{argv}");
    let status: Value = serde_json::from_str(&succeeded(workspace_command(
        &f,
        "local",
        "status",
        &["--output", "json"],
    )?)?)?;
    assert_eq!(
        status.get("image_metadata").and_then(Value::as_str),
        Some("unavailable")
    );
    assert_eq!(status.get("remote_user"), Some(&Value::Null));
    assert_eq!(
        status.get("remote_user_source").and_then(Value::as_str),
        Some("default")
    );
    Ok(())
}

#[test]
fn compose_observed_host_network_blocks_forward_and_checked_ssh_configuration() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        succeeded(workspace_command(&f, provider, "up", &[])?)?;
        let podman = f.0.join("custom podman");
        script(
            &podman,
            &fs::read_to_string(&podman)?
                .replace("compose_project_default", "host")
                .replace(
                    "    'exec '*)",
                    "    'exec '*)\n        echo exec >> \"$HOME/relay-executions\"",
                ),
        )?;
        for (action, args) in [
            ("forward", &["8080:8080"][..]),
            ("ssh-config", &["--port", "22", "--check"][..]),
        ] {
            let output = workspace_command(&f, provider, action, args)?;
            assert!(!output.status.success());
            assert_eq!(output.stdout, [] as [u8; 0]);
            let error = String::from_utf8(output.stderr)?;
            assert!(
                error.contains("cannot relay ports for host-network"),
                "{error}"
            );
            assert!(!error.contains("SSH identification line"), "{error}");
            assert!(!f.0.join("relay-executions").exists());
        }
    }
    Ok(())
}

pub(super) fn succeeded(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn compose_attach_and_exec_keep_custom_socket_after_one_default_warning() -> Result<()> {
    let f = fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    fs::write(
        &settings,
        fs::read_to_string(&settings)?
            .replace("type: local", "type: local\n    forwardAgent: true"),
    )?;
    let default_up = workspace_command(&f, "local", "up", &[])?;
    assert!(succeeded(default_up)?.contains("created and started"));
    let explicit_up = workspace_command(&f, "local", "up", &["--forward-agent"])?;
    assert!(!explicit_up.status.success());
    assert!(
        String::from_utf8(explicit_up.stderr)?
            .contains("requires a Compose service created with --forward-agent")
    );
    let rebuild = workspace_command(&f, "local", "rebuild", &["--forward-agent"])?;
    assert!(!rebuild.status.success());
    assert!(String::from_utf8(rebuild.stderr)?.contains("Compose"));
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.replace(
            "cd \"$HOME/project\"",
            r#"if [ "$2" = -i ]; then
            printf '%s\n' "$@"
            previous=
            for arg do [ "$previous" != --env-file ] || cat "$arg"; previous=$arg; done
            exit 0
        fi
        cd "$HOME/project""#,
        ),
    )?;
    for (action, args) in [
        ("ssh", &["--start", "--env", "SSH_AUTH_SOCK=/custom"][..]),
        ("exec", &["--env", "SSH_AUTH_SOCK=/custom", "--", "true"]),
    ] {
        let output = workspace_command(&f, "local", action, args)?;
        assert_eq!(
            String::from_utf8_lossy(&output.stderr)
                .matches("requires a Compose service created with --forward-agent")
                .count(),
            1
        );
        assert!(
            succeeded(output)?
                .lines()
                .any(|arg| arg == "SSH_AUTH_SOCK=/custom")
        );
        let output =
            workspace_command(&f, "local", action, &[&["--forward-agent"], args].concat())?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8(output.stderr)?
                .contains("requires a Compose service created with --forward-agent")
        );
    }
    Ok(())
}

#[test]
fn starts_stops_and_deletes_the_stack_on_both_providers() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture()?;
        let up = workspace_command(&f, target, "up", &[])?;
        assert_eq!(
            String::from_utf8_lossy(&up.stderr)
                .matches("automatic user mapping is not applied to Compose workspaces yet")
                .count(),
            1
        );
        assert_eq!(
            String::from_utf8_lossy(&up.stderr)
                .matches("Image metadata is not applied to Compose workspaces.")
                .count(),
            1
        );
        assert!(succeeded(up)?.contains("created and started"));
        let contents: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
        let check = |pointer, expected: &str| {
            assert_eq!(
                contents.pointer(pointer).and_then(Value::as_str),
                Some(expected)
            );
        };
        check("/services/app/working_dir", "/works");
        check(
            "/services/app/container_name",
            super::hashed_demo_name(target),
        );
        check("/services/app/environment/COST", "$$42");
        check("/services/app/environment/SSHPOD_WORKSPACE_ID", "demo");
        check("/services/app/volumes/0/target", "/works");
        assert!(
            succeeded(workspace_command(&f, target, "status", &[])?)?.contains("State: running")
        );
        assert_eq!(
            succeeded(workspace_command(
                &f,
                target,
                "exec",
                &["--", "cat", "trace"]
            )?)?,
            "create\nstart\n"
        );

        assert!(succeeded(workspace_command(&f, target, "up", &[])?)?.contains("reused"));
        let rebuild = workspace_command(&f, target, "rebuild", &[])?;
        assert!(!rebuild.status.success());
        assert!(
            String::from_utf8_lossy(&rebuild.stderr).contains("rebuild does not support Compose")
        );
        succeeded(workspace_command(&f, target, "down", &[])?)?;
        assert!(
            succeeded(workspace_command(&f, target, "status", &[])?)?.contains("State: exited")
        );
        assert!(succeeded(workspace_command(&f, target, "up", &[])?)?.contains("started"));
        assert_eq!(
            fs::read_to_string(f.0.join("project/trace"))?,
            "create\nstart\nstart\n"
        );
        succeeded(workspace_command(&f, target, "delete", &[])?)?;
        assert!(!f.0.join("compose-state").exists());
        assert!(f.0.join("project/trace").exists());
        assert_eq!(
            fs::read_to_string(f.0.join("compose-events"))?,
            "-- app db\n-- app db\nstop\n-- app db\ndown\n"
        );
    }
    Ok(())
}

#[test]
fn rejects_foreign_or_changed_stack_and_invalid_service_selection() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("project/.devcontainer/devcontainer.json");
    let compose = f.0.join("project/compose.yaml");
    fs::write(&config, CONFIG.replace("\"db\"", "\"-db\""))?;
    let invalid = workspace_command(&f, "local", "up", &[])?;
    assert!(!invalid.status.success());
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("invalid or undefined Compose service")
    );

    fs::write(
        &config,
        CONFIG.replace("../compose.yaml", "../../outside.yaml"),
    )?;
    fs::write(f.0.join("outside.yaml"), SERVICES)?;
    let outside = workspace_command(&f, "local", "up", &[])?;
    assert!(!outside.status.success());
    assert!(String::from_utf8_lossy(&outside.stderr).contains("within the workspace checkout"));
    assert!(!f.0.join("compose-events").exists());

    fs::write(&config, CONFIG)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    fs::write(&compose, SERVICES.replace("alpine", "busybox"))?;
    let drift = workspace_command(&f, "local", "up", &[])?;
    assert!(!drift.status.success());
    assert!(String::from_utf8_lossy(&drift.stderr).contains("Compose configuration drift"));
    let log = succeeded(workspace_command(&f, "local", "logs", &[])?)?;
    assert!(log.contains("Compose configuration drift blocked workspace startup"));

    fs::write(f.0.join("compose-project"), "unrelated-project")?;
    for action in ["down", "delete"] {
        let denied = workspace_command(&f, "local", action, &[])?;
        assert!(!denied.status.success());
        assert!(
            String::from_utf8_lossy(&denied.stderr)
                .contains("does not match the saved Compose project")
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn resumes_a_failed_creation_hook_in_the_existing_compose_service() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("project/.devcontainer/devcontainer.json");
    let setup = CONFIG
        .replace(
            "\"postCreateCommand\"",
            "\"onCreateCommand\": \"echo on-create >> trace\", \"postCreateCommand\"",
        )
        .replace(
            "echo create >> trace",
            "test -f ready && echo create >> trace",
        );
    fs::write(&config, setup)?;
    let failed = workspace_command(&f, "local", "up", &[])?;
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("postCreateCommand failed"));
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "on-create\n"
    );
    fs::write(f.0.join("project/ready"), "")?;
    assert!(succeeded(workspace_command(&f, "local", "up", &[])?)?.contains("reused"));
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "on-create\ncreate\nstart\n"
    );
    Ok(())
}

#[test]
fn stack_cleanup_and_replacement_preserve_its_namespace_without_the_compose_file() -> Result<()> {
    let f = fixture()?;
    let path = f.0.join("project/compose.yaml");
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let project = fs::read_to_string(f.0.join("compose-project"))?;
    fs::remove_file(&path)?;
    succeeded(workspace_command(&f, "local", "down", &[])?)?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    fs::write(path, SERVICES)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, project);
    Ok(())
}

#[test]
fn detects_resolved_environment_drift_before_reusing_the_stack() -> Result<()> {
    let f = fixture()?;
    let path = f.0.join("project/.env");
    fs::write(&path, r#"{"MODE":"initial"}"#)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    fs::write(&path, r#"{"MODE":"changed"}"#)?;
    let drift = workspace_command(&f, "local", "up", &[])?;
    assert!(!drift.status.success());
    assert!(String::from_utf8_lossy(&drift.stderr).contains("Compose configuration drift"));
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn retries_changed_compose_configuration_if_no_service_was_created() -> Result<()> {
    let f = fixture()?;
    let failed = f
        .command("local")
        .current_dir(f.0.join("project"))
        .env("COMPOSE_FAIL_START", "1")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!failed.status.success());
    assert!(!f.0.join("compose-state").exists());
    let project = fs::read_to_string(f.0.join("compose-project"))?;
    fs::write(
        f.0.join("project/compose.yaml"),
        SERVICES.replace("alpine", "busybox"),
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, project);
    Ok(())
}

#[test]
fn selects_a_profiled_primary_with_the_default_services() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        CONFIG.replace(r#", "runServices": ["db"]"#, ""),
    )?;
    fs::write(
        f.0.join("project/compose.yaml"),
        SERVICES.replace(
            "app: {image: alpine}",
            "app: {image: alpine, profiles: [dev]}",
        ),
    )?;
    fs::write(
        f.0.join("compose-model"),
        r#"{"services":{"app":{"image":"alpine","profiles":["dev"]},"db":{"image":"alpine"}}}"#,
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(
        fs::read_to_string(f.0.join("compose-events"))?,
        "-- app db\n"
    );
    Ok(())
}

#[test]
fn retains_compose_namespace_if_a_symlinked_checkout_is_removed_before_delete() -> Result<()> {
    let f = fixture()?;
    let project = f.0.join("project");
    let link = f.0.join("project-link");
    std::os::unix::fs::symlink(&project, &link)?;
    let config = f.0.join("sshpod/config.yaml");
    let bindings = fs::read_to_string(&config)?;
    let aliased = bindings.replacen(
        &format!("source: '{}'", project.display()),
        &format!("source: '{}'", link.display()),
        1,
    );
    assert_ne!(aliased, bindings);
    fs::write(config, aliased)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let original = fs::read_to_string(f.0.join("compose-project"))?;
    let saved = f.0.join("saved-checkout");
    fs::rename(&project, &saved)?;
    succeeded(
        f.command("local")
            .args(["delete", "demo", "--provider", "local"])
            .output()?,
    )?;
    fs::rename(saved, &project)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(fs::read_to_string(f.0.join("compose-project"))?, original);
    Ok(())
}

pub(super) fn compose_fingerprint(config: &str) -> Option<&str> {
    config
        .lines()
        .find_map(|line| line.trim().strip_prefix("fingerprint: "))
}

fn service_name(f: &Fixture) -> Result<String> {
    let contents: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
    contents
        .pointer("/services/app/container_name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing workspace service name"))
}

#[test]
fn legacy_compose_binding_keeps_its_name_and_fingerprint() -> Result<()> {
    let f = fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    let recorded = "      containerName: sshpod-demo-local\n";
    fs::write(
        &settings,
        format!(
            "{}targetOptions:\n  demo:\n    local:\n{recorded}",
            fs::read_to_string(&settings)?
        ),
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let saved = fs::read_to_string(&settings)?;
    let fingerprint = compose_fingerprint(&saved).map(str::to_owned);
    ensure!(
        fingerprint.is_some(),
        "missing Compose fingerprint: {saved}"
    );
    // An earlier release saved the Compose state without the name.
    let legacy = saved.replace(recorded, "");
    ensure!(legacy != saved, "missing recorded name: {saved}");

    for remove_service in [false, true] {
        fs::write(&settings, &legacy)?;
        if remove_service {
            fs::remove_file(f.0.join("compose-state"))?;
        }
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        assert_eq!(service_name(&f)?, "sshpod-demo-local");
        let resumed = fs::read_to_string(&settings)?;
        assert_eq!(compose_fingerprint(&resumed), fingerprint.as_deref());
        assert!(resumed.contains(recorded), "{resumed}");
    }

    fs::write(&settings, &legacy)?;
    let events = fs::read_to_string(f.0.join("compose-events"))?;
    let output = f
        .command("local")
        .env("COMPOSE_OWNER", "other")
        .current_dir(f.0.join("project"))
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("is held by a container that does not belong to workspace"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(f.0.join("compose-events"))?, events);
    assert_eq!(fs::read_to_string(&settings)?, legacy);
    Ok(())
}

#[test]
fn new_compose_binding_uses_and_records_the_hashed_name() -> Result<()> {
    let f = fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    let original = fs::read_to_string(&settings)?;
    let providers = original
        .split("workspaces:")
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing fixture providers"))?;
    fs::write(&settings, providers)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(service_name(&f)?, super::DEMO_LOCAL);
    let saved = fs::read_to_string(&settings)?;
    assert!(
        saved.contains(&format!("containerName: {}\n", super::DEMO_LOCAL)),
        "{saved}"
    );
    succeeded(workspace_command(&f, "local", "down", &[])?)?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    Ok(())
}

/// sshpod never maps a Compose service's user, so even a mapping label that
/// matches the service's fingerprint cannot name a recovery session's user.
#[test]
fn compose_recovery_is_refused_whatever_the_mapping_label_says() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture()?;
        succeeded(workspace_command(&f, target, "up", &[])?)?;
        let services = fs::read_to_string(f.0.join("compose-override"))?;
        let (_, rest) = services
            .split_once(r#""sshpod.fingerprint":""#)
            .context("missing fingerprint label")?;
        let fingerprint = rest.split('"').next().context("unterminated label")?;
        let label = format!(
            r#","sshpod.user-mapping":"v1:{fingerprint}:auto:1001:1002:0:0:remoteUser=dev""#
        );
        fs::write(
            f.0.join("project/.devcontainer/devcontainer.json"),
            "{\"dockerComposeFile\": SENTINEL",
        )?;
        let executed = fs::read_to_string(f.0.join("compose-exec-args")).unwrap_or_default();
        let output = f
            .command(target)
            .current_dir(f.0.join("project"))
            .env("COMPOSE_LABELS", label)
            .args([
                "exec",
                "demo",
                "--provider",
                target,
                "--recover",
                "--",
                "true",
            ])
            .output()?;
        assert!(!output.status.success(), "{target}");
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr
                .contains("cannot recover: the session user of this Compose container is unknown"),
            "{target}: {stderr}"
        );
        assert!(!stderr.contains("SENTINEL"), "{target}: {stderr}");
        assert_eq!(
            fs::read_to_string(f.0.join("compose-exec-args")).unwrap_or_default(),
            executed,
            "{target}"
        );
    }
    Ok(())
}

#[test]
fn deleting_an_already_deleted_stack_keeps_its_retained_namespace() -> Result<()> {
    let f = fixture()?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    let settings = f.0.join("sshpod/config.yaml");
    let deleted = fs::read_to_string(&settings)?;
    let saved: Value = serde_saphyr::from_str(&deleted)?;
    assert!(saved.pointer("/workspaces/demo/targets/local").is_none());
    assert!(saved.pointer("/workspaces/demo/targets/remote").is_some());
    let retained = saved
        .get("retainedComposeProjects")
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len);
    assert_eq!(retained, 1);

    // The retry must not reach the runtime at all.
    script(&f.0.join("custom podman"), "#!/bin/sh\nexit 99\n")?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    assert_eq!(fs::read_to_string(&settings)?, deleted);
    Ok(())
}
