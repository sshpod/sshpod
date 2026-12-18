use std::{fs, os::unix::fs::PermissionsExt, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{Fixture, namespace_fixture, script};

const INITIAL: &str = "fixture-env-before";
const UPDATED: &str = "fixture-env-after";
const BUILD_INITIAL: &str = "fixture-build-before";
const BUILD_UPDATED: &str = "fixture-build-after";

fn write_config(
    fixture: &Fixture,
    pids: u32,
    environment: &str,
    build_arg: &str,
    add_mount: bool,
    session: &str,
) -> Result<()> {
    let mounts = if add_mount {
        vec!["type=volume,source=worktrees,target=/workspace/worktrees"]
    } else {
        Vec::new()
    };
    let document = json!({
        "build": { "dockerfile": "Dockerfile", "args": {"BUILD_INPUT": build_arg} },
        "workspaceFolder": "/workspace",
        "workspaceMount": "type=bind,source=/src,target=/workspace",
        "runArgs": [format!("--pids-limit={pids}")],
        "mounts": mounts,
        "containerEnv": {"ENV_INPUT": environment},
        "remoteEnv": {"SESSION_INPUT": session}
    });
    fs::write(
        fixture.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&document)?,
    )?;
    Ok(())
}

fn run(fixture: &Fixture, provider: &str, action: &str) -> Result<Output> {
    Ok(fixture
        .command(provider)
        .args([
            action,
            "demo",
            "--provider",
            provider,
            "--allow",
            "raw-run-args",
        ])
        .output()?)
}

fn must_succeed(output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn reports_creation_changes_and_redacts_values_on_both_transports() -> Result<()> {
    for provider in ["local", "remote"] {
        let fixture = namespace_fixture(serde_json::Value::Null)?;
        script(
            &fixture.0.join("custom podman"),
            &include_str!("../../fixtures/podman-rebuild.sh")
                .replace("    create)", "    build) echo \"$CID\" ;;\n    create)"),
        )?;
        fs::write(fixture.0.join("project/Dockerfile"), "FROM base\n")?;
        write_config(&fixture, 4096, INITIAL, BUILD_INITIAL, false, "first")?;
        must_succeed(&run(&fixture, provider, "up")?)?;
        let key = fixture.0.join("sshpod/creation-details-key");
        assert_eq!(fs::metadata(&key)?.permissions().mode() & 0o777, 0o600);
        let original = fixture
            .0
            .join(format!("containers/{:064x}/creation-details", 1));
        let record = fs::read_to_string(&original)?;
        assert!(!record.contains(INITIAL));
        assert!(!record.contains(BUILD_INITIAL));
        assert!(!record.contains("ENV_INPUT"));
        assert!(!record.contains("BUILD_INPUT"));

        write_config(&fixture, 4096, INITIAL, BUILD_INITIAL, false, "second")?;
        must_succeed(&run(&fixture, provider, "up")?)?;

        write_config(&fixture, 4097, UPDATED, BUILD_UPDATED, true, "second")?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        for expected in [
            "runArgs[0]: --pids-limit=4096 -> --pids-limit=4097",
            "mounts[0]: added",
            "containerEnv.ENV_INPUT: changed",
            "build.args.BUILD_INPUT: changed",
            "The existing container has been preserved",
        ] {
            assert!(error.contains(expected), "{provider}: {error}");
        }
        for value in [INITIAL, UPDATED, BUILD_INITIAL, BUILD_UPDATED, "remoteEnv"] {
            assert!(!error.contains(value), "{provider}: {error}");
        }
        assert_eq!(fs::read_to_string(fixture.0.join("sequence"))?.trim(), "1");

        must_succeed(&run(&fixture, provider, "rebuild")?)?;
        write_config(&fixture, 4098, UPDATED, BUILD_UPDATED, true, "second")?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains("runArgs[0]: --pids-limit=4097 -> --pids-limit=4098"),
            "{error}"
        );

        let replacement = fixture
            .0
            .join(format!("containers/{:064x}/creation-details", 2));
        let record = fs::read_to_string(&replacement)?;
        let mut tampered = record.into_bytes();
        let byte = tampered
            .get_mut(12)
            .context("short creation details record")?;
        *byte = if *byte == b'A' { b'B' } else { b'A' };
        fs::write(&replacement, tampered)?;
        let output = run(&fixture, provider, "up")?;
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains("Creation setting details are unavailable"),
            "{error}"
        );
        assert!(!error.contains("--pids-limit=4099"), "{error}");
        fs::remove_file(replacement)?;
        let output = run(&fixture, provider, "up")?;
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr)?;
        assert!(
            error.contains("Creation setting details are unavailable"),
            "{error}"
        );
    }
    Ok(())
}
