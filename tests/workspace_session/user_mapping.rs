use super::{Fixture, ID, script};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output},
};

const ROOTLESS: &str = r#"[true,"4.3.1+ds1"]"#;

fn project(f: &Fixture, config: &Value) -> Result<()> {
    Ok(fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(config)?,
    )?)
}

fn fixture(config: &Value) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    project(&f, config)?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    fs::write(
        f.0.join("passwd"),
        "dev:x:123:456::/:/bin/sh\nprocess:x:81:82::/:/bin/sh\n",
    )?;
    fs::write(f.0.join("group"), "staff:x:321:\n")?;
    Ok(f)
}

fn command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut cli = f.command(provider);
    cli.env("MAPPING_INFO", ROOTLESS)
        .args([action, "demo", "--provider", provider]);
    cli
}

fn success(cmd: &mut Command) -> Result<Output> {
    let output = cmd.output()?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

#[test]
fn probes_final_image_once_and_runs_hooks_and_sessions_as_recorded_user() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(
            &json!({"image":"base","remoteUser":"${localEnv:MAPPING_USER:dev:staff}","postCreateCommand":["true"]}),
        )?;
        let output = success(command(&f, provider, "up").env("PROCESS_USER", "process"))?;
        assert!(
            String::from_utf8(output.stderr)?
                .contains("User mapping: automatic dev:staff -> 123:321")
        );
        let created = fs::read_to_string(f.0.join("probe-create"))?;
        let token = created
            .lines()
            .find_map(|s| s.strip_prefix("sshpod.probe="))
            .context("missing probe label")?;
        assert_eq!(token.len(), 16);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        let name = format!("sshpod-probe-{token}");
        assert_eq!(
            created,
            format!(
                "create\n--pull\nnever\n--network\nnone\n--image-volume=ignore\n--user\n0:0\n--name\n{name}\n--label\nsshpod.probe={token}\n{ID}\n/nonexistent\n"
            )
        );
        assert_eq!(
            fs::read_to_string(f.0.join("probe-copy"))?,
            format!("cp\n{name}:/etc/passwd\n-\ncp\n{name}:/etc/group\n-\n")
        );
        assert_eq!(
            fs::read_to_string(f.0.join("probe-cleanup"))?,
            format!("rm\n-f\n{name}\n")
        );
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert_eq!(
            args.lines()
                .filter(|s| s.starts_with("--userns"))
                .collect::<Vec<_>>(),
            ["--userns=keep-id:uid=123,gid=321"]
        );
        assert!(args.contains("--user\n81:82\n"));
        let user = || fs::read_to_string(f.0.join("exec-args"));
        assert!(user()?.contains("--user\n123:321\n"));
        success(&mut command(&f, provider, "down"))?;
        success(command(&f, provider, "up").env("MAPPING_INFO", "broken"))?;
        success(command(&f, provider, "exec").args(["--", "true"]))?;
        assert!(user()?.contains("--user\n123:321\n"));
        for (observed, mismatch) in [("host", true), ("keep-id:uid=123,gid=321", false)] {
            let status = success(
                command(&f, provider, "status")
                    .args(["--output", "json"])
                    .env("RUNTIME_RESULT", json!({"UsernsMode":observed}).to_string()),
            )?;
            let report: Value = serde_json::from_slice(&status.stdout)?;
            assert_eq!(
                report.pointer("/user_mapping/recorded/state"),
                Some(&json!("auto"))
            );
            assert_eq!(
                report.pointer("/user_mapping/recorded/process/uid"),
                Some(&json!(81))
            );
            assert_eq!(
                report.pointer("/user_mapping/observed"),
                Some(&json!(observed))
            );
            assert_eq!(
                report.pointer("/user_mapping/mismatch"),
                Some(&json!(mismatch))
            );
            assert_eq!(report.get("remote_user"), Some(&json!("123:321")));
        }
        project(&f, &json!({"image":"base","remoteUser":"dev"}))?;
        for action in ["ssh", "exec", "up"] {
            let mut cmd = command(&f, provider, action);
            if action == "exec" {
                cmd.args(["--", "true"]);
            }
            let failed = cmd.output()?;
            assert!(!failed.status.success());
            assert!(
                String::from_utf8(failed.stderr)?
                    .contains("remoteUser changed since creation; run sshpod rebuild demo")
            );
        }
        assert_eq!(
            fs::read_to_string(f.0.join("image-operations"))?,
            "inspect base\n"
        );
        assert_eq!(
            fs::read_to_string(f.0.join("mapping-info-args"))?
                .lines()
                .filter(|s| *s == "info")
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn text_status_reports_mapping_observation_and_mismatch() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
    success(&mut command(&f, "local", "up"))?;
    for (runtime, mode, mismatch) in [
        (json!({"UsernsMode":"host"}), "host", true),
        (
            json!({"UsernsMode":"keep-id:uid=123,gid=456"}),
            "keep-id:uid=123,gid=456",
            false,
        ),
        (
            json!({"UsernsMode":"private","IDMappings":{"UidMap":["123:0:1"],"GidMap":["456:0:1"]}}),
            "keep-id:uid=123,gid=456",
            false,
        ),
        (
            json!({"UsernsMode":"private","IDMappings":{"UidMap":["123:0:1"],"GidMap":["457:0:1"]}}),
            "keep-id:uid=123,gid=457",
            true,
        ),
        (
            json!({"UsernsMode":"private","IDMappings":null}),
            "unknown",
            false,
        ),
    ] {
        let output =
            success(command(&f, "local", "status").env("RUNTIME_RESULT", runtime.to_string()))?;
        let text = String::from_utf8(output.stdout)?;
        assert!(
            text.lines()
                .any(|row| row == "User mapping: automatic dev -> 123:456"),
            "{text}"
        );
        assert!(
            text.lines()
                .any(|row| row == format!("Observed user namespace: {mode}")),
            "{text}"
        );
        assert_eq!(
            text.lines().any(|row| row
                == "User mapping mismatch: observed namespace differs from creation record"),
            mismatch,
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn shell_attach_and_relay_use_the_recorded_ids() -> Result<()> {
    let f = fixture(&json!({
        "image":"base", "remoteUser":"dev",
        "postAttachCommand": "echo \"$FIXTURE_USER\" >> attached"
    }))?;
    let shell = f.0.join("session-shell");
    for program in [&shell, &f.0.join("socat")] {
        script(program, "#!/bin/sh\nprintf '%s' \"$FIXTURE_USER\"\n")?;
    }
    success(&mut command(&f, "remote", "up"))?;
    fs::remove_file(f.0.join("passwd"))?;
    for start in [false, true] {
        let mut ssh = command(&f, "remote", "ssh");
        if start {
            success(&mut command(&f, "remote", "down"))?;
            ssh.arg("--start");
        }
        assert_eq!(success(ssh.env("SHELL", &shell))?.stdout, b"123:456");
    }
    let relay = success(
        command(&f, "remote", "ssh-proxy")
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"bridge"}"#)
            .args(["--port", "22"]),
    )?;
    assert_eq!(relay.stdout, b"123:456");
    assert_eq!(
        fs::read_to_string(f.0.join("attached"))?,
        "123:456\n123:456\n"
    );
    Ok(())
}

#[test]
fn opt_out_explicit_root_and_numeric_paths_do_not_probe() -> Result<()> {
    for (config, state, info) in [
        (
            json!({"image":"base","remoteUser":"dev","updateRemoteUserUID":false}),
            "disabled",
            false,
        ),
        (
            json!({"image":"base","remoteUser":"dev","updateRemoteUserUID":false,"runArgs":["--userns=keep-id"]}),
            "explicit",
            false,
        ),
        (json!({"image":"base","remoteUser":"0:5"}), "root", false),
        (json!({"image":"base","remoteUser":"root"}), "root", false),
        (
            json!({"image":"base","remoteUser":"12:13","updateRemoteUserUID":true}),
            "auto:12:13:0:0:remoteUser=12:13",
            true,
        ),
    ] {
        let f = fixture(&config)?;
        success(&mut command(&f, "local", "up"))?;
        assert_eq!(f.0.join("mapping-info-args").exists(), info);
        assert!(!f.0.join("probe-create").exists());
        assert!(fs::read_to_string(f.0.join("mapping-record"))?.ends_with(&format!(":{state}")));
    }
    Ok(())
}

#[test]
fn failed_mapping_info_is_not_used_even_when_stdout_is_valid() -> Result<()> {
    for (provider, code) in [("local", "125"), ("remote", "255")] {
        let f = fixture(&json!({"image":"base","remoteUser":"12:13"}))?;
        let failed = command(&f, provider, "up")
            .env("MAPPING_INFO_EXIT", code)
            .output()?;
        assert!(!failed.status.success());
        let message = String::from_utf8(failed.stderr)?;
        assert!(
            message.contains("read user mapping facts from podman info"),
            "{message}"
        );
        assert_eq!(
            message.contains("is unreachable"),
            provider == "remote",
            "{message}"
        );
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn rejects_unknown_facts_old_versions_and_obscured_accounts() -> Result<()> {
    for (config, info, error) in [
        (
            json!({"image":"base","remoteUser":"12:13"}),
            "null",
            "invalid user mapping facts",
        ),
        (
            json!({"image":"base","remoteUser":"dev"}),
            r#"[false,"bad"]"#,
            "invalid version",
        ),
        (
            json!({"image":"base","remoteUser":"12:13"}),
            r#"[true,"4.2.9"]"#,
            "requires Podman 4.3",
        ),
        (
            json!({"image":"base","remoteUser":"dev","mounts":["type=volume,destination=/foo/../etc"]}),
            ROOTLESS,
            "obscures image account files",
        ),
    ] {
        let f = fixture(&config)?;
        let failure = command(&f, "local", "up")
            .env("MAPPING_INFO", info)
            .output()?;
        assert!(!failure.status.success());
        assert!(String::from_utf8(failure.stderr)?.contains(error));
        assert!(!f.0.join("probe-create").exists());
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn resolved_root_skips_process_lookup_and_version_gate() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"admin"}))?;
    fs::write(f.0.join("passwd"), "admin:x:0:1::/:/bin/sh\n")?;
    fs::remove_file(f.0.join("group"))?;
    success(
        command(&f, "local", "up")
            .env("PROCESS_USER", "missing:absent")
            .env("MAPPING_INFO", r#"[true,"4.2.0"]"#),
    )?;
    assert!(fs::read_to_string(f.0.join("mapping-record"))?.ends_with(":root"));
    let copies = fs::read_to_string(f.0.join("probe-copy"))?;
    assert!(copies.contains(":/etc/passwd") && !copies.contains(":/etc/group"));
    Ok(())
}

#[test]
fn local_env_selector_must_match_on_resume_exec_and_ssh() -> Result<()> {
    let f = fixture(&json!({
        "image":"base", "remoteUser":"${localEnv:MAPPING_USER:process}",
        "postStartCommand":["true"]
    }))?;
    let run = |action, args: &[&str], user| {
        command(&f, "remote", action)
            .env("MAPPING_USER", user)
            .args(args)
            .output()
    };
    success(command(&f, "remote", "up").env("MAPPING_USER", "dev"))?;
    success(&mut command(&f, "remote", "down"))?;
    for (action, args) in [
        ("up", [].as_slice()),
        ("exec", &["--", "true"]),
        ("ssh", &[]),
    ] {
        fs::remove_file(f.0.join("exec-args"))?;
        let output = run(action, args, "dev")?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\n123:456\n"));
        let failed = run(action, args, "process")?;
        assert!(!failed.status.success());
        assert!(String::from_utf8(failed.stderr)?.contains(
            "remoteUser changed since creation; run sshpod rebuild demo --provider remote"
        ));
    }
    Ok(())
}

#[test]
fn container_user_alone_supplies_session_and_process_ids_until_drift() -> Result<()> {
    let f = fixture(&json!({"image":"base","containerUser":"dev:staff"}))?;
    success(&mut command(&f, "local", "up"))?;
    let record = fs::read_to_string(f.0.join("mapping-record"))?;
    assert!(record.ends_with(":auto:123:321:123:321:containerUser=dev:staff"));
    let args = fs::read_to_string(f.0.join("create-args"))?;
    assert!(args.contains("--user\n123:321\n"));
    assert!(
        args.lines()
            .any(|arg| arg == "--userns=keep-id:uid=123,gid=321")
    );

    success(&mut command(&f, "local", "down"))?;
    fs::remove_file(f.0.join("passwd"))?;
    success(&mut command(&f, "local", "up"))?;
    success(command(&f, "local", "exec").args(["--", "true"]))?;
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\n123:321\n"));

    project(&f, &json!({"image":"base","containerUser":"process"}))?;
    let failed = command(&f, "local", "up").output()?;
    assert!(!failed.status.success());
    assert!(
        String::from_utf8(failed.stderr)?
            .contains("changed since creation; run sshpod rebuild demo")
    );
    assert_eq!(fs::read_to_string(f.0.join("mapping-record"))?, record);
    Ok(())
}

#[test]
fn create_records_project_users_in_preference_to_image_defaults() -> Result<()> {
    let f = fixture(&json!({
        "image":"base", "remoteUser":"dev", "containerUser":"${localEnv:CU:0:0}"
    }))?;
    success(
        command(&f, "local", "up")
            .env("IMAGE_LABEL", r#""{\"remoteUser\":\"process\"}""#)
            .env("PROCESS_USER", "process"),
    )?;
    assert!(
        fs::read_to_string(f.0.join("mapping-record"))?
            .ends_with("auto:123:456:0:0:remoteUser=dev")
    );
    let args = fs::read_to_string(f.0.join("create-args"))?;
    assert_eq!(
        args.lines()
            .zip(args.lines().skip(1))
            .filter_map(|(flag, value)| (flag == "--user").then_some(value))
            .collect::<Vec<_>>(),
        ["0:0"]
    );
    Ok(())
}

#[test]
fn unchanged_metadata_selector_can_become_a_project_setting() -> Result<()> {
    let f = fixture(&json!({"image":"base"}))?;
    success(command(&f, "local", "up").env("IMAGE_LABEL", r#""{\"remoteUser\":\"dev\"}""#))?;
    assert!(
        fs::read_to_string(f.0.join("mapping-record"))?
            .ends_with("auto:123:456:0:0:imageMetadata=dev")
    );
    project(&f, &json!({"image":"base","remoteUser":"dev"}))?;
    fs::remove_file(f.0.join("passwd"))?;
    success(&mut command(&f, "local", "up"))?;
    success(command(&f, "local", "exec").args(["--", "true"]))?;
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\n123:456\n"));
    Ok(())
}

#[test]
fn fallback_image_selector_survives_resume_without_image_access() -> Result<()> {
    let f = fixture(&json!({"image":"base"}))?;
    success(command(&f, "local", "up").env("PROCESS_USER", "dev"))?;
    let record = fs::read_to_string(f.0.join("mapping-record"))?;
    assert!(record.ends_with("auto:123:456:123:456:imageUser=dev"));
    success(
        command(&f, "local", "exec")
            .env("INSPECT_EXIT", "2")
            .args(["--", "true"]),
    )?;
    assert!(fs::read_to_string(f.0.join("exec-args"))?.contains("--user\n123:456\n"));
    project(&f, &json!({"image":"base","updateRemoteUserUID":false}))?;
    let output = command(&f, "local", "up").output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("configuration drift"));
    Ok(())
}

#[test]
fn invalid_account_data_and_invalid_archives_remove_the_created_probe() -> Result<()> {
    for (directory, expected) in [
        (false, "malformed matching passwd entry"),
        (true, "invalid or oversized account-file archive"),
    ] {
        let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
        let passwd = f.0.join("passwd");
        if directory {
            fs::remove_file(&passwd)?;
            fs::create_dir(passwd)?;
        } else {
            fs::write(passwd, "dev:x:invalid:456::/:/bin/sh\n")?;
        }
        let failed = command(&f, "remote", "up").output()?;
        assert!(!failed.status.success());
        let message = String::from_utf8(failed.stderr)?;
        assert!(message.contains(expected), "{message}");
        let create = fs::read_to_string(f.0.join("probe-create"))?;
        let name = create
            .lines()
            .find(|line| line.starts_with("sshpod-probe-"))
            .context("probe name")?;
        assert_eq!(
            fs::read_to_string(f.0.join("probe-cleanup"))?,
            format!("rm\n-f\n{name}\n")
        );
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn up_rejects_missing_image_users_and_invalid_selectors_before_creation() -> Result<()> {
    for (selector, error) in [
        ("unknown", "missing image user"),
        ("dev:staff:extra", "invalid image user"),
    ] {
        let f = fixture(&json!({"image":"base","remoteUser":selector}))?;
        let failed = command(&f, "local", "up").output()?;
        assert!(!failed.status.success());
        let message = String::from_utf8(failed.stderr)?;
        assert!(
            message.contains(&format!("{error}: {selector:?}")),
            "{message}"
        );
        assert!(!f.0.join("create-args").exists());
    }
    Ok(())
}

#[test]
fn missing_passwd_names_the_selector_and_failed_copy() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev:staff"}))?;
    fs::remove_file(f.0.join("passwd"))?;
    let failed = command(&f, "local", "up").output()?;
    assert!(!failed.status.success());
    let message = String::from_utf8(failed.stderr)?;
    assert!(
        message.contains(r#"resolve image user "dev:staff""#),
        "{message}"
    );
    assert!(message.contains("podman cp /etc/passwd"), "{message}");
    Ok(())
}

#[test]
fn oversized_copy_names_the_operation_and_account_file() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev:staff"}))?;
    fs::write(f.0.join("group"), vec![b'x'; 2 * 1024 * 1024])?;
    let failed = command(&f, "local", "up").output()?;
    assert!(!failed.status.success());
    let error = String::from_utf8(failed.stderr)?;
    assert!(
        error.contains("podman cp /etc/group on provider \"local\" returned too much output"),
        "{error}"
    );
    Ok(())
}

#[test]
fn reports_probe_copy_and_cleanup_failures() -> Result<()> {
    for provider in ["local", "remote"] {
        for (key, value, message) in [
            ("PROBE_CREATE_EXIT", "1", "create user mapping probe"),
            ("PROBE_COPY_EXIT", "2", "podman cp /etc/passwd"),
            ("PROBE_CLEANUP_EXIT", "3", "podman rm user mapping probe"),
        ] {
            let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
            let failed = command(&f, provider, "up").env(key, value).output()?;
            assert!(!failed.status.success());
            assert!(String::from_utf8(failed.stderr)?.contains(message));
            assert!(f.0.join("probe-cleanup").exists());
            assert!(!f.0.join("create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn copy_and_cleanup_failures_keep_distinct_bounded_diagnostics() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
        let failure = command(&f, provider, "up")
            .env("PROBE_COPY_EXIT", "255")
            .env("PROBE_CLEANUP_EXIT", "7")
            .output()?;
        assert!(!failure.status.success());
        let message = String::from_utf8(failure.stderr)?;
        assert!(message.contains("podman cp /etc/passwd"), "{message}");
        assert!(
            message.contains(r"copy refused\u{1b}[31m\nsecond line"),
            "{message}"
        );
        assert!(!message.contains("discarded suffix"));
        assert!(
            message.contains("probe cleanup also failed: podman rm"),
            "{message}"
        );
        assert!(message.contains(r"remove refused\rretry"), "{message}");
        let attempts = fs::read_to_string(f.0.join("probe-cleanup"))?;
        let name = attempts.lines().nth(2).context("missing probe name")?;
        assert_eq!(attempts, format!("rm\n-f\n{name}\n").repeat(3));
        assert!(f.0.join(name).exists());
        assert!(message.contains(name), "{message}");
        assert!(
            message.contains(&format!("provider \"{provider}\"")),
            "{message}"
        );
        assert_eq!(message.contains("is unreachable"), provider == "remote");
        assert!(!message.contains(['\x1b', '\r']));
    }
    Ok(())
}

#[test]
fn ssh_transport_times_out_and_cleans_up_without_creating_a_workspace() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
    fs::write(f.0.join("stall"), "")?;
    let start = std::time::Instant::now();
    let failed = command(&f, "remote", "up")
        .env("SSHPOD_TEST_SHORT_ACCOUNT_PROBE_TIMEOUT", "1")
        .output()?;
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    assert!(!failed.status.success());
    let message = String::from_utf8(failed.stderr)?;
    assert!(message.contains("timed out: waiting for copy"), "{message}");
    assert!(fs::read_to_string(f.0.join("probe-cleanup"))?.starts_with("rm\n-f\nsshpod-probe-"));
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn removes_late_create_after_an_initially_absent_probe() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
    fs::write(f.0.join("stall-create"), "")?;
    let failed = command(&f, "remote", "up")
        .env("SSHPOD_TEST_SHORT_ACCOUNT_PROBE_TIMEOUT", "1")
        .output()?;
    let message = String::from_utf8(failed.stderr)?;
    assert!(!failed.status.success());
    assert!(
        message.contains("create user mapping probe") && message.contains("timed out"),
        "{message}"
    );
    let attempts = fs::read_to_string(f.0.join("probe-cleanup"))?;
    let name = attempts.lines().nth(2).context("missing probe name")?;
    assert!((2..=3).contains(&attempts.matches(&format!("rm\n-f\n{name}\n")).count()));
    assert!(!f.0.join("pending-probe").exists());
    assert!(!f.0.join(name).exists());
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn rebuild_resolves_fresh_ids_without_disturbing_the_original_on_failure() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"dev"}))?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    success(&mut command(&f, "local", "up"))?;
    let containers = f.0.join("containers");
    let old = containers.join(format!("{:064x}", 1));
    let original_record = fs::read_to_string(old.join("mapping-record"))?;
    assert!(original_record.ends_with(":auto:123:456:0:0:remoteUser=dev"));

    fs::write(f.0.join("passwd"), "")?;
    let failed = command(&f, "local", "rebuild").output()?;
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)?.contains("missing image user: \"dev\""));
    assert_eq!(fs::read_dir(&containers)?.count(), 1);
    assert_eq!(
        fs::read_to_string(old.join("name"))?,
        format!("{}\n", super::DEMO_LOCAL)
    );
    assert_eq!(fs::read_to_string(old.join("state"))?, "running\n");
    assert_eq!(
        fs::read_to_string(old.join("mapping-record"))?,
        original_record
    );

    fs::write(f.0.join("passwd"), "dev:x:29:31::/:/sh\n")?;
    success(&mut command(&f, "local", "rebuild"))?;
    let new = containers.join(format!("{:064x}", 2));
    assert!(!old.exists());
    assert_eq!(
        fs::read_to_string(new.join("name"))?,
        format!("{}\n", super::DEMO_LOCAL)
    );
    assert_eq!(fs::read_to_string(new.join("state"))?, "running\n");
    assert!(
        fs::read_to_string(new.join("mapping-record"))?.ends_with(":auto:29:31:0:0:remoteUser=dev")
    );
    assert!(
        fs::read_to_string(new.join("create-args"))?
            .lines()
            .any(|arg| arg == "--userns=keep-id:uid=29,gid=31")
    );
    Ok(())
}

#[test]
fn mismatched_record_at_create_prevents_start() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"12:13"}))?;
    fs::write(f.0.join("mangle-mapping"), "")?;
    let failed = command(&f, "local", "up").output()?;
    let message = String::from_utf8(failed.stderr)?;
    assert!(!failed.status.success());
    assert!(
        message.contains("created container has an invalid user mapping record"),
        "{message}"
    );
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "created\n");
    Ok(())
}

#[test]
fn legacy_digest_is_reused_but_loss_of_auto_record_causes_drift() -> Result<()> {
    let f = fixture(&json!({"image":"base","remoteUser":"12:13"}))?;
    success(command(&f, "local", "up").env("MAPPING_INFO", r#"[false,"5.6.0"]"#))?;
    let fingerprint = || fs::read_to_string(f.0.join("fingerprint"));
    let legacy = fingerprint()?;
    fs::remove_file(f.0.join("mapping-record"))?;
    success(command(&f, "local", "up").env("MAPPING_INFO", "not queried"))?;
    assert_eq!(fingerprint()?, legacy);
    fs::remove_file(f.0.join("state"))?;
    success(&mut command(&f, "local", "up"))?;
    assert_ne!(fingerprint()?, legacy);
    fs::remove_file(f.0.join("mapping-record"))?;
    for forged in [None, Some("v1:wrong:disabled")] {
        if let Some(record) = forged {
            fs::write(f.0.join("mapping-record"), record)?;
        }
        let failure = command(&f, "local", "up").output()?;
        assert!(!failure.status.success());
        assert!(String::from_utf8(failure.stderr)?.contains("configuration drift"));
    }
    Ok(())
}
