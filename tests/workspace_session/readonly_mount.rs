//! Read-only object mounts across provider transport and container reuse.

use super::{Fixture, script};
use crate::Patch as _;
use anyhow::{Result, ensure};
use std::fs;

fn write_mount_config(f: &Fixture, readonly: Option<bool>) -> Result<()> {
    let mut mount = serde_json::json!({
        "type": "bind",
        "source": "${localWorkspaceFolder}/bind source $cache",
        "target": "/data",
    });
    if let Some(readonly) = readonly {
        mount
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected mount object"))?
            .insert("readonly".into(), readonly.into());
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image": "alpine",
            "workspaceFolder": "/workspace",
            "workspaceMount": "type=volume,source=workspace,target=/workspace",
            "mounts": [mount],
        }))?,
    )?;
    Ok(())
}

fn mount_fixture(readonly: Option<bool>) -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    fs::create_dir(f.0.join("project/bind source $cache"))?;
    write_mount_config(&f, readonly)?;
    script(
        &f.0.join("custom podman"),
        &include_str!("../fixtures/podman-lifecycle.sh").patch(
            "cd \"$HOME\"\n",
            "cd \"$HOME\"\nprintf '%s\\n' \"$1\" >> operations\n",
        ),
    )?;
    Ok(f)
}

#[test]
fn up_passes_one_readonly_bind_argument_on_local_and_ssh_providers() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mount_fixture(Some(true))?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let captured = fs::read_to_string(f.0.join("create-args"))?;
        let arguments: Vec<_> = captured.lines().collect();
        let mounts: Vec<_> = arguments
            .windows(2)
            .filter_map(|pair| match pair {
                ["--mount", mount] => Some(*mount),
                _ => None,
            })
            .collect();
        let expected = format!(
            "type=bind,source={}/bind source $cache,target=/data,readonly",
            f.0.join("project").canonicalize()?.display()
        );
        assert_eq!(
            mounts,
            [
                "type=volume,source=workspace,target=/workspace",
                expected.as_str(),
            ],
            "{provider}: {captured}"
        );
    }
    Ok(())
}

#[test]
fn up_rejects_readonly_to_writable_drift_before_create_or_start() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mount_fixture(Some(true))?;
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
        assert_ne!(fingerprint, "");
        fs::write(f.0.join("state"), "exited\n")?;
        fs::write(f.0.join("operations"), "")?;
        fs::remove_file(f.0.join("create-args"))?;
        write_mount_config(&f, Some(false))?;

        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains("configuration drift"), "{stderr}");
        assert!(
            stderr.contains(&format!("run sshpod rebuild demo --provider {provider}")),
            "{stderr}"
        );
        let operations = fs::read_to_string(f.0.join("operations"))?;
        assert!(
            !operations
                .lines()
                .any(|op| matches!(op, "create" | "start")),
            "{operations}"
        );
        assert!(!f.0.join("create-args").exists());
        assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
        assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
    }
    Ok(())
}

#[test]
fn up_resumes_without_drift_between_false_and_omitted_readonly() -> Result<()> {
    for provider in ["local", "remote"] {
        for (before, after) in [(Some(false), None), (None, Some(false))] {
            let f = mount_fixture(before)?;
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
            assert_ne!(fingerprint, "");
            fs::write(f.0.join("state"), "exited\n")?;
            fs::write(f.0.join("operations"), "")?;
            fs::remove_file(f.0.join("create-args"))?;
            write_mount_config(&f, after)?;

            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!String::from_utf8(output.stderr)?.contains("configuration drift"));
            let operations = fs::read_to_string(f.0.join("operations"))?;
            let mutations: Vec<_> = operations
                .lines()
                .filter(|op| matches!(*op, "create" | "start"))
                .collect();
            assert_eq!(mutations, ["start"], "{operations}");
            assert!(!f.0.join("create-args").exists());
            assert_eq!(fs::read_to_string(f.0.join("state"))?, "running\n");
            assert_eq!(fs::read_to_string(f.0.join("fingerprint"))?, fingerprint);
        }
    }
    Ok(())
}
