//! Runtime argument policy across static checks and provider execution.

use crate::Patch as _;
use std::fs;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Fixture, script};

#[path = "runtime_options/app_port.rs"]
mod app_port;
#[path = "runtime_options/approval.rs"]
mod approval;
#[path = "runtime_options/capabilities.rs"]
mod capabilities;
#[path = "runtime_options/drift.rs"]
mod drift;
#[path = "runtime_options/features.rs"]
mod features;
#[path = "runtime_options/init.rs"]
mod init;
#[path = "runtime_options/network.rs"]
mod network;
#[path = "runtime_options/raw.rs"]
mod raw;
#[path = "runtime_options/security_options.rs"]
mod security_options;

fn namespace_fixture(args: Value) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    write_namespace(&f, args)?;
    script(
        &f.0.join("custom podman"),
        &include_str!("../fixtures/podman-lifecycle.sh").patch(
            "cd \"$HOME\"\n",
            "cd \"$HOME\"\nprintf '%s\\n' \"$1\" >> operations\n",
        ),
    )?;
    Ok(f)
}

fn write_namespace(f: &Fixture, args: Value) -> Result<()> {
    let mut config = json!({
        "image":"base",
        "workspaceFolder":"/workspaces/project",
        "workspaceMount":"type=bind,source=/src,target=/workspace"
    });
    if !args.is_null() {
        config
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("config object"))?
            .insert("runArgs".into(), args);
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    Ok(())
}

#[test]
fn legacy_namespace_prefix_substitution_preserves_baseline_on_both_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        for value in [None, Some("--userns"), Some("--init"), Some("--privileged")] {
            let f = namespace_fixture(json!(["${localEnv:USERNS_FLAG:--userns}=keep-id"]))?;
            if provider == "remote" {
                let ssh = f.0.join("ssh");
                let contents = fs::read_to_string(&ssh)?;
                let environment = value.map_or_else(
                    || "unset USERNS_FLAG".to_owned(),
                    |value| format!("USERNS_FLAG='{value}'; export USERNS_FLAG"),
                );
                script(
                    &ssh,
                    &contents.patch("exec /bin/sh", &format!("{environment}\nexec /bin/sh")),
                )?;
            }
            let mut command = f.command(provider);
            command.env_remove("USERNS_FLAG");
            if let Some(value) = value {
                command.env("USERNS_FLAG", value);
            }
            let output = command
                .args(["up", "demo", "--provider", provider])
                .output()?;
            let accepted = value.is_none_or(|value| value == "--userns");
            assert_eq!(
                output.status.success(),
                accepted,
                "{provider} {value:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if accepted {
                assert_eq!(
                    fs::read_to_string(f.0.join("create-args"))?
                        .lines()
                        .filter(|arg| arg.starts_with("--userns"))
                        .collect::<Vec<_>>(),
                    ["--userns=keep-id"]
                );
                assert_eq!(
                    fs::read_to_string(f.0.join("fingerprint"))?,
                    "v1:07b167deed874068653fe26e2aa1b110bac434d987f490aa6a4fe2484c4190d0"
                );
            } else {
                assert!(String::from_utf8(output.stderr)?.contains("invalid resolved value"));
                assert!(!f.0.join("create-args").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn split_literal_namespace_passes_static_check_without_runtime_deferral() -> Result<()> {
    let f = namespace_fixture(json!(["--userns", "keep-id"]))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = format!(
        "{}{}",
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?
    );
    assert!(!text.contains("Unsupported"), "{text}");
    assert!(!text.contains("Needs provider: runArgs"), "{text}");
    Ok(())
}

#[test]
fn dockerfile_namespaces_accept_split_and_provider_values() -> Result<()> {
    for provider in ["local", "remote"] {
        for args in [
            json!(["--userns", "keep-id"]),
            json!(["--userns", "${localEnv:NS}"]),
            json!(["--init", "--userns", "${localEnv:NS}"]),
        ] {
            let f = namespace_fixture(args.clone())?;
            fs::write(
                f.0.join("project/.devcontainer.json"),
                serde_json::to_vec(&json!({
                    "build":{"dockerfile":"Dockerfile"}, "runArgs":args,
                    "workspaceMount":"type=bind,source=/src,target=/workspace"
                }))?,
            )?;
            fs::write(f.0.join("project/Dockerfile"), "FROM base\n")?;
            let podman = f.0.join("custom podman");
            let contents = fs::read_to_string(&podman)?;
            script(
                &podman,
                &contents.patch(
                    "    create)",
                    "    build) printf '%s\\n' \"$@\" > build-args; echo \"$CID\" ;;\n    create)",
                ),
            )?;
            if provider == "remote" {
                let ssh = f.0.join("ssh");
                let contents = fs::read_to_string(&ssh)?;
                script(
                    &ssh,
                    &contents.patch("exec /bin/sh", "NS=keep-id; export NS\nexec /bin/sh"),
                )?;
            }
            let output = f
                .command(provider)
                .env(
                    "NS",
                    if provider == "local" {
                        "keep-id"
                    } else {
                        "client-value"
                    },
                )
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{provider} {args}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(f.0.join("build-args").exists());
            assert_eq!(
                fs::read_to_string(f.0.join("create-args"))?
                    .lines()
                    .filter(|arg| *arg == "--init")
                    .count(),
                usize::from(args.get(0).context("first runtime argument")? == "--init")
            );
            assert_eq!(
                fs::read_to_string(f.0.join("create-args"))?
                    .lines()
                    .filter(|arg| arg.starts_with("--userns"))
                    .collect::<Vec<_>>(),
                ["--userns=keep-id"]
            );
        }
    }
    Ok(())
}

#[test]
fn ssh_environment_output_is_bounded_without_exposing_payloads() -> Result<()> {
    let f = namespace_fixture(json!(["--userns", "${localEnv:NS}"]))?;
    script(
        &f.0.join("printenv"),
        "#!/bin/sh\ni=0\nwhile [ \"$i\" -lt 8192 ]; do printf SENTINEL_ENV; i=$((i+1)); done\necho\nexit 0\n",
    )?;
    let output = f
        .command("remote")
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("provider variable \"NS\" exceeds the 64 KiB limit"),
        "{stderr}"
    );
    assert!(
        stderr.contains("could not resolve a provider variable referenced by runArgs[1]"),
        "{stderr}"
    );
    assert!(!stderr.contains("SENTINEL_ENV"), "{stderr}");
    assert!(!stderr.contains("does not support yet"), "{stderr}");
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn container_environment_substitution_rejects_non_utf8_ssh_values() -> Result<()> {
    let f = namespace_fixture(json!([]))?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&json!({
            "image":"base", "containerEnv":{"VALUE":"${localEnv:NS}"},
            "workspaceMount":"type=bind,source=/src,target=/workspace"
        }))?,
    )?;
    script(
        &f.0.join("printenv"),
        "#!/bin/sh\nprintf 'SENTINEL_ENV\\377\\n'\n",
    )?;
    let output = f
        .command("remote")
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("provider variable \"NS\" is not valid UTF-8"),
        "{stderr}"
    );
    assert!(
        stderr.contains("could not resolve a provider variable referenced by containerEnv.VALUE"),
        "{stderr}"
    );
    assert!(!stderr.contains("SENTINEL_ENV"), "{stderr}");
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn joined_split_and_provider_namespaces_preserve_argv_and_baseline_fingerprints() -> Result<()> {
    for provider in ["local", "remote"] {
        for (namespace, fingerprint) in [
            (
                None,
                "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b",
            ),
            (
                Some("keep-id"),
                "v1:07b167deed874068653fe26e2aa1b110bac434d987f490aa6a4fe2484c4190d0",
            ),
            (
                Some("keep-id:uid=1000,gid=1000"),
                "v1:e488adaed8481f88eac2d41055c1964565d164313144e2d1e59c77d668780ebe",
            ),
            (
                Some("keep-id:uid=0001,gid=02"),
                "v1:9d04bec4a725e8ceaa4e23d17a61f7b4bde7f174bfcadb088582db7cb090e91d",
            ),
        ] {
            let joined = namespace.map(|value| format!("--userns={value}"));
            let forms = namespace.map_or_else(
                || vec![Value::Null, json!([])],
                |value| {
                    vec![
                        json!([format!("--userns={value}")]),
                        json!(["--userns", value]),
                        json!(["--userns", "${localEnv:NS}"]),
                        json!(["${localEnv:PROVIDER_RUN_ARG}"]),
                    ]
                },
            );
            for args in forms {
                let f = namespace_fixture(args.clone())?;
                // The SSH fixture gets these values on its provider side.
                if provider == "remote" {
                    let ssh = f.0.join("ssh");
                    let contents = fs::read_to_string(&ssh)?;
                    script(&ssh, &contents.patch(
                        "exec /bin/sh",
                        &format!(
                            "NS='{}'; PROVIDER_RUN_ARG='{}'; export NS PROVIDER_RUN_ARG\nexec /bin/sh",
                            namespace.unwrap_or(""), joined.as_deref().unwrap_or("")
                        ),
                    ))?;
                }
                let output = f
                    .command(provider)
                    .env(
                        "NS",
                        if provider == "remote" {
                            "client-value"
                        } else {
                            namespace.unwrap_or("")
                        },
                    )
                    .env(
                        "PROVIDER_RUN_ARG",
                        if provider == "remote" {
                            "client-value"
                        } else {
                            joined.as_deref().unwrap_or("")
                        },
                    )
                    .args(["up", "demo", "--provider", provider])
                    .output()?;
                ensure!(
                    output.status.success(),
                    "{provider} {args}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    fs::read_to_string(f.0.join("fingerprint"))?,
                    fingerprint,
                    "{provider} {args}"
                );
                let captured = fs::read_to_string(f.0.join("create-args"))?;
                let namespaces: Vec<_> = captured
                    .lines()
                    .filter(|arg| arg.starts_with("--userns"))
                    .collect();
                assert_eq!(
                    namespaces,
                    joined.iter().map(String::as_str).collect::<Vec<_>>(),
                    "{provider} {args}: {captured}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn runtime_errors_prevent_initialize_and_creation_on_local_and_ssh() -> Result<()> {
    for provider in ["local", "remote"] {
        for args in [
            json!(["--privileged"]),
            json!(["--security-opt", "seccomp=/profile"]),
            json!(["--cap-add", "NOT_A_CAPABILITY"]),
            json!(["--network", "bridge"]),
            json!(["--pid", "host"]),
            json!(["--name", "other"]),
            json!(["--user", "root"]),
            json!(["--entrypoint", "/bin/sh"]),
            json!(["--label", "sshpod.workspace=evil"]),
            json!(["-u0"]),
            json!(["-vd"]),
            json!(["-v/:/host"]),
            json!(["--volume=/:/host"]),
            json!(["--userns=--privileged"]),
            json!(["--userns", "${localEnv:NS:SENTINEL_DEFAULT}"]),
            json!(["${localEnv:PROVIDER_RUN_ARG:SENTINEL_DEFAULT}"]),
            json!(["--userns", "${localEnv:NS}", "--rm"]),
        ] {
            let f = namespace_fixture(args.clone())?;
            let marker = f.0.join("initialize-ran");
            fs::write(
                f.0.join("project/.devcontainer.json"),
                serde_json::to_vec(&json!({
                    "image":"base", "runArgs":args, "initializeCommand":["touch", marker]
                }))?,
            )?;
            for action in ["up", "rebuild"] {
                // Rebuild requires an existing managed container; the original
                // fixture supplies inspection without creating anything.
                if action == "rebuild" {
                    fs::write(f.0.join("state"), "running\n")?;
                    fs::write(f.0.join("fingerprint"), "v1:existing")?;
                }
                let output = f
                    .command(provider)
                    .env("NS", "SENTINEL_ENV")
                    .env("PROVIDER_RUN_ARG", "--privileged")
                    .args([action, "demo", "--provider", provider])
                    .output()?;
                assert!(!output.status.success(), "{provider} {action} {args}");
                let text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(text.contains("runArgs["), "{provider} {action}: {text}");
                assert_eq!(
                    text.matches("runArgs[0]").count(),
                    usize::from(text.contains("runArgs[0]")),
                    "{text}"
                );
                for secret in ["SENTINEL_DEFAULT", "SENTINEL_ENV"] {
                    assert!(!text.contains(secret), "{text}");
                }
                assert!(!marker.exists(), "{provider} {action}");
                assert!(!f.0.join("create-args").exists(), "{provider} {action}");
            }
        }
    }
    Ok(())
}

#[test]
fn check_aggregates_static_errors_and_only_defers_valid_structure() -> Result<()> {
    for (args, pending, diagnostic) in [
        (json!(["--userns", "${localEnv:NS}"]), true, None),
        (json!(["${localEnv:PROVIDER_RUN_ARG}"]), true, None),
        (
            json!(["${localEnv:USERNS_FLAG:--userns}=keep-id"]),
            true,
            None,
        ),
        (
            json!(["--userns=${localEnv:NS"]),
            false,
            Some("invalid value"),
        ),
        (
            json!(["--userns=${containerEnv:NS}"]),
            false,
            Some("invalid value"),
        ),
        (
            json!(["--userns=${unknown:x}"]),
            false,
            Some("invalid value"),
        ),
        (
            json!(["--privileged${localEnv:X}"]),
            false,
            Some(r#"runArgs[0] "--privileged${localEnv:X}": option names must be literal"#),
        ),
        (
            json!(["--name=evil${localEnv:X}"]),
            false,
            Some(r#"runArgs[0] "--name=evil${localEnv:X}": unknown runtime option"#),
        ),
        (json!(["--hostname=${localEnv:H}"]), true, None),
        (
            json!(["${localEnv:INCOMPLETE"]),
            false,
            Some(r#"runArgs[0] "${localEnv:INCOMPLETE": invalid value"#),
        ),
        (
            json!(["--userns=${localEnv:NS}", "--privileged"]),
            false,
            Some(
                r#"runArgs[1] "--privileged": runtime setting "privileged" is always rejected; approval cannot enable it."#,
            ),
        ),
        (
            json!(["--userns", "${localEnv:NS}", "--userns=keep-id"]),
            false,
            Some("repeated single-valued option"),
        ),
        (
            json!(["--${localEnv:NAME:SENTINEL_DEFAULT}", "keep-id"]),
            false,
            Some("option names must be literal"),
        ),
    ] {
        let f = namespace_fixture(args.clone())?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&json!({
                "image":"base","runArgs":args,"init":true
            }))?,
        )?;
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .env("NS", "SENTINEL_ENV")
            .env("NAME", "SENTINEL_ENV")
            .args(["check", "--config", ".devcontainer.json"])
            .output()?;
        assert_eq!(output.status.success(), diagnostic.is_none());
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!text.contains("Unsupported: init"), "{text}");
        assert_eq!(
            text.contains("Needs provider: runArgs variable resolution"),
            pending,
            "{text}"
        );
        if let Some(diagnostic) = diagnostic {
            assert!(text.contains(diagnostic), "{text}");
        }
        assert!(!text.contains("SENTINEL_DEFAULT"), "{text}");
        assert!(!text.contains("SENTINEL_ENV"), "{text}");
    }
    Ok(())
}

#[test]
fn every_environment_scope_default_is_redacted_in_check_and_up() -> Result<()> {
    for scope in ["localEnv", "env", "containerEnv"] {
        for end in ["}", ""] {
            for option in ["--unknown=", "--userns="] {
                let element = format!("{option}${{{scope}:NS:SENTINEL_DEFAULT{end}");
                let f = namespace_fixture(json!([element]))?;
                for action in ["check", "up"] {
                    let mut command = f.command("local");
                    command
                        .current_dir(f.0.join("project"))
                        .env("NS", "SENTINEL_ENV");
                    if action == "check" {
                        command.args(["check", "--config", ".devcontainer.json"]);
                    } else {
                        command.args(["up", "demo", "--provider", "local"]);
                    }
                    let output = command.output()?;
                    let text = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    let pending = action == "check"
                        && option == "--userns="
                        && scope != "containerEnv"
                        && end == "}";
                    assert_eq!(output.status.success(), pending, "{text}");
                    if !pending {
                        assert!(text.contains("runArgs[0]"), "{text}");
                    }
                    for secret in ["SENTINEL_DEFAULT", "SENTINEL_ENV"] {
                        assert!(!text.contains(secret), "{text}");
                    }
                    assert!(!f.0.join("create-args").exists());
                }
            }
        }
    }
    Ok(())
}

#[test]
fn compose_run_args_have_one_blanket_error_without_environment_lookups() -> Result<()> {
    for provider in ["local", "remote"] {
        for args in [
            json!([]),
            json!(["--userns=keep-id"]),
            json!(["--unknown"]),
            json!(["--userns=${localEnv:NS}"]),
            json!(["${localEnv:PROVIDER_RUN_ARG}"]),
        ] {
            let f = namespace_fixture(args.clone())?;
            let marker = f.0.join("initialize-ran");
            fs::write(
                f.0.join("project/.devcontainer.json"),
                serde_json::to_vec(&json!({
                    "dockerComposeFile":"compose.yaml", "service":"app",
                    "workspaceFolder":"/workspace", "runArgs":args,
                    "initializeCommand":["touch",marker]
                }))?,
            )?;
            script(
                &f.0.join("printenv"),
                "#!/bin/sh\ntouch \"$HOME/printenv-ran\"\nexit 255\n",
            )?;
            let checked = f
                .command(provider)
                .current_dir(f.0.join("project"))
                .args(["check", "--config", ".devcontainer.json"])
                .output()?;
            assert!(!checked.status.success());
            let up = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!up.status.success());
            for output in [checked, up] {
                let stderr = String::from_utf8(output.stderr)?;
                assert!(
                    stderr
                        .contains("`runArgs` is only valid for image or Dockerfile configurations"),
                    "{stderr}"
                );
                assert!(stderr.contains("/runArgs"), "{stderr}");
                assert!(!stderr.contains("runArgs["), "{stderr}");
            }
            assert!(!f.0.join("printenv-ran").exists());
            assert!(!marker.exists());
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn variable_resolution_failures_retain_their_safe_causes() -> Result<()> {
    for provider in ["local", "remote"] {
        for (value, cause) in [
            (
                "${localEnv:INVALID-NAME:SENTINEL_DEFAULT}",
                "invalid environment variable name",
            ),
            (
                "${containerEnv:NS:SENTINEL_DEFAULT}",
                "containerEnv variables are supported only in remoteEnv",
            ),
        ] {
            let f = namespace_fixture(json!(["--userns", value]))?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            assert!(stderr.contains("runArgs[1]"), "{stderr}");
            assert!(stderr.contains(cause), "{stderr}");
            assert!(!stderr.contains("does not support yet"), "{stderr}");
            let log = fs::read_to_string(f.0.join(format!("sshpod/logs/demo/{provider}.log")))?;
            assert!(
                log.contains("Could not resolve variables in the Dev Container configuration"),
                "{log}"
            );
            assert!(!stderr.contains("invalid resolved value"), "{stderr}");
            assert!(!stderr.contains("SENTINEL_DEFAULT"), "{stderr}");
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn ssh_environment_failures_distinguish_disconnects_and_invalid_utf8() -> Result<()> {
    // Variables are read for the whole operation before any element resolves.
    // A failed read names no element; a rejected value names the first
    // element that references it. A remote program's own 255 cannot pose as
    // an SSH disconnect, and neither output stream of a failed read appears.
    for (body, cause, element) in [
        (
            "echo SENTINEL_ENV >&2\nexit 42\n",
            "reading variables on provider \"remote\" failed (exit status: 3)",
            false,
        ),
        (
            "echo 'SENTINEL_ENV disconnected' >&2\nexit 255\n",
            "reading variables on provider \"remote\" failed (exit status: 3)",
            false,
        ),
        (
            "printf 'SENTINEL_ENV\\377\\n'\n",
            "provider variable \"NS\" is not valid UTF-8",
            true,
        ),
    ] {
        let f = namespace_fixture(json!(["--userns", "${localEnv:NS}"]))?;
        script(&f.0.join("printenv"), &format!("#!/bin/sh\n{body}"))?;
        let output = f
            .command("remote")
            .args(["up", "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains(cause), "{stderr}");
        assert_eq!(
            stderr.contains("could not resolve a provider variable referenced by runArgs[1]"),
            element,
            "{stderr}"
        );
        assert!(!stderr.contains("is unreachable"), "{stderr}");
        assert!(!stderr.contains("does not support yet"), "{stderr}");
        assert!(!stderr.contains("invalid resolved value"), "{stderr}");
        assert!(!stderr.contains("SENTINEL_ENV"), "{stderr}");
        let log = fs::read_to_string(f.0.join("sshpod/logs/demo/remote.log"))?;
        assert!(
            log.contains("Could not resolve variables in the Dev Container configuration"),
            "{log}"
        );
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn local_invalid_utf8_environment_values_do_not_leak_through_error_sources() -> Result<()> {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let f = namespace_fixture(json!(["--userns", "${localEnv:NS}"]))?;
    let output = f
        .command("local")
        .env("NS", OsString::from_vec(b"SENTINEL_ENV\xff".to_vec()))
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("could not resolve a variable in this element"),
        "{stderr}"
    );
    assert!(
        stderr.contains("host variable is not valid UTF-8"),
        "{stderr}"
    );
    assert!(!stderr.contains("SENTINEL_ENV"), "{stderr}");
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn rebuild_accepts_split_and_provider_resolved_namespaces() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--userns=keep-id"]))?;
        script(
            &f.0.join("custom podman"),
            include_str!("../fixtures/podman-rebuild.sh"),
        )?;
        if provider == "remote" {
            let ssh = f.0.join("ssh");
            let contents = fs::read_to_string(&ssh)?;
            script(
                &ssh,
                &contents.patch(
                    "exec /bin/sh",
                    "NS='keep-id:uid=0001,gid=02'; export NS\nexec /bin/sh",
                ),
            )?;
        }
        let created = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        for args in [
            json!(["--userns", "keep-id:uid=0001,gid=02"]),
            json!(["--userns", "${localEnv:NS}"]),
        ] {
            write_namespace(&f, args)?;
            let rebuilt = f
                .command(provider)
                .env(
                    "NS",
                    if provider == "remote" {
                        "client-value"
                    } else {
                        "keep-id:uid=0001,gid=02"
                    },
                )
                .args(["rebuild", "demo", "--provider", provider])
                .output()?;
            ensure!(
                rebuilt.status.success(),
                "{}",
                String::from_utf8_lossy(&rebuilt.stderr)
            );
            let captured = fs::read_to_string(f.0.join("create-args"))?;
            assert_eq!(
                captured
                    .lines()
                    .filter(|arg| arg.starts_with("--userns"))
                    .collect::<Vec<_>>(),
                ["--userns=keep-id:uid=0001,gid=02"]
            );
            assert!(captured.lines().any(|arg| arg == "sshpod.fingerprint=v1:9d04bec4a725e8ceaa4e23d17a61f7b4bde7f174bfcadb088582db7cb090e91d"));
            assert_eq!(fs::read_dir(f.0.join("containers"))?.count(), 1);
        }
        assert_eq!(fs::read_to_string(f.0.join("sequence"))?, "3\n");
    }
    Ok(())
}

#[test]
fn equivalent_spelling_resumes_but_namespace_changes_require_rebuild() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(json!(["--userns=keep-id:uid=0001,gid=02"]))?;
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
        write_namespace(&f, json!(["--userns", "keep-id:uid=0001,gid=02"]))?;
        let resumed = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        assert!(!f.0.join("create-args").exists());
        assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
        write_namespace(&f, json!(["--userns", "keep-id:uid=2,gid=02"]))?;
        fs::write(f.0.join("operations"), "")?;
        let drift = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!drift.status.success());
        assert!(String::from_utf8(drift.stderr)?.contains("configuration drift"));
        let operations = fs::read_to_string(f.0.join("operations"))?;
        assert!(
            !operations
                .lines()
                .any(|op| matches!(op, "create" | "start"))
        );
        assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
    }
    Ok(())
}
