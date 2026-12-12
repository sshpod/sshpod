//! Regression coverage for fixture isolation and the Git identity check.
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn fixture_setup_preserves_the_inherited_git_directory() -> Result<()> {
    const CHILD: &str = "SSHPOD_TEST_FIXTURE_GIT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let f = Fixture::new()?;
        return configs(&f.0.join("client"));
    }

    let f = Fixture::new()?;
    fixture_git(&f.0, &["init", "-q"])?;
    let git = f.0.join(".git");
    let before = fs::read(git.join("config"))?;
    // Only the child inherits GIT_DIR. Other parallel tests keep their environment.
    let child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "git_identity::round_two::fixture_setup_preserves_the_inherited_git_directory",
        ])
        .env(CHILD, "1")
        .env("GIT_DIR", &git)
        .output()?;
    assert_eq!(before, fs::read(git.join("config"))?);
    ensure!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    Ok(())
}

#[test]
fn relative_client_configuration_paths_fail_before_provider_contact() -> Result<()> {
    let f = running()?;
    for key in ["HOME", "XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL"] {
        for mut cmd in [
            command(&f, "local", "exec"),
            session_command(&f, "local", "exec"),
        ] {
            refused(
                &cmd.args(["--git-identity", "--", "touch", "ran"])
                    .env(key, "..")
                    .output()?,
                &format!("{key} must be an absolute path"),
            )?;
        }
        assert!(!f.0.join("contact").exists());
    }
    Ok(())
}

#[test]
fn container_profile_switch_observes_only_one_identity_snapshot() -> Result<()> {
    let f = running()?;
    let home = f.0.join("container");
    fs::write(
        home.join("included"),
        "[user]\n email = container@example.invalid\n",
    )?;
    fs::write(home.join("next"), "[user]\n name = Container Name\n")?;
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$HOME" = "$FIXTURE_ROOT/container" ]; then
    case "$*" in *user*name*|*user*email*)
        /usr/bin/git "$@"
        status=$?
        echo read >> "$HOME/reads"
        if [ -f "$HOME/next" ]; then /bin/mv "$HOME/next" "$HOME/included" || exit 2; fi
        exit "$status";;
    esac
fi
exec /usr/bin/git "$@"
"#,
    )?;
    success(
        &exec(
            &f,
            "remote",
            r#"test "$GIT_CONFIG_COUNT" = 1 && test "$GIT_CONFIG_KEY_0" = user.name"#,
        )
        .output()?,
    )?;
    assert_eq!(fs::read_to_string(home.join("reads"))?, "read\n");
    assert!(!home.join("next").exists());
    Ok(())
}

#[test]
fn container_identity_warnings_abort_both_matches_and_misses() -> Result<()> {
    let f = running()?;
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$HOME" = "$FIXTURE_ROOT/container" ]; then
    case "$*" in *--get-regexp*) echo 'Identity sentinel' >&2;; esac
fi
exec /usr/bin/git "$@"
"#,
    )?;
    for profile in ["", "[user]\n name = configured\n"] {
        fs::write(f.0.join("container/included"), profile)?;
        refused(
            &exec(&f, "remote", "touch ran").output()?,
            "cannot read container Git configuration",
        )?;
        assert!(!f.0.join("container/repo/ran").exists());
    }
    Ok(())
}

fn workspace_property(f: &Fixture, key: &str, value: Option<serde_json::Value>) -> Result<()> {
    let path = f.0.join("project/.devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let object = config.as_object_mut().context("workspace config")?;
    if let Some(value) = value {
        object.insert(key.to_owned(), value);
    } else {
        object.remove(key);
    }
    fs::write(path, serde_json::to_vec(&config)?)?;
    Ok(())
}

#[test]
fn explicit_agent_waits_for_identity_when_no_attach_command_executes() -> Result<()> {
    for hook in [None, Some(serde_json::json!({}))] {
        let f = round_one::agent_fixture(false)?;
        workspace_property(&f, "postAttachCommand", hook)?;
        fs::write(f.0.join("refuse"), "")?;
        refused(
            &round_one::agent_command(&f, "ssh")
                .args(["--git-identity", "--forward-agent"])
                .output()?,
            "could not execute the probe",
        )?;
        assert_eq!(fs::read_to_string(f.0.join("socket-check"))?, "checked\n");
        assert!(!f.0.join("sshpod-agent").exists());
        assert_eq!(fs::read_to_string(f.0.join("events"))?, "probe\n");
    }
    Ok(())
}

#[test]
fn explicit_agent_serves_attach_and_shell_on_either_side_of_the_probe() -> Result<()> {
    let f = round_one::agent_fixture(false)?;
    script(
        &f.0.join("list-identities"),
        r#"#!/usr/bin/python3
import os, socket
from pathlib import Path
path = Path(os.environ["AGENT_DIR"]) / Path(os.environ["SSH_AUTH_SOCK"]).name
with socket.socket(socket.AF_UNIX) as agent:
    agent.settimeout(2)
    agent.connect(str(path))
    agent.sendall(bytes([0, 0, 0, 1, 11]))
    with agent.makefile("rb") as reply:
        assert reply.read(9) == bytes([0, 0, 0, 5, 12, 0, 0, 0, 0])
with (Path(os.environ["FIXTURE_ROOT"]) / "endpoints").open("a") as log:
    print(path, file=log)
"#,
    )?;
    workspace_property(
        &f,
        "postAttachCommand",
        Some(serde_json::json!(
            r#"test -z "${GIT_CONFIG_COUNT+x}" && "$FIXTURE_ROOT/list-identities" && echo attach >> "$FIXTURE_ROOT/events""#
        )),
    )?;
    fs::write(
        f.0.join("check"),
        r#"test "$GIT_CONFIG_COUNT" = 2 && "$FIXTURE_ROOT/list-identities""#,
    )?;
    let worker = super::super::agent::fake_agent(&f, 4)?;
    success(
        &round_one::agent_command(&f, "ssh")
            .args(["--git-identity", "--forward-agent"])
            .output()?,
    )?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("agent stopped"))??;
    assert_eq!(
        fs::read_to_string(f.0.join("events"))?,
        "attach\nprobe\nshell\n"
    );
    assert_eq!(fs::read_to_string(f.0.join("socket-check"))?, "checked\n");
    let endpoints = fs::read_to_string(f.0.join("endpoints"))?;
    let (attach, shell) = endpoints
        .trim_end()
        .split_once('\n')
        .context("missing shell endpoint")?;
    assert_ne!(attach, shell);
    Ok(())
}

#[test]
fn container_distinguishes_absent_and_inaccessible_git_configuration() -> Result<()> {
    let f = running()?;
    let home = f.0.join("container");
    for (setting, path) in [
        ("", home.join(".gitconfig")),
        ("", home.join("xdg/git/config")),
        ("GIT_CONFIG_GLOBAL", home.join("custom-global/config")),
        ("GIT_CONFIG_SYSTEM", home.join("custom-system/config")),
    ] {
        let parent = path.parent().context("config parent")?;
        fs::create_dir_all(parent)?;
        if !setting.is_empty() {
            fs::write(
                f.0.join("image-env"),
                format!("{setting}={}\n", path.display()),
            )?;
        }
        if path.exists() {
            fs::remove_file(&path)?;
        }
        success(&exec(&f, "remote", MATCH_CLIENT).output()?)?;
        fs::write(&path, "[core]\n bare = false\n")?;
        if rustix::process::geteuid().is_root() {
            continue;
        }
        // The fixture executes with the same effective UID as the simulated session.
        for denied in [path.as_path(), parent] {
            // The fixture needs its own home to reach its workspace.
            if denied == home {
                continue;
            }
            let permissions = fs::metadata(denied)?.permissions();
            fs::set_permissions(denied, fs::Permissions::from_mode(0o000))?;
            let result = exec(&f, "remote", "touch ran").output();
            fs::set_permissions(denied, permissions)?;
            refused(&result?, "cannot read container Git configuration")?;
            assert!(!home.join("repo/ran").exists());
        }
    }
    Ok(())
}

#[test]
fn container_checks_gits_default_system_config_when_enabled() -> Result<()> {
    let f = running()?;
    // Model a Git installation with a custom system prefix. Only Git knows
    // this path; the container environment has no GIT_CONFIG_SYSTEM override.
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?
            .replace(r#" GIT_CONFIG_SYSTEM="$FIXTURE_ROOT/container/system""#, ""),
    )?;
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$HOME" = "$FIXTURE_ROOT/container" ]; then export GIT_CONFIG_SYSTEM="$HOME/system"; fi
exec /usr/bin/git "$@"
"#,
    )?;
    let system = f.0.join("container/system");
    fs::remove_file(&system)?;
    success(&exec(&f, "remote", MATCH_CLIENT).output()?)?;
    if !rustix::process::geteuid().is_root() {
        fs::write(&system, "[core]\n bare = false\n")?;
        fs::set_permissions(&system, fs::Permissions::from_mode(0o000))?;
        refused(
            &exec(&f, "remote", "touch ran").output()?,
            "cannot read container Git configuration",
        )?;
        assert!(!f.0.join("container/repo/ran").exists());
        fs::write(f.0.join("image-env"), "GIT_CONFIG_NOSYSTEM=true\n")?;
        success(&exec(&f, "remote", MATCH_CLIENT).output()?)?;
    }
    Ok(())
}

#[test]
fn aggregate_client_limit_counts_every_overridden_record() -> Result<()> {
    let f = running()?;
    let global = f.0.join("client/explicit");
    // Each of the sixteen NUL-delimited records occupies exactly 4096 bytes.
    let value = format!(
        "Identity sentinel{}",
        "x".repeat(4096 - b"user.name\nIdentity sentinel\0".len())
    );
    let record = format!(" name = {value}\n");
    let config = format!("[user]\n{}", record.repeat(16));
    fs::write(&global, &config)?;
    let run = || {
        exec(&f, "remote", r#"test "$GIT_CONFIG_COUNT" = 1 && test "$GIT_CONFIG_KEY_0" = user.name && test "${#GIT_CONFIG_VALUE_0}" = 4085"#)
            .env("GIT_CONFIG_GLOBAL", &global).output()
    };
    success(&run()?)?;
    fs::remove_file(f.0.join("contact"))?;
    fs::write(&global, format!("{}x\n", config.trim_end()))?;
    refused(&run()?, "exceeds 64 KiB")?;
    assert!(!f.0.join("contact").exists());
    Ok(())
}

fn local_profile_with_git_stack() -> Result<Fixture> {
    let f = running()?;
    workspace_property(&f, "userEnvProbe", Some("loginShell".into()))?;
    fs::write(
        f.0.join("client/user-env-probe"),
        r"printf 'SSHPOD_USER_ENV_BEGIN\000GIT_CONFIG_COUNT=1\000GIT_CONFIG_KEY_0=user.name\000GIT_CONFIG_VALUE_0=Identity sentinel from profile\000SSHPOD_USER_ENV_END\000'
",
    )?;
    Ok(f)
}

#[test]
fn local_user_env_probe_git_stack_refuses_partial_identity_injection() -> Result<()> {
    let f = local_profile_with_git_stack()?;
    refused(
        &exec(&f, "local", "touch ran").output()?,
        "configuration environment conflicts",
    )?;
    assert!(!f.0.join("container/repo/ran").exists());
    assert_eq!(
        fs::read_to_string(f.0.join("client/user-env-probes"))?,
        "probe\n"
    );
    Ok(())
}

#[test]
fn local_profile_with_complete_identity_preserves_its_git_stack() -> Result<()> {
    let f = local_profile_with_git_stack()?;
    fs::write(
        f.0.join("container/included"),
        "[user]\n email = container@example.invalid\n",
    )?;
    success(&exec(&f, "local", r#"test "$GIT_CONFIG_COUNT" = 1 && test "$(git config user.name)" = 'Identity sentinel from profile' && test "$(git config user.email)" = container@example.invalid"#).output()?)?;
    Ok(())
}
