//! Default workspace mount planning, guards, and migration.

use super::Fixture;
use crate::Patch as _;
use anyhow::{Result, ensure};
use std::{fs, os::unix::fs::symlink};

fn mount_fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    fs::create_dir(f.0.join("provider-home"))?;
    fs::write(f.0.join("selinux-enforce"), "1")?;
    super::script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-lifecycle.sh"),
    )?;
    let ssh = fs::read_to_string(f.0.join("ssh"))?;
    super::script(
        &f.0.join("ssh"),
        &ssh.patch(
            "exec /bin/sh",
            r#"
case "$6" in
    *sshpod-directory-*)
        printf 'probe\n' >> "$HOME/probes"
        if [ -n "${PROBE_EXIT-}" ]; then
            if [ -n "${PROBE_OVERSIZED-}" ]; then
                head -c 65537 /dev/zero
            fi
            printf '%b' "${PROBE_RESULT-}"
            exit "$PROBE_EXIT"
        fi
        ;;
esac
command=$(printf '%s' "$6" | sed "s|/sys/fs/selinux/enforce|${FIXTURE_SELINUX:-$HOME/selinux-enforce}|g")
if [ -n "${FIXTURE_PASSWD-}" ]; then
    command=$(printf '%s' "$command" | sed "s|/etc/passwd|$FIXTURE_PASSWD|g")
fi
HOME=${PROVIDER_HOME:-"$HOME/provider-home"}
export HOME
exec /bin/sh -c "$command"
#"#,
        ),
    )?;
    Ok(f)
}

#[test]
fn only_the_lone_conventional_checkout_gets_a_writable_worktree_parent() -> Result<()> {
    let generated = "type=tmpfs,destination=/workspaces,tmpfs-mode=1777,tmpfs-size=1G,nosuid,nodev";
    for provider in ["local", "remote"] {
        for (extra, added) in [
            (None, true),
            (
                Some("type=volume,source=fixture-data,target=/opt/example"),
                true,
            ),
            (
                Some("type=volume,source=fixture-data,dst=/workspaces"),
                false,
            ),
            (
                Some("type=volume,source=fixture-data,destination=/workspaces//./extra"),
                false,
            ),
            (
                Some("type=volume,source=fixture-worktrees,target=/workspaces/branches,U=true"),
                false,
            ),
        ] {
            let f = mount_fixture()?;
            fs::write(
                f.0.join("project/.devcontainer.json"),
                serde_json::to_vec(&serde_json::json!({
                    "image": "base",
                    "workspaceFolder": "/workspaces/example",
                    "workspaceMount": "type=bind,source=${localWorkspaceFolder},target=/workspaces/example",
                    "mounts": extra.into_iter().collect::<Vec<_>>()
                }))?,
            )?;
            let output = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let home = if provider == "local" {
                f.0.clone()
            } else {
                f.0.join("provider-home")
            };
            let args = fs::read_to_string(home.join("create-args"))?;
            assert_eq!(
                args.lines().filter(|arg| *arg == generated).count(),
                usize::from(added),
                "{provider} {extra:?}"
            );
            if let Some(extra) = extra {
                assert!(args.lines().any(|arg| arg == extra));
            }
        }
    }
    Ok(())
}

#[test]
fn named_volume_ownership_is_explicit_on_both_providers() -> Result<()> {
    let owned = "type=volume,source=infra-mise-data,target=/home/vscode/.local/share/mise,U=true";
    for provider in ["local", "remote"] {
        let f = mount_fixture()?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image":"base", "mounts":[owned,
                    {"type":"volume","source":"shared-cache","target":"/home/vscode/.cache"}]
            }))?,
        )?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let home = if provider == "local" {
            f.0.clone()
        } else {
            f.0.join("provider-home")
        };
        let args = fs::read_to_string(home.join("create-args"))?;
        assert!(args.lines().any(|arg| arg == owned), "{args}");
        assert!(
            args.lines()
                .any(|arg| arg == "type=volume,source=shared-cache,target=/home/vscode/.cache"),
            "{args}"
        );
    }
    Ok(())
}

#[test]
fn default_mount_uses_canonical_provider_source_and_one_probe() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mount_fixture()?;
        let project = f.0.join("checkout café;$x ' ");
        fs::rename(f.0.join("project"), &project)?;
        symlink(&project, f.0.join("project"))?;
        let output = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let runtime_home = if provider == "local" {
            f.0.clone()
        } else {
            f.0.join("provider-home")
        };
        let arguments = fs::read_to_string(runtime_home.join("create-args"))?;
        let expected = format!(
            "type=bind,source={},target=/work tree,relabel=shared",
            project.canonicalize()?.display()
        );
        assert!(
            arguments.lines().any(|line| line == expected),
            "{arguments}"
        );
        if provider == "remote" {
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
        } else {
            assert!(!f.0.join("probes").exists());
        }
        let settings = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
        assert!(settings.contains(&format!("source: {}/project", f.0.display())));
    }
    Ok(())
}

#[test]
fn protected_provider_home_never_reaches_container_creation() -> Result<()> {
    for provider in ["local", "remote"] {
        for disable_labels in [false, true] {
            let f = mount_fixture()?;
            let project = f.0.join("project");
            let mut command = f.command(provider);
            if disable_labels {
                let path = project.join(".devcontainer.json");
                let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
                config
                    .as_object_mut()
                    .ok_or_else(|| anyhow::anyhow!("config object"))?
                    .insert("securityOpt".into(), serde_json::json!(["label=disable"]));
                fs::write(path, serde_json::to_vec(&config)?)?;
            }
            if provider == "local" {
                command.env("HOME", &project);
            } else {
                command.env("PROVIDER_HOME", &project);
            }
            command.args(["up", "demo", "--provider", provider]);
            if disable_labels {
                command.args(["--allow", "selinux-label-disable"]);
            }
            let output = command.output()?;
            if provider == "local" && !std::path::Path::new("/sys/fs/selinux/enforce").exists() {
                ensure!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(project.join("create-args").exists());
                continue;
            }
            assert!(!output.status.success());
            let stderr = String::from_utf8(output.stderr)?;
            assert!(
                stderr.contains("refusing to relabel workspace source"),
                "{stderr}"
            );
            assert!(
                stderr.contains("home, system, or top-level directory"),
                "{stderr}"
            );
            assert!(!project.join("create-args").exists());
            assert!(!f.0.join("create-args").exists());
            assert!(!f.0.join("provider-home/create-args").exists());
        }
    }
    Ok(())
}

#[test]
fn ssh_passwd_home_is_protected_when_home_is_spoofed() -> Result<()> {
    let f = mount_fixture()?;
    let uid = std::process::Command::new("id").arg("-u").output()?;
    ensure!(uid.status.success(), "id failed");
    let uid = String::from_utf8(uid.stdout)?;
    let passwd = f.0.join("passwd");
    fs::write(
        &passwd,
        format!(
            "fixture:x:{}:1::{}:/bin/sh",
            uid.trim(),
            f.0.join("project").display()
        ),
    )?;
    let output = f
        .command("remote")
        .env("FIXTURE_PASSWD", &passwd)
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("refusing to relabel workspace source"));
    assert!(!f.0.join("provider-home/create-args").exists());
    Ok(())
}

#[test]
fn invalid_directory_probe_output_and_disconnect_preserve_containers() -> Result<()> {
    for (result, exit, expected) in [
        ("/source\\0/home\\0", "0", "invalid path-resolution output"),
        ("/source\\0/\\377\\0", "0", "invalid path-resolution output"),
        ("banner\\n/source\\0", "0", "invalid path-resolution output"),
        ("garbled", "255", "provider \"remote\" is unreachable"),
    ] {
        let f = mount_fixture()?;
        let output = f
            .command("remote")
            .env("PROBE_RESULT", result)
            .env("PROBE_EXIT", exit)
            .args(["up", "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains(expected), "{stderr}");
        assert!(!f.0.join("provider-home/create-args").exists());
    }
    Ok(())
}

#[test]
fn ssh_system_tree_policy_uses_selinux_and_home_facts() -> Result<()> {
    for (source, home, enabled, allowed) in [
        ("/var/lib/builder/project", "/var/lib/builder", "1", true),
        ("/usr/local/src/p", "/", "1", false),
        ("/usr/local/src/p", "/home/alice", "0", true),
        ("/home/bob", "/home/alice", "1", false),
        ("/home/bob", "/home/alice", "0", true),
        ("/run/media/alice/disk/p", "/home/alice", "1", true),
        ("/run/user/1000/p", "/home/alice", "1", false),
    ] {
        let f = mount_fixture()?;
        // Model the provider's filesystem facts without needing a local /var/lib home.
        super::script(
            &f.0.join("resolution"),
            r#"#!/bin/sh
printf '%s\0' "$RESOLVED_SOURCE"
if [ "$3" = sshpod-directory-context ]; then
    printf '%s\0' "$RESOLVED_HOME" ''
    shift 4
    for root do printf '%s\0' "$root"; done
fi
printf '%s\0' "$SELINUX_ENABLED"
"#,
        )?;
        let ssh = fs::read_to_string(f.0.join("ssh"))?;
        super::script(
            &f.0.join("ssh"),
            &ssh.replacen(
                "case \"$6\" in",
                r#"case "$6" in
    *sshpod-directory-*) exec /bin/sh -c "\"$HOME/resolution\"${6#/bin/sh}" ;;
esac
case "$6" in"#,
                1,
            ),
        )?;
        let output = f
            .command("remote")
            .env("RESOLVED_SOURCE", source)
            .env("RESOLVED_HOME", home)
            .env("SELINUX_ENABLED", enabled)
            .args(["up", "demo", "--provider", "remote"])
            .output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.success(), allowed, "{source}: {stderr}");
        let args = f.0.join("provider-home/create-args");
        if allowed {
            let args = fs::read_to_string(args)?;
            let mount = format!("type=bind,source={source},target=/work tree,relabel=shared");
            assert!(args.lines().any(|arg| arg == mount), "{args}");
        } else {
            assert!(
                stderr.contains("refusing to relabel workspace source"),
                "{stderr}"
            );
            assert!(!args.exists());
        }
    }
    Ok(())
}

#[test]
fn oversized_probe_output_is_rejected_and_disconnect_takes_precedence() -> Result<()> {
    for (exit, expected) in [
        ("0", "exceeds 64 KiB"),
        ("255", "provider \"remote\" is unreachable"),
    ] {
        let f = mount_fixture()?;
        let output = f
            .command("remote")
            .env("PROBE_OVERSIZED", "1")
            .env("PROBE_EXIT", exit)
            .args(["up", "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(stderr.contains(expected), "{stderr}");
        assert!(!f.0.join("provider-home/create-args").exists());
    }
    Ok(())
}

#[test]
fn protected_source_resumes_but_rebuild_preserves_original_without_journal() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mount_fixture()?;
        let runtime = f.0.join("runtime");
        fs::create_dir(&runtime)?;
        super::script(
            &f.0.join("custom podman"),
            include_str!("../fixtures/podman-rebuild.sh"),
        )?;
        let run = |action, protected| {
            let mut command = f.command(provider);
            command.env("RUNTIME_HOME", &runtime);
            if protected {
                command.env(
                    if provider == "local" {
                        "HOME"
                    } else {
                        "PROVIDER_HOME"
                    },
                    f.0.join("project"),
                );
            }
            command
                .args([action, "demo", "--provider", provider])
                .output()
        };
        let created = run("up", false)?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        if provider == "remote" {
            fs::remove_file(f.0.join("probes"))?;
        }
        let resumed = run("up", true)?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        if provider == "remote" {
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
            fs::remove_file(f.0.join("probes"))?;
        }
        let settings = fs::read(f.0.join("sshpod/config.yaml"))?;
        let creation = fs::read(runtime.join("create-args"))?;
        let original = runtime.join("containers").join(format!("{:064x}", 1));
        let fingerprint = fs::read(original.join("fingerprint"))?;
        let refused = run("rebuild", true)?;
        if provider == "local" && !std::path::Path::new("/sys/fs/selinux/enforce").exists() {
            ensure!(
                refused.status.success(),
                "{}",
                String::from_utf8_lossy(&refused.stderr)
            );
            assert!(!original.exists());
            assert!(fs::read_to_string(runtime.join("create-args"))?.contains("relabel=shared"));
            continue;
        }
        assert!(!refused.status.success());
        assert!(
            String::from_utf8(refused.stderr)?.contains("refusing to relabel workspace source")
        );
        assert_eq!(fs::read(f.0.join("sshpod/config.yaml"))?, settings);
        assert_eq!(fs::read(runtime.join("create-args"))?, creation);
        assert_eq!(fs::read(original.join("fingerprint"))?, fingerprint);
        assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
        if provider == "remote" {
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
        }
    }
    Ok(())
}

#[test]
fn check_and_up_reject_the_same_workspace_folder_characters() -> Result<()> {
    let f = mount_fixture()?;
    let (folder, reason) = (
        "/work\"space",
        "workspaceFolder must not contain double quotes",
    );
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({"image":"alpine","workspaceFolder":folder}))?,
    )?;
    let check = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    assert!(!check.status.success());
    assert!(String::from_utf8(check.stdout)?.contains(reason));
    let up = f
        .command("local")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!up.status.success());
    assert!(String::from_utf8(up.stderr)?.contains(reason));
    assert!(!f.0.join("create-args").exists());
    Ok(())
}

#[test]
fn explicit_mount_accepts_quotes_and_backslashes_in_workspace_folder() -> Result<()> {
    for (folder, explicit) in [
        ("/work\"space", true),
        ("/work\\space", true),
        ("/work\\space", false),
    ] {
        let f = mount_fixture()?;
        let mut document = serde_json::json!({"image":"alpine","workspaceFolder":folder});
        if explicit {
            document
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("expected object"))?
                .insert(
                    "workspaceMount".into(),
                    "type=volume,source=project,target=/workspace".into(),
                );
        }
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&document)?,
        )?;
        let check = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["check", "--config", ".devcontainer.json"])
            .output()?;
        ensure!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stdout)
        );
        let up = f
            .command("local")
            .args(["up", "demo", "--provider", "local"])
            .output()?;
        ensure!(
            up.status.success(),
            "{}",
            String::from_utf8_lossy(&up.stderr)
        );
        let args = fs::read_to_string(f.0.join("create-args"))?;
        assert!(
            args.lines()
                .any(|arg| arg == format!("sshpod.folder={folder}")),
            "{args}"
        );
        if explicit {
            assert!(
                args.lines()
                    .any(|arg| arg == "type=volume,source=project,target=/workspace")
            );
        } else {
            assert!(
                args.lines()
                    .any(|arg| arg.ends_with(&format!("target={folder},relabel=shared")))
            );
        }
    }
    Ok(())
}

#[test]
fn rebuild_migrates_symlink_source_and_next_up_has_no_drift() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = mount_fixture()?;
        super::script(
            &f.0.join("custom podman"),
            include_str!("../fixtures/podman-rebuild.sh"),
        )?;
        let checkout = f.0.join("checkout");
        fs::rename(f.0.join("project"), &checkout)?;
        symlink(&checkout, f.0.join("project"))?;
        let config = f.0.join("project/.devcontainer.json");
        let mut document = serde_json::json!({
            "image": "alpine", "workspaceFolder": "/work tree",
            "workspaceMount": "type=bind,source=${localWorkspaceFolder},target=/work tree"
        });
        fs::write(&config, serde_json::to_vec(&document)?)?;
        let run = |action| {
            f.command(provider)
                .args([action, "demo", "--provider", provider])
                .output()
        };
        let first = run("up")?;
        ensure!(
            first.status.success(),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        let runtime = if provider == "local" {
            f.0.clone()
        } else {
            f.0.join("provider-home")
        };
        let old_args = fs::read_to_string(runtime.join("create-args"))?;
        if provider == "remote" {
            let raw = format!(
                "type=bind,source={},target=/work tree",
                f.0.join("project").display()
            );
            assert!(old_args.lines().any(|arg| arg == raw), "{old_args}");
        }
        document
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected object"))?
            .remove("workspaceMount");
        fs::write(&config, serde_json::to_vec(&document)?)?;
        let resumed = run("up")?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        if provider == "remote" {
            assert!(
                String::from_utf8(resumed.stderr)?
                    .contains("was created without shared SELinux relabeling")
            );
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
            fs::remove_file(f.0.join("probes"))?;
        }
        let rebuilt = run("rebuild")?;
        ensure!(
            rebuilt.status.success(),
            "{}",
            String::from_utf8_lossy(&rebuilt.stderr)
        );
        assert!(String::from_utf8(rebuilt.stdout)?.contains("rebuilt and started"));
        let args = fs::read_to_string(runtime.join("create-args"))?;
        let mount = format!(
            "type=bind,source={},target=/work tree,relabel=shared",
            checkout.canonicalize()?.display()
        );
        assert!(args.lines().any(|arg| arg == mount), "{args}");
        assert!(
            !runtime
                .join("containers")
                .join(format!("{:064x}", 1))
                .exists()
        );
        if provider == "remote" {
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
            fs::remove_file(f.0.join("probes"))?;
        }
        let resumed = run("up")?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        let stderr = String::from_utf8(resumed.stderr)?;
        assert!(
            !stderr.contains("configuration drift")
                && !stderr.contains("was created without shared SELinux relabeling"),
            "{stderr}"
        );
        if provider == "remote" {
            assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
        }
    }
    Ok(())
}

fn pre_relabel_fixture(provider: &str, document: &serde_json::Value) -> Result<Fixture> {
    let f = mount_fixture()?;
    let runtime = f.0.join("custom podman");
    super::script(
        &runtime,
        &fs::read_to_string(&runtime)?.patch(
            "    create)",
            "    build) echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef ;;\n    create)",
        ),
    )?;
    fs::rename(f.0.join("project"), f.0.join("checkout"))?;
    symlink(f.0.join("checkout"), f.0.join("project"))?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(document)?,
    )?;
    let first = f
        .command(provider)
        .args(["up", "demo", "--provider", provider])
        .output()?;
    ensure!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        !f.0.join("probes").exists(),
        "explicit mount must not probe"
    );
    Ok(f)
}

#[test]
fn pre_relabel_fingerprint_resumes_with_warning_on_both_providers() -> Result<()> {
    for (provider, enabled) in [
        (
            "local",
            std::path::Path::new("/sys/fs/selinux/enforce").exists(),
        ),
        ("remote", true),
        ("remote", false),
    ] {
        let mut document = serde_json::json!({
            "build": {"dockerfile": "Dockerfile"},
            "workspaceFolder": "/work tree",
            "workspaceMount": "type=bind,source=${localWorkspaceFolder},target=/work tree",
            "initializeCommand": ["/bin/sh", "-c", "printf 'FROM alpine\\n' > Dockerfile"],
            "postStartCommand": ["/bin/sh", "-c", "echo migration-hook >&2"]
        });
        let f = pre_relabel_fixture(provider, &document)?;
        if !enabled {
            fs::remove_file(f.0.join("selinux-enforce"))?;
        }
        let config = f.0.join("project/.devcontainer.json");
        let runtime_home = if provider == "local" {
            f.0.clone()
        } else {
            f.0.join("provider-home")
        };
        let fingerprint = fs::read(runtime_home.join("fingerprint"))?;
        let creation = fs::read(runtime_home.join("create-args"))?;
        document
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("expected configuration object"))?
            .remove("workspaceMount");
        fs::write(&config, serde_json::to_vec(&document)?)?;
        for state in ["exited\n", "running\n"] {
            // Planning must fingerprint the Dockerfile regenerated by initializeCommand.
            fs::write(f.0.join("project/Dockerfile"), "FROM stale\n")?;
            let settings = f.0.join("sshpod/config.yaml");
            fs::write(
                &settings,
                fs::read_to_string(&settings)?.replacen(
                    &format!("      {provider}:\n"),
                    &format!("      {provider}:\n        pendingHook: postStart\n"),
                    1,
                ),
            )?;
            fs::write(runtime_home.join("state"), state)?;
            let resumed = f
                .command(provider)
                .args(["up", "demo", "--provider", provider])
                .output()?;
            ensure!(
                resumed.status.success(),
                "{}",
                String::from_utf8_lossy(&resumed.stderr)
            );
            let stderr = String::from_utf8(resumed.stderr)?;
            let hook = stderr
                .find("migration-hook")
                .ok_or_else(|| anyhow::anyhow!("pending container hook missing"))?;
            let warning = stderr.find("was created without shared SELinux relabeling");
            assert_eq!(warning.is_some(), enabled, "{stderr}");
            if let Some(warning) = warning {
                assert!(warning < hook, "{stderr}");
                assert!(
                    stderr.contains(&format!("sshpod rebuild demo --provider {provider}")),
                    "{stderr}"
                );
            }
            if provider == "remote" {
                assert_eq!(fs::read_to_string(f.0.join("probes"))?, "probe\n");
                fs::remove_file(f.0.join("probes"))?;
            }
            assert_eq!(
                fs::read_to_string(f.0.join("project/Dockerfile"))?,
                "FROM alpine\n"
            );
            assert!(!fs::read_to_string(&settings)?.contains("pendingHook:"));
        }
        assert!(
            !f.0.join("probes").exists(),
            "resume must not probe relabel policy"
        );
        assert_eq!(fs::read_to_string(runtime_home.join("state"))?, "running\n");
        assert_eq!(fs::read(runtime_home.join("fingerprint"))?, fingerprint);
        assert_eq!(fs::read(runtime_home.join("create-args"))?, creation);
        fs::write(
            &config,
            r#"{"image":"different","workspaceFolder":"/work tree"}"#,
        )?;
        let drift = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        assert!(!drift.status.success());
        assert!(String::from_utf8(drift.stderr)?.contains("configuration drift"));
    }
    Ok(())
}
