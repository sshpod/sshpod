//! Regression coverage for the client snapshot and session-entry probe.
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn implicit_selection_reads_before_start_and_uses_the_default_provider() -> Result<()> {
    let f = fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    fs::write(
        &settings,
        format!(
            "defaultProvider: remote\n{}",
            fs::read_to_string(&settings)?
        ),
    )?;
    for key in ["name", "email"] {
        let global = f.0.join("client/bad");
        fs::write(&global, format!("[user]\n {key} = م\u{061c}رحبا\n"))?;
        refused(
            &session_command(&f, "remote", "ssh")
                .args(["--start", "--git-identity"])
                .env("GIT_CONFIG_GLOBAL", global)
                .output()?,
            "contains control characters",
        )?;
        assert!(!f.0.join("contact").exists());
    }
    fs::write(f.0.join("check"), MATCH_CLIENT)?;
    success(
        &session_command(&f, "remote", "ssh")
            .args(["--git-identity", "--start"])
            .output()?,
    )?;
    assert!(
        fs::read_to_string(f.0.join("contact"))?
            .lines()
            .any(|v| v == "ssh")
    );
    Ok(())
}

#[test]
fn inaccessible_client_configuration_stops_before_contact() -> Result<()> {
    let f = fixture()?;
    let run = || {
        let mut cmd = command(&f, "remote", "ssh");
        cmd.args(["--git-identity", "--start"]);
        cmd
    };
    let home = f.0.join("client");
    let global = home.join(".gitconfig");
    fs::remove_file(&global)?;
    fs::create_dir(&global)?;
    refused(&run().output()?, "directory")?;
    fs::remove_dir(&global)?;
    let insecure = f.0.join("shared");
    fs::create_dir(&insecure)?;
    if !rustix::process::geteuid().is_root() {
        fs::set_permissions(&insecure, fs::Permissions::from_mode(0o0))?;
        let inaccessible = run()
            .env("GIT_CONFIG_GLOBAL", insecure.join("config"))
            .output()?;
        fs::set_permissions(&insecure, fs::Permissions::from_mode(0o700))?;
        refused(&inaccessible, "cannot access")?;
        let xdg = home.join("xdg/git");
        fs::set_permissions(&xdg, fs::Permissions::from_mode(0o0))?;
        let inaccessible = run().output()?;
        fs::set_permissions(&xdg, fs::Permissions::from_mode(0o700))?;
        refused(&inaccessible, "cannot access")?;
    }
    assert!(!f.0.join("contact").exists());
    Ok(())
}

#[test]
fn successful_client_read_with_a_diagnostic_stops_before_contact() -> Result<()> {
    let f = fixture()?;
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
echo identity-sentinel@example.invalid >&2
exec /usr/bin/git "$@"
"#,
    )?;
    refused(
        &command(&f, "remote", "ssh")
            .args(["--start", "--git-identity"])
            .output()?,
        "global Git configuration",
    )?;
    assert!(!f.0.join("contact").exists());
    Ok(())
}

#[test]
fn intentional_image_author_and_committer_overrides_take_precedence() -> Result<()> {
    let f = running()?;
    fs::write(
        f.0.join("image-env"),
        "GIT_AUTHOR_NAME=Image Author\nGIT_COMMITTER_EMAIL=image@example.invalid\n",
    )?;
    success(&exec(&f, "remote", r#"set -eu
case "$(git var GIT_AUTHOR_IDENT)" in 'Image Author <identity-sentinel@example.invalid> '*) ;; *) exit 1;; esac
case "$(git var GIT_COMMITTER_IDENT)" in *' <image@example.invalid> '*) ;; *) exit 1;; esac
"#).output()?)?;
    Ok(())
}

#[test]
fn client_reads_both_values_before_the_profile_changes() -> Result<()> {
    let f = running()?;
    // A profile switch after every client Git process makes two independent
    // reads select a mismatched pair. The first read includes duplicate names.
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$HOME" != "$FIXTURE_ROOT/client" ]; then exec /usr/bin/git "$@"; fi
/usr/bin/git "$@"
status=$?
echo read >> "$FIXTURE_ROOT/reads"
mv "$HOME/next" "$HOME/.gitconfig" || exit 2
exit "$status"
"#,
    )?;
    fs::write(
        f.0.join("client/next"),
        "[user]\n name = Other\n email = other@example.invalid\n",
    )?;
    success(&exec(&f, "remote", MATCH_CLIENT).output()?)?;
    assert_eq!(fs::read_to_string(f.0.join("reads"))?, "read\n");
    Ok(())
}

#[test]
fn older_git_override_and_system_only_identity_skip_the_probe() -> Result<()> {
    let f = running()?;
    // Model Git before 2.32 ignoring GIT_CONFIG_GLOBAL. Point the simulated
    // system configuration at a real file even after the client scrubs GIT_*.
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
unset GIT_CONFIG_GLOBAL
export GIT_CONFIG_SYSTEM="$FIXTURE_ROOT/client/system"
exec /usr/bin/git "$@"
"#,
    )?;
    fs::write(
        f.0.join("client/system"),
        "[user]\n name = System\n email = system@example.invalid\n",
    )?;
    fs::write(f.0.join("probe-response"), "exit 99\n")?;
    let check = r#"test -z "${GIT_CONFIG_COUNT+x}${GIT_CONFIG_KEY_0+x}${GIT_CONFIG_VALUE_0+x}""#;
    for path in ["/dev/null", ""] {
        success(
            &exec(&f, "remote", check)
                .env("GIT_CONFIG_GLOBAL", path)
                .output()?,
        )?;
    }
    fs::remove_file(f.0.join("client/.gitconfig"))?;
    fs::remove_file(f.0.join("client/xdg/git/config"))?;
    success(&exec(&f, "remote", check).output()?)?;
    assert!(!f.0.join("events").exists());
    Ok(())
}

#[test]
fn original_image_environment_is_required_for_collision_checks() -> Result<()> {
    let f = running()?;
    install_probe_driver(&f)?;
    fs::write(f.0.join("dashed-key"), "")?;
    refused(
        &exec(&f, "local", "touch ran").output()?,
        "configuration environment conflicts",
    )?;
    fs::write(f.0.join("no-proc"), "")?;
    refused(
        &exec(&f, "local", "touch ran").output()?,
        "could not execute the probe",
    )?;
    assert!(!f.0.join("container/repo/ran").exists());
    Ok(())
}

#[test]
fn local_attach_sets_one_field_before_identity_injection() -> Result<()> {
    attach_sets_one_field("local")
}

#[test]
fn remote_attach_sets_one_field_before_identity_injection() -> Result<()> {
    attach_sets_one_field("remote")
}

fn attach_sets_one_field(target: &str) -> Result<()> {
    let f = running()?;
    let path = f.0.join("project/.devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    config.as_object_mut().context("workspace config")?.insert(
        "postAttachCommand".into(),
        serde_json::json!(
            r#"test -z "${GIT_CONFIG_COUNT+x}" && git config --local user.name 'From attach'"#
        ),
    );
    fs::write(path, serde_json::to_vec(&config)?)?;
    fs::write(
        f.0.join("container/included"),
        "[sshpod]\n probe = enabled\n",
    )?;
    fs::write(
        f.0.join("check"),
        r#"set -eu
test "$GIT_CONFIG_COUNT" = 1
test "$GIT_CONFIG_KEY_0" = user.email
git config --null --get user.email | cmp - "$FIXTURE_ROOT/email"
test "$(git config --get user.name)" = 'From attach'
"#,
    )?;
    success(&command(&f, target, "ssh").arg("--git-identity").output()?)?;
    Ok(())
}

#[test]
fn execution_errors_preserve_io_causes_without_identity_output() -> Result<()> {
    let f = running()?;
    let empty = f.0.join("empty");
    fs::create_dir(&empty)?;
    // The outer deadline still needs its executable.
    let timeout = std::env::split_paths(&super::super::provider_fixture::path(&f))
        .map(|dir| dir.join("timeout"))
        .find(|p| p.is_file())
        .context("missing timeout")?;
    std::os::unix::fs::symlink(timeout, empty.join("timeout"))?;
    let result = exec(&f, "local", "touch ran").env("PATH", empty).output()?;
    refused(&result, "No such file or directory")?;
    assert!(!f.0.join("contact").exists());
    if rustix::process::geteuid().is_root() {
        return Ok(());
    }
    let runtime = f.0.join("runtime");
    fs::create_dir(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    // Make the runtime parent read-only after the snapshot. The local probe then
    // fails while creating the directory for its private environment file.
    script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$HOME" = "$FIXTURE_ROOT/client" ]; then
    chmod 500 "$XDG_RUNTIME_DIR" || exit 2
fi
exec /usr/bin/git "$@"
"#,
    )?;
    let result = command(&f, "local", "exec")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("TMPDIR", &runtime)
        .args([
            "--env",
            "PRIVATE=value",
            "--git-identity",
            "--",
            "touch",
            "ran",
        ])
        .output()?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    refused(&result, "could not execute the probe")?;
    let diagnostic = String::from_utf8(result.stderr)?;
    ensure!(diagnostic.contains("Permission denied"), "{diagnostic}");
    assert!(!f.0.join("container/repo/ran").exists());
    Ok(())
}

const GENERATION: &str = "0123456789abcdef";

fn recorded_fixture() -> Result<Fixture> {
    let f = running()?;
    let podman = f.0.join("custom podman");
    let folder = f.0.join("container/repo");
    let id = super::super::ID;
    let extra = format!(r#""Image":"{id}","Id":"%s""#);
    let labels = format!(
        r#""sshpod.folder":"{}","sshpod.agent-generation":"{GENERATION}","sshpod.workspace":"demo""#,
        folder.display()
    );
    script(
        &podman,
        &fs::read_to_string(&podman)?
            .replace(r#""Id":"%s""#, &extra)
            .replace(r#""sshpod.workspace":"demo""#, &labels)
            .replace(
                "test \"$FIXTURE_USER\" = session-user",
                "test \"$FIXTURE_USER\" = 1001:1002",
            ),
    )?;
    fs::write(f.0.join("inspect-output"), format!(r#"["{id}",false]"#))?;
    fs::write(f.0.join("fingerprint"), "v1:fixture")?;
    fs::write(
        f.0.join("mapping-record"),
        "v1:v1:fixture:auto:1001:1002:0:0:remoteUser=session-user",
    )?;
    Ok(f)
}

fn invalid_document(f: &Fixture) -> Result<()> {
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"base","remoteUser":"wrong","workspaceFolder":"/wrong","remoteEnv":{"MODE":42},"postAttachCommand":"touch unexpected-hook"}"#,
    )?;
    Ok(())
}

#[test]
fn recovery_uses_recorded_user_folder_and_explicit_environment() -> Result<()> {
    let f = recorded_fixture()?;
    invalid_document(&f)?;
    fs::write(
        f.0.join("image-env"),
        "SSH_AUTH_SOCK=/image-socket\nMODE=image\n",
    )?;
    let probe = r#"set -eu
test "$MODE" = explicit
test -z "${GIT_CONFIG_COUNT+x}${GIT_CONFIG_VALUE_0+x}${SSH_AUTH_SOCK+x}"
printf 'SSHPOD_GIT_BEGIN\n00000\n00\nsupported\nSSHPOD_GIT_END\n'
"#;
    fs::write(f.0.join("probe-response"), probe)?;
    fs::write(
        f.0.join("check"),
        format!("{MATCH_CLIENT}\ntest \"$MODE\" = explicit && test \"$SSH_AUTH_SOCK\" = /chosen\n"),
    )?;
    let recover = || {
        let mut cmd = command(&f, "remote", "ssh");
        cmd.args([
            "--recover",
            "--git-identity",
            "--env",
            "MODE=explicit",
            "--env",
            "SSH_AUTH_SOCK=/chosen",
        ]);
        cmd
    };
    let result = recover().output()?;
    success(&result)?;
    ensure!(String::from_utf8(result.stderr)?.contains("Recovery session"));
    refused(
        &recover()
            .args(["--env", "GIT_CONFIG_VALUE_orphan="])
            .output()?,
        "configuration environment conflicts",
    )?;
    assert_eq!(
        fs::read_to_string(f.0.join("events"))?,
        "probe\nshell\nprobe\n"
    );
    assert!(!f.0.join("user-env-probes").exists());
    assert!(!f.0.join("container/repo/unexpected-hook").exists());
    Ok(())
}

pub(super) fn agent_fixture(recovery: bool) -> Result<Fixture> {
    let f = recorded_fixture()?;
    if recovery {
        invalid_document(&f)?;
    }
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?.replace("type: local", "type: local\n    forwardAgent: true"),
    )?;
    fs::write(f.0.join("image-env"), "SSH_AUTH_SOCK=/image-socket\n")?;
    fs::write(
        f.0.join("probe-response"),
        r#"set -eu
test -z "${SSH_AUTH_SOCK+x}${GIT_CONFIG_VALUE_0+x}"
for socket in "$AGENT_DIR"/*.sock; do test ! -S "$socket"; done
echo checked >> "$FIXTURE_ROOT/socket-check"
if [ -f "$FIXTURE_ROOT/refuse" ]; then exit 2; fi
printf 'SSHPOD_GIT_BEGIN\n00000\n00\nsupported\nSSHPOD_GIT_END\n'
"#,
    )?;
    Ok(f)
}

pub(super) fn agent_command(f: &Fixture, action: &str) -> Command {
    let dir = f.0.join("sshpod-agent").join(GENERATION);
    let mut cmd = command(f, "local", action);
    cmd.env(
        "RUNTIME_RESULT",
        serde_json::json!({"AgentSources":[dir, null]}).to_string(),
    )
    .env("AGENT_DIR", dir)
    .env("SSH_AUTH_SOCK", f.0.join("client.sock"));
    cmd
}

fn agent_session(f: &Fixture, recovery: bool) -> Command {
    let mut cmd = agent_command(f, "exec");
    if recovery {
        cmd.arg("--recover");
    }
    cmd.args([
        "--git-identity",
        "--",
        "/bin/sh",
        "-ec",
        r#"
test "$GIT_CONFIG_COUNT" = 2
test -S "$AGENT_DIR/${SSH_AUTH_SOCK##*/}"
touch "$FIXTURE_ROOT/agent-used"
"#,
    ]);
    cmd
}

#[test]
fn failed_identity_check_never_starts_the_default_agent() -> Result<()> {
    for recovery in [false, true] {
        let f = agent_fixture(recovery)?;
        fs::write(f.0.join("refuse"), "")?;
        refused(
            &agent_session(&f, recovery).output()?,
            "could not execute the probe",
        )?;
        assert_eq!(fs::read_to_string(f.0.join("socket-check"))?, "checked\n");
        assert!(!f.0.join("agent-used").exists());
        let generation = f.0.join("sshpod-agent").join(GENERATION);
        assert!(!generation.exists());
        // The same unavailable upstream agent must now fail at lease startup,
        // after a successful probe. This also checks that the fixture supplied
        // a usable generation on both the ordinary and recovery paths.
        fs::remove_file(f.0.join("refuse"))?;
        let result = agent_session(&f, recovery).output()?;
        clean(&result)?;
        let diagnostic = String::from_utf8(result.stderr)?;
        ensure!(
            !result.status.success() && diagnostic.contains("cannot start local relay"),
            "{diagnostic}"
        );
        assert!(generation.is_dir());
    }
    Ok(())
}

#[test]
fn successful_identity_check_grants_the_final_command_its_agent() -> Result<()> {
    for recovery in [false, true] {
        let f = agent_fixture(recovery)?;
        let worker = super::super::agent::fake_agent(&f, 1)?;
        success(&agent_session(&f, recovery).output()?)?;
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("agent stopped"))??;
        assert_eq!(fs::read_to_string(f.0.join("socket-check"))?, "checked\n");
        assert!(f.0.join("agent-used").is_file());
    }
    Ok(())
}
