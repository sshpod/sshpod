use super::security_options::write_config;
use super::*;

#[path = "raw/lifecycle.rs"]
mod lifecycle;
#[path = "raw/status.rs"]
mod status;

fn grant_provider(f: &Fixture, provider: &str) -> Result<()> {
    let path = f.0.join("sshpod/config.yaml");
    let transport = if provider == "local" { "local" } else { "ssh" };
    fs::write(
        &path,
        fs::read_to_string(&path)?.replace(
            &format!("type: {transport}"),
            &format!("type: {transport}\n    allow: [raw-run-args]"),
        ),
    )?;
    Ok(())
}

#[test]
fn raw_approval_precedes_hooks_build_creation_and_journal_on_both_transports() -> Result<()> {
    for provider in ["local", "remote"] {
        for grant in ["missing", "provider", "one-run"] {
            let f = namespace_fixture(Value::Null)?;
            let marker = f.0.join("initialize-ran");
            write_config(
                &f,
                &json!({
                    "build":{"dockerfile":"Dockerfile"},
                    "runArgs":["--init","--hostname=${localEnv:H}","--ulimit=nofile=1:1048576","--shm-size=64G","--userns=keep-id"],
                    "allow":["raw-run-args"],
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
            if provider == "remote" {
                let ssh = f.0.join("ssh");
                script(
                    &ssh,
                    &fs::read_to_string(&ssh)?
                        .replace("exec /bin/sh", "export H=SENTINELHOST\nexec /bin/sh"),
                )?;
                command.env("H", "wrong-client-value");
            } else {
                command.env("H", "SENTINELHOST");
            }
            command.args(["up", "demo", "--provider", provider]);
            if grant == "one-run" {
                command.args(["--allow", "raw-run-args"]);
            }
            let output = command.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert!(!stderr.contains("SENTINELHOST"));
            assert!(!String::from_utf8(output.stdout)?.contains("SENTINELHOST"));
            assert_eq!(
                output.status.success(),
                grant != "missing",
                "{provider} {grant}: {stderr}"
            );
            if grant == "missing" {
                assert!(stderr.contains("--allow raw-run-args"), "{stderr}");
                assert!(
                    stderr.contains(&format!("providers.{provider}.allow")),
                    "{stderr}"
                );
                assert!(!marker.exists());
                assert!(!f.0.join("build-args").exists());
                assert!(!f.0.join("create-args").exists());
                assert_eq!(fs::read(&path)?, before);
            } else {
                assert!(marker.exists());
                assert!(f.0.join("build-args").exists());
                let argv = fs::read_to_string(f.0.join("create-args"))?;
                let argv = argv.lines().collect::<Vec<_>>();
                assert!(argv.contains(&"--userns=keep-id"));
                assert!(argv.windows(5).any(|args| args
                    == [
                        "--hostname=SENTINELHOST",
                        "--ulimit=nofile=1:1048576",
                        "--shm-size=64G",
                        "--entrypoint",
                        "/bin/sh"
                    ]));
                let fingerprint = argv
                    .iter()
                    .find_map(|arg| arg.strip_prefix("sshpod.fingerprint="))
                    .context("missing creation fingerprint")?;
                let label =
                    format!("sshpod.raw-run-args=v1:{fingerprint}:--hostname,--ulimit,--shm-size");
                assert!(
                    argv.windows(2)
                        .any(|args| args == ["--label", label.as_str()])
                );
                assert!(stderr.contains(
                    "Raw runtime option: runArgs[1] --hostname=<resolved from variable>"
                ));
                assert!(
                    stderr.contains("warn Raw runtime options require trusted configuration; effects are not fully observed.")
                );
                if grant == "one-run" {
                    assert!(!fs::read_to_string(path)?.contains("allow:"));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn raw_grants_never_enable_unknown_protected_or_hostile_arguments() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = namespace_fixture(Value::Null)?;
        for argument in [
            "--env-file=/tmp/env",
            "--log-opt=path=/tmp/log",
            "--device-cgroup-rule=a",
            "--net=host",
            "--publish=8080",
            "--name=x",
            "--label=sshpod.managed=false",
            "--user=0",
            "--userns=host",
            "--privileged=false",
            "--cap-add=ALL",
            "--cap-add=SYS_ADMIN",
            "--security-opt=seccomp=/tmp/profile",
            "--init=true",
            "--add-host=x",
            "--sysctl=x",
            "--dns=1.1.1.1",
            "--device=/dev/x",
            "--gpus=all",
            "--oom-kill-disable=true",
            "--cgroups=disabled",
            "--hosts-file=/tmp/hosts",
            "--authfile=/tmp/auth",
            "--memory-swap=1g",
            "--cpu-shares=2",
            "-d",
            "-itd",
            "-u0",
            "-p8080",
            "--hostname=a b",
            "--hostname=a'b",
            "--hostname=a\"b",
            "--hostname=a\nb",
            "--hostname=$(touch PWNED)",
            "--hostname=a;touch PWNED",
            "--hostname=日本",
            "--host${localEnv:N}=builder",
        ] {
            write_namespace(&f, json!([argument]))?;
            for approved in [false, true] {
                let mut command = f.command(provider);
                command.args(["up", "demo", "--provider", provider]);
                if approved {
                    command.args(["--allow", "raw-run-args"]);
                }
                let output = command.output()?;
                assert!(!output.status.success(), "{provider} {argument}");
                let stderr = String::from_utf8(output.stderr)?;
                assert!(stderr.contains("runArgs[0]"), "{argument}: {stderr}");
                assert!(!stderr.contains("Approved runtime setting"));
                assert!(!f.0.join("create-args").exists());
                assert!(!f.0.join("PWNED").exists());
                assert!(!f.0.join("project/PWNED").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn detached_management_options_followed_by_flags_are_never_forwarded() -> Result<()> {
    let f = namespace_fixture(Value::Null)?;
    for pair in [
        ["--user", "--privileged"],
        ["--entrypoint", "-c"],
        ["--name", "--init"],
    ] {
        write_namespace(&f, json!(pair))?;
        for granted in [false, true] {
            let mut command = f.command("local");
            command.args(["up", "demo", "--provider", "local"]);
            if granted {
                command.args(["--allow", "raw-run-args"]);
            }
            let output = command.output()?;
            assert!(!output.status.success(), "{pair:?}");
            let [management, _] = pair;
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains(&format!(
                    "runArgs[0] \"{management}\": unknown runtime option"
                )),
                "{stderr}"
            );
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn check_reports_raw_requirements_without_authorizing_and_compose_never_requests_them() -> Result<()>
{
    let f = namespace_fixture(json!([
        "--init",
        "--shm-size=${localEnv:SHM:LOCAL_DEFAULT_SENTINEL}",
        "--memory=${env:MEM:ENV_DEFAULT_SENTINEL}"
    ]))?;
    for provider in [false, true] {
        if provider {
            grant_provider(&f, "local")?;
            let podman = f.0.join("custom podman");
            script(
                &podman,
                &fs::read_to_string(&podman)?
                    .replace("    --version)", "    info) exit 0 ;;\n    --version)"),
            )?;
        }
        let mut command = f.command("local");
        command.current_dir(f.0.join("project")).arg("check");
        if provider {
            command.args(["--provider", "local"]);
        }
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        assert!(
            text.contains(if provider {
                "Approved by provider \"local\": raw-run-args"
            } else {
                "Requires approval: raw-run-args"
            }),
            "{text}"
        );
        for sentinel in ["LOCAL_DEFAULT_SENTINEL", "ENV_DEFAULT_SENTINEL"] {
            assert!(!text.contains(sentinel));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(sentinel));
        }
        for expected in [
            "Raw runtime option: runArgs[1] --shm-size=",
            "Raw runtime option: runArgs[2] --memory=",
            "Warning: raw runtime options require trusted configuration; effects are not fully observed.",
            "Needs provider: runArgs variable resolution",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!f.0.join("create-args").exists());
    }
    write_namespace(&f, json!(["--shm-size=1G"]))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("Raw runtime option: runArgs[0] --shm-size=1G"),
        "{text}"
    );
    assert!(
        !text.contains("Needs provider: runArgs variable resolution"),
        "{text}"
    );
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&json!({
            "dockerComposeFile":"compose.yaml", "service":"app", "workspaceFolder":"/workspace",
            "runArgs":["--shm-size=1g"]
        }))?,
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?
    );
    assert!(
        text.contains("/runArgs: `runArgs` is only valid for image or Dockerfile configurations"),
        "{text}"
    );
    assert!(!text.contains("Requires approval: raw-run-args"), "{text}");
    assert!(!text.contains("Raw runtime option:"), "{text}");
    Ok(())
}

#[test]
fn check_rejects_unknown_option_without_reporting_or_requesting_valid_raw_arg() -> Result<()> {
    let f = namespace_fixture(json!(["--shm-size=1G", "--unknown-option"]))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?
    );
    assert!(
        text.contains("runArgs[1] \"--unknown-option\": unknown runtime option"),
        "{text}"
    );
    assert!(!text.contains("Raw runtime option:"), "{text}");
    assert!(!text.contains("raw-run-args"), "{text}");
    Ok(())
}

#[test]
fn check_and_up_withhold_environment_values_of_rejected_run_args() -> Result<()> {
    for action in ["check", "up"] {
        let f = namespace_fixture(json!([
            "--shm-size=1G",
            "--env=FIRST_TOKEN=fixture-attached-value",
            "-e",
            "SECOND_TOKEN=fixture-separate-value",
            "-eTHIRD_TOKEN=fixture-short-value",
            "-qeFOURTH_TOKEN=fixture-cluster-value",
            "-qe",
            "FIFTH_TOKEN=fixture-cluster-separate-value",
            "-Pe",
            "SIXTH_TOKEN=fixture-publishing-cluster-value"
        ]))?;
        let mut command = f.command("local");
        if action == "check" {
            command.current_dir(f.0.join("project")).arg("check");
        } else {
            command.args(["up", "demo", "--provider", "local"]);
        }
        let output = command.output()?;
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?
        );
        for expected in [
            r#"runArgs[1] "--env=FIRST_TOKEN=<redacted>": unknown runtime option"#,
            r#"runArgs[2] "-e": unknown runtime option"#,
            r#"runArgs[4] "-eTHIRD_TOKEN=<redacted>": unknown runtime option"#,
            r#"runArgs[5] "-qeFOURTH_TOKEN=<redacted>": unknown runtime option"#,
            r#"runArgs[6] "-qe": unknown runtime option"#,
        ] {
            assert!(text.contains(expected), "{action}: {text}");
        }
        for value in [
            "fixture-attached-value",
            "fixture-separate-value",
            "fixture-short-value",
            "fixture-cluster-value",
            "fixture-cluster-separate-value",
            "fixture-publishing-cluster-value",
        ] {
            assert!(!text.contains(value), "{action}: {text}");
        }
        assert!(!text.contains("SECOND_TOKEN"), "{action}: {text}");
        assert!(!text.contains("FIFTH_TOKEN"), "{action}: {text}");
        assert!(!text.contains("SIXTH_TOKEN"), "{action}: {text}");
        assert!(
            text.contains(r#"runArgs[8] "-Pe": runtime setting "port publishing""#),
            "{action}: {text}"
        );
    }
    Ok(())
}

#[test]
fn check_keeps_values_out_of_malformed_run_args_diagnostics() -> Result<()> {
    for (run_args, expected) in [
        // The brackets are missing: the whole argument is one string.
        (
            json!("--env=TOKEN=fixture-scalar-value"),
            "invalid type: string, expected",
        ),
        // The first closing brace ends the inner expression, not the outer.
        (
            json!(["--shm-size=${unknown:${localEnv:FIXTURE_UNSET:fixture-nested-value}}"]),
            "${localEnv:FIXTURE_UNSET:\u{2026}}",
        ),
        // A default runs to its own closing brace, past a nested expression.
        (
            json!(["--shm-size=${localEnv:FIXTURE_UNSET:${unknown}fixture-nested-value}"]),
            "${localEnv:FIXTURE_UNSET:\u{2026}}",
        ),
    ] {
        let f = namespace_fixture(run_args)?;
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .arg("check")
            .output()?;
        assert!(!output.status.success());
        let text = format!(
            "{}{}",
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?
        );
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("fixture-scalar-value"), "{text}");
        assert!(!text.contains("fixture-nested-value"), "{text}");
    }
    Ok(())
}
