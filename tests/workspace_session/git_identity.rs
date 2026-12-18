//! Run real Git in separate client, provider, and container configuration trees.
use crate::Patch as _;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use super::{Fixture, fixture_git, script};
use anyhow::{Context, Result, ensure};

#[path = "git_identity/round_one.rs"]
mod round_one;
#[path = "git_identity/round_two.rs"]
mod round_two;

const NAME: &str = "  Identity sentinel ' \" $ ` = , # 雪  ";
const EMAIL: &str = "identity-sentinel@example.invalid";

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut result = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_symlink() {
            result.insert(
                path.clone(),
                fs::read_link(path)?
                    .into_os_string()
                    .as_encoded_bytes()
                    .to_vec(),
            );
        } else if entry.file_type()?.is_dir() {
            result.insert(path.clone(), Vec::new());
            result.extend(tree(&path)?);
        } else if path
            .extension()
            .is_none_or(|extension| extension != "profraw")
        {
            // Coverage runs write profiles relative to each process's
            // working directory; they are not Git configuration.
            result.insert(path.clone(), fs::read(path)?);
        }
    }
    Ok(result)
}

/// The paths whose presence or contents differ between two inventories.
fn changed(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn configs(home: &Path) -> Result<()> {
    let repo = home.join("repo");
    fs::create_dir_all(&repo)?;
    for path in [home, &repo] {
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    fixture_git(&repo, &["init", "-q"])?;
    fixture_git(&repo, &["config", "extensions.worktreeConfig", "true"])?;
    fixture_git(&repo, &["config", "core.repositoryformatversion", "1"])?;
    fs::write(
        repo.join(".git/config.worktree"),
        "[test]\n scope = worktree\n",
    )?;
    fs::create_dir_all(home.join("xdg/git"))?;
    fs::write(home.join("system"), "[commit]\n gpgSign = true\n")?;
    fs::write(
        home.join("included"),
        "[gpg \"ssh\"]\n program = user-signer\n",
    )?;
    fs::write(home.join(".gitconfig"), "[include]\n path = included\n")?;
    fs::write(home.join("xdg/git/config"), "[gpg]\n format = ssh\n")?;
    Ok(())
}

fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    for scope in ["client", "provider", "container"] {
        configs(&f.0.join(scope))?;
    }
    let client = f.0.join("client");
    fs::write(
        client.join("xdg/git/config"),
        format!("[user]\n email = {EMAIL}\n name = earlier\n"),
    )?;
    fs::write(client.join("included"), "[user]\n name = duplicate\n")?;
    fixture_git(
        &client,
        &["config", "--file", "included", "--add", "user.name", NAME],
    )?;
    for (key, value) in [("name", NAME), ("email", EMAIL)] {
        fs::write(f.0.join(key), [value.as_bytes(), b"\0"].concat())?;
    }
    fs::write(
        f.0.join("provider/included"),
        "[user]\n name = provider\n email = provider@example.invalid\n",
    )?;
    let folder = f.0.join("container/repo");
    let hook = r#"test -z "${GIT_CONFIG_COUNT+x}" && test -z "${GIT_CONFIG_KEY_0+x}" && echo attach >> "$FIXTURE_ROOT/events""#;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image":"base", "workspaceFolder":folder, "remoteUser":"session-user", "userEnvProbe":"none",
            "postAttachCommand":hook,
            "postStartCommand":r#"test -z "${GIT_CONFIG_VALUE_0+x}" && echo start >> "$FIXTURE_ROOT/events""#
        }))?,
    )?;
    // Keep sshpod state outside the configuration trees we compare byte-for-byte.
    std::os::unix::fs::symlink(f.0.join("sshpod"), client.join("xdg/sshpod"))?;
    if cfg!(target_os = "macos") {
        install_probe_driver(&f)?;
        script(
            &f.0.join("setsid"),
            "#!/usr/bin/python3\nimport os, sys\nos.setsid()\nos.execvp(sys.argv[1], sys.argv[1:])\n",
        )?;
    }
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.patch(
            "exec /bin/sh",
            r#"export HOME="$FIXTURE_ROOT/provider" XDG_CONFIG_HOME="$FIXTURE_ROOT/provider/xdg"
unset GIT_CONFIG_GLOBAL
echo ssh >> "$FIXTURE_ROOT/contact"
exec /bin/sh"#,
        ),
    )?;
    let podman = include_str!("../fixtures/podman-lifecycle.sh")
        .patch("cd \"$HOME\"", "echo podman >> \"$FIXTURE_ROOT/contact\"\nHOME=$FIXTURE_ROOT\ncd \"$HOME\"")
        .patch("        unset FIXTURE_USER", r#"        unset FIXTURE_USER GIT_CONFIG_NOSYSTEM GIT_CONFIG_GLOBAL GIT_CONFIG_SYSTEM GIT_DIR GIT_WORK_TREE
        export HOME="$FIXTURE_ROOT/container" XDG_CONFIG_HOME="$FIXTURE_ROOT/container/xdg" GIT_CONFIG_SYSTEM="$FIXTURE_ROOT/container/system"
        if [ -f "$FIXTURE_ROOT/image-env" ]; then
            while IFS= read -r line; do export "$line"; done < "$FIXTURE_ROOT/image-env"
        fi"#)
        .patch("                --user)", "                --workdir) folder=$2; shift ;;\n                --user)")
        .patch(r#"        exec "$@" ;;"#, r#"        test "$FIXTURE_USER" = session-user
        test "$folder" = "$HOME/repo"
        cd "$folder"
        case " $* " in *' sshpod-git-identity '*)
            echo probe >> "$FIXTURE_ROOT/events"
            # Apply Podman's in-command env removals before intercepting the probe.
            if [ "$1" = env ]; then
                shift
                while [ "$1" = -u ]; do unset "$2"; shift 2; done
                test "$1" = --; shift
            fi
            if [ -f "$FIXTURE_ROOT/probe-response" ]; then exec /bin/sh "$FIXTURE_ROOT/probe-response"; fi
            if [ -x "$FIXTURE_ROOT/probe-driver" ]; then exec "$FIXTURE_ROOT/probe-driver" "$@"; fi ;;
        esac
        exec "$@" ;;"#);
    script(&f.0.join("custom podman"), &podman)?;
    script(
        &f.0.join("session-shell"),
        r#"#!/bin/sh
echo shell >> "$FIXTURE_ROOT/events"
if [ -f "$FIXTURE_ROOT/check" ]; then exec /bin/sh "$FIXTURE_ROOT/check"; fi
"#,
    )?;
    Ok(f)
}

// The simulated Linux container has no procfs on macOS. Preserve the native
// environment bytes at exec there, including names a shell cannot import.
fn install_probe_driver(f: &Fixture) -> Result<()> {
    script(
        &f.0.join("probe-driver"),
        r#"#!/usr/bin/python3
import os, sys, tempfile
from pathlib import Path
args = sys.argv[1:]
root = Path(os.environ["FIXTURE_ROOT"])
if (root / "dashed-key").exists():
    os.environ["GIT_CONFIG_KEY_build-tag"] = "reserved"
if (root / "no-proc").exists():
    path = "/nonexistent/proc/environ"
elif sys.platform == "darwin":
    snapshot = tempfile.TemporaryFile()
    snapshot.write(b"".join(k + b"=" + v + b"\0" for k, v in os.environb.items()))
    snapshot.seek(0)
    os.set_inheritable(snapshot.fileno(), True)
    path = f"/dev/fd/{snapshot.fileno()}"
else:
    path = "/proc/$$/environ"
args = [s.replace("/proc/$$/environ", path) for s in args]
os.execvp(args[0], args)
"#,
    )
}

fn command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut cmd = session_command(f, provider, action);
    cmd.args(["--provider", provider]);
    cmd
}

fn session_command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut deadline = Command::new("timeout");
    deadline.args(["-s", "KILL", "20", env!("CARGO_BIN_EXE_sshpod")]);
    let mut cmd = f.command_with(provider, deadline);
    cmd.current_dir(f.0.join("client/repo"))
        .env("FIXTURE_ROOT", &f.0)
        .env("XDG_RUNTIME_DIR", &f.0)
        .env("HOME", f.0.join("client"))
        .env("XDG_CONFIG_HOME", f.0.join("client/xdg"))
        .env("GIT_CONFIG_SYSTEM", f.0.join("client/system"))
        // macOS's python3 otherwise caches bytecode under $HOME/Library,
        // which here is inside the inventoried client and container trees.
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .args([action, "demo"]);
    cmd
}

fn clean(output: &Output) -> Result<()> {
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        ensure!(
            !text.contains("Identity sentinel") && !text.contains(EMAIL),
            "identity escaped to public output"
        );
    }
    Ok(())
}

fn success(output: &Output) -> Result<()> {
    clean(output)?;
    ensure!(
        output.status.success(),
        "session {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

const MATCH_CLIENT: &str = r#"set -eu
git config --null --get user.name | cmp - "$FIXTURE_ROOT/name"
git config --null --get user.email | cmp - "$FIXTURE_ROOT/email"
"#;

fn inventory(f: &Fixture) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut inventory = BTreeMap::new();
    for scope in ["client", "provider", "container"] {
        inventory.extend(tree(&f.0.join(scope))?);
    }
    Ok(inventory)
}

#[test]
fn repeated_local_sessions_preserve_git_configuration_and_state() -> Result<()> {
    repeated_sessions("local")
}

#[test]
fn repeated_remote_sessions_preserve_git_configuration_and_state() -> Result<()> {
    repeated_sessions("remote")
}

fn repeated_sessions(provider: &str) -> Result<()> {
    let f = fixture()?;
    let before = inventory(&f)?;
    fs::write(f.0.join("check"), MATCH_CLIENT)?;
    success(
        &command(&f, provider, "ssh")
            .args(["--start", "--git-identity"])
            .output()?,
    )?;
    let settings = fs::read(f.0.join("sshpod/config.yaml"))?;
    for _ in 0..2 {
        success(
            &command(&f, provider, "ssh")
                .arg("--git-identity")
                .output()?,
        )?;
        success(
            &command(&f, provider, "exec")
                .args(["--git-identity", "--", "/bin/sh", "-c", MATCH_CLIENT])
                .output()?,
        )?;
        success(
            &command(&f, provider, "exec")
                .args(["--", "/bin/sh", "-c", r#"test -z "${GIT_CONFIG_COUNT+x}""#])
                .output()?,
        )?;
    }
    assert_eq!(
        fs::read_to_string(f.0.join("events"))?,
        "start\nattach\nprobe\nshell\nattach\nprobe\nshell\nprobe\nattach\nprobe\nshell\nprobe\n"
    );
    let after = inventory(&f)?;
    let changed = changed(&before, &after);
    assert!(
        changed.is_empty(),
        "Git configuration tree changed: {changed:?}"
    );
    assert_eq!(settings, fs::read(f.0.join("sshpod/config.yaml"))?);
    let mut state = tree(&f.0.join("sshpod"))?;
    for file in [
        "fingerprint",
        "mapping-record",
        "metadata-record",
        "create-args",
        "create-env",
    ] {
        let path = f.0.join(file);
        state.insert(path.clone(), fs::read(path)?);
    }
    for value in state.values() {
        let text = String::from_utf8_lossy(value);
        assert!(!text.contains("Identity sentinel") && !text.contains(EMAIL));
    }
    Ok(())
}

fn running() -> Result<Fixture> {
    let f = fixture()?;
    fs::write(f.0.join("state"), "running\n")?;
    Ok(f)
}

fn exec(f: &Fixture, provider: &str, script: &str) -> Command {
    let mut cmd = command(f, provider, "exec");
    cmd.args(["--git-identity", "--", "/bin/sh", "-c", script]);
    cmd
}

#[test]
fn local_snapshot_sets_nested_author_and_committer_and_preserves_stdio() -> Result<()> {
    nested_repository("local")
}

#[test]
fn remote_snapshot_sets_nested_author_and_committer_and_preserves_stdio() -> Result<()> {
    nested_repository("remote")
}

fn nested_repository(provider: &str) -> Result<()> {
    let f = running()?;
    fs::write(
        f.0.join("client/included"),
        "[user]\n name = Session Name\n",
    )?;
    let nested = f.0.join("container/repo/nested");
    fs::create_dir(&nested)?;
    fixture_git(&nested, &["init", "-q"])?;
    fixture_git(&nested, &["config", "user.name", "Nested Name"])?;
    fixture_git(&nested, &["config", "user.email", "nested@example.invalid"])?;
    let mut child = exec(&f, provider, r#"set -eu
cd nested
for ident in GIT_AUTHOR_IDENT GIT_COMMITTER_IDENT; do
    case "$(git var "$ident")" in "Session Name <identity-sentinel@example.invalid> "*) ;; *) exit 82 ;; esac
done
read -r line && test "$line" = input && exit 37"#)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    child
        .stdin
        .take()
        .context("missing session stdin")?
        .write_all(b"input\n")?;
    let result = child.wait_with_output()?;
    clean(&result)?;
    assert_eq!(
        result.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[test]
fn client_isolated_from_launch_repositories_and_explicit_global_is_honored() -> Result<()> {
    let f = running()?;
    let client = f.0.join("client");
    fs::write(client.join("conditional"), "[user]\n name = conditional\n")?;
    fs::write(
        client.join(".gitconfig"),
        format!(
            "[include]\n path = included\n[includeIf \"gitdir:{}/\"]\n path = conditional\n",
            client.join("repo/.git").display()
        ),
    )?;
    fixture_git(&client.join("repo"), &["config", "user.name", "local"])?;
    for cwd in [client.join("repo"), f.0.join("container/repo")] {
        success(
            &exec(&f, "remote", MATCH_CLIENT)
                .current_dir(cwd)
                .env("GIT_DIR", client.join("repo/.git"))
                .output()?,
        )?;
    }
    // One explicit file excludes both default files. Repository-only client
    // email is absent and therefore does not consume an index.
    fs::write(
        client.join("explicit"),
        "[include]\n path = explicit-values\n",
    )?;
    fs::write(client.join("explicit-values"), "[user]\n name = explicit\n")?;
    for default in [".gitconfig", "xdg/git/config"] {
        fs::write(client.join(default), "[broken\n")?;
    }
    success(&exec(&f, "remote", r#"test "$GIT_CONFIG_COUNT" = 1 && test "$GIT_CONFIG_KEY_0" = user.name && test "$GIT_CONFIG_VALUE_0" = explicit"#)
        .env("GIT_CONFIG_GLOBAL", client.join("explicit")).output()?)?;
    fs::write(client.join("explicit"), "")?;
    fs::write(f.0.join("probe-response"), "exit 99\n")?;
    success(
        &exec(&f, "remote", r#"test -z "${GIT_CONFIG_COUNT+x}""#)
            .env("GIT_CONFIG_GLOBAL", client.join("explicit"))
            .output()?,
    )?;
    Ok(())
}

#[test]
fn invalid_client_prevents_any_provider_contact_even_before_start() -> Result<()> {
    let f = fixture()?;
    let client = f.0.join("client");
    for (global, reason) in [
        ("repo", "directory"),
        ("bad", "user.email"),
        ("syntax", "global Git configuration"),
    ] {
        fs::write(
            client.join("bad"),
            format!("[user]\n email = \"{EMAIL}\\nsecret\"\n"),
        )?;
        fs::write(client.join("syntax"), "[broken\n")?;
        for provider in ["local", "remote"] {
            let result = command(&f, provider, "ssh")
                .args(["--start", "--git-identity"])
                .env("GIT_CONFIG_GLOBAL", client.join(global))
                .output()?;
            clean(&result)?;
            let error = String::from_utf8(result.stderr)?;
            assert!(
                !result.status.success()
                    && error.contains(reason)
                    && error.contains("omit --git-identity"),
                "{error}"
            );
            assert!(error.contains(provider) && error.contains("demo"));
            assert!(!f.0.join("contact").exists());
        }
    }
    Ok(())
}

#[test]
fn observes_effective_git_scopes_empty_keys_and_trace_redirection() -> Result<()> {
    let f = running()?;
    let home = f.0.join("container");
    for file in [
        "system",
        "included",
        "xdg/git/config",
        ".gitconfig",
        "repo/.git/config",
        "repo/.git/config.worktree",
    ] {
        let path = home.join(file);
        let original = fs::read(&path)?;
        fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(b"[user]\n name =\n")?;
        success(&exec(&f,"remote",r#"test "$GIT_CONFIG_COUNT" = 1 && test "$GIT_CONFIG_KEY_0" = user.email && test -z "$(git config --get user.name)""#).output()?)?;
        fs::write(path, original)?;
    }
    let trace = home.join("included");
    let before = fs::read(&trace)?;
    fs::write(
        f.0.join("image-env"),
        format!(
            "GIT_CONFIG={}\nGIT_TRACE={}\nGIT_TRACE2_EVENT={}\n",
            f.0.join("client/included").display(),
            trace.display(),
            trace.display()
        ),
    )?;
    success(
        &exec(
            &f,
            "remote",
            r#"test "$GIT_CONFIG_COUNT" = 2 && test -n "$GIT_TRACE" && test -n "$GIT_CONFIG""#,
        )
        .output()?,
    )?;
    assert_eq!(before, fs::read(trace)?);
    Ok(())
}

fn refused(output: &Output, reason: &str) -> Result<()> {
    clean(output)?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && diagnostic.contains(reason)
            && diagnostic.contains("demo")
            && diagnostic.contains("omit --git-identity"),
        "{diagnostic}"
    );
    Ok(())
}

#[test]
fn refuses_stack_collisions_only_if_injection_is_needed() -> Result<()> {
    let f = running()?;
    for variable in [
        "GIT_CONFIG_COUNT=0",
        "GIT_CONFIG_KEY_orphan=value",
        "GIT_CONFIG_VALUE_8=",
        "GIT_CONFIG_PARAMETERS=",
    ] {
        fs::write(f.0.join("image-env"), format!("{variable}\n"))?;
        refused(
            &exec(&f, "local", "touch ran").output()?,
            "configuration environment conflicts",
        )?;
    }
    fs::write(
        f.0.join("image-env"),
        "GIT_CONFIG_COUNT=2\nGIT_CONFIG_KEY_0=user.name\nGIT_CONFIG_VALUE_0=existing\nGIT_CONFIG_KEY_1=user.email\nGIT_CONFIG_VALUE_1=present\n",
    )?;
    success(
        &exec(
            &f,
            "remote",
            r#"test "$GIT_CONFIG_VALUE_0" = existing && test "$GIT_CONFIG_VALUE_1" = present"#,
        )
        .output()?,
    )?;
    fs::write(f.0.join("image-env"), "")?;
    let config = f.0.join("project/.devcontainer.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    json.as_object_mut().context("workspace config")?.insert(
        "remoteEnv".into(),
        serde_json::json!({"GIT_CONFIG_VALUE_7":null}),
    );
    fs::write(config, serde_json::to_vec(&json)?)?;
    refused(
        &exec(&f, "remote", "touch ran").output()?,
        "set user.name and user.email",
    )?;
    assert!(!f.0.join("container/repo/ran").exists());
    Ok(())
}

#[test]
fn container_read_failure_with_a_git_stack_stops_the_command() -> Result<()> {
    let f = running()?;
    fs::write(f.0.join("image-env"), "GIT_CONFIG_COUNT=0\n")?;
    fs::write(
        f.0.join("container/included"),
        format!("[user]\n name = configured\n email = {EMAIL}\n[broken {EMAIL}\n"),
    )?;
    let result = exec(&f, "remote", "touch ran").output()?;
    refused(&result, "cannot read container Git configuration")?;
    assert!(
        String::from_utf8(result.stderr)?.contains("existing Git configuration environment stack")
    );
    assert!(!f.0.join("container/repo/ran").exists());
    Ok(())
}

#[test]
fn probe_failures_abort_before_user_command_without_diagnostics() -> Result<()> {
    let f = running()?;
    fs::write(f.0.join("container/included"), format!("[broken {EMAIL}\n"))?;
    refused(
        &exec(&f, "remote", "touch ran").output()?,
        "cannot read container Git configuration",
    )?;
    fs::write(f.0.join("container/included"), "")?;
    for (response, reason) in [
        ("exit 255", "disconnected"),
        ("echo extra", "invalid probe output"),
        (
            "i=0; while [ $i -lt 30 ]; do echo identity-sentinel@example.invalid; i=$((i+1)); done",
            "invalid probe output",
        ),
        ("exit 124", "timed out"),
    ] {
        fs::write(f.0.join("probe-response"), response)?;
        refused(&exec(&f, "remote", "touch ran").output()?, reason)?;
    }
    fs::remove_file(f.0.join("probe-response"))?;
    let bin = f.0.join("commands");
    fs::create_dir(&bin)?;
    // Keep a minimal in-container PATH that runs the real script without git.
    let path = super::provider_fixture::path(&f);
    for tool in ["awk", "cat", "env", "tr", "sed", "wc", "timeout", "setsid"] {
        let src = std::env::split_paths(&path)
            .map(|d| d.join(tool))
            .find(|p| p.is_file())
            .context("fixture utility missing")?;
        std::os::unix::fs::symlink(src, bin.join(tool))?;
    }
    fs::write(f.0.join("image-env"), format!("PATH={}\n", bin.display()))?;
    refused(&exec(&f, "local", "touch ran").output()?, "git is missing")?;
    script(&bin.join("git"), "#!/bin/sh\nexit 1\n")?;
    refused(
        &exec(&f, "local", "touch ran").output()?,
        "does not support",
    )?;
    script(
        &bin.join("git"),
        "#!/bin/sh\necho $$ > \"$FIXTURE_ROOT/git-pid\"\nexec /bin/sleep 45\n",
    )?;
    for busybox in [false, true] {
        if busybox {
            let busybox = Path::new("/bin/busybox");
            if !busybox.is_file() {
                continue;
            }
            for applet in ["timeout", "setsid"] {
                fs::remove_file(bin.join(applet))?;
                std::os::unix::fs::symlink(busybox, bin.join(applet))?;
            }
        }
        refused(&exec(&f, "local", "touch ran").output()?, "timed out")?;
        let pid = fs::read_to_string(f.0.join("git-pid"))?;
        let ps = Command::new("ps")
            .args(["-p", pid.trim(), "-o", "stat="])
            .output()?;
        ensure!(ps.status.success() || ps.status.code() == Some(1));
        let state = String::from_utf8(ps.stdout)?;
        ensure!(
            state.trim().is_empty() || state.trim().starts_with('Z'),
            "Git child survived deadline: {state}"
        );
        fs::remove_file(f.0.join("git-pid"))?;
    }
    assert!(!f.0.join("container/repo/ran").exists());
    Ok(())
}

#[test]
fn identity_reads_do_not_open_file_configured_git_trace_targets() -> Result<()> {
    let f = running()?;
    let original = b"[gpg]\n format = ssh\n";
    let mut changed = Vec::new();
    for scope in ["client", "container"] {
        let trace = f.0.join(scope).join("signing.config");
        fs::write(&trace, original)?;
        let config = f.0.join(scope).join(".gitconfig");
        let before = fs::read(&config)?;
        fs::OpenOptions::new()
            .append(true)
            .open(&config)?
            .write_all(
                format!(
                    "[trace2]\n eventTarget = {0}\n normalTarget = {0}\n perfTarget = {0}\n",
                    trace.display()
                )
                .as_bytes(),
            )?;
        success(&exec(&f, "remote", "true").output()?)?;
        if fs::read(&trace)? != original {
            changed.push(scope);
        }
        fs::write(config, before)?;
    }
    ensure!(
        changed.is_empty(),
        "Git wrote to a file-configured trace destination during the {changed:?} identity reads"
    );
    Ok(())
}

#[test]
fn disabled_sessions_skip_both_reads_and_client_git_uses_only_absolute_search_paths() -> Result<()>
{
    let f = running()?;
    script(
        &f.0.join("client/repo/git"),
        "#!/bin/sh\ntouch \"$FIXTURE_ROOT/relative-git\"\nexit 1\n",
    )?;
    let repo = f.0.join("client/repo");
    fixture_git(&repo, &["config", "user.name", "Checkout Name"])?;
    fixture_git(&repo, &["config", "user.email", "checkout@example.invalid"])?;
    let fake = f.0.join("git");
    script(
        &fake,
        r#"#!/bin/sh
if [ "$HOME" = "$FIXTURE_ROOT/client" ]; then
    [ "$(pwd -P)" = / ] && [ "$GIT_CEILING_DIRECTORIES" = / ] || exit 2
fi
exec /usr/bin/git "$@"
"#,
    )?;
    let search = format!("..:.:{}", super::provider_fixture::path(&f));
    success(
        &exec(&f, "remote", MATCH_CLIENT)
            .env("PATH", search)
            .env("XDG_RUNTIME_DIR", f.0.join("client/repo"))
            .output()?,
    )?;
    assert!(!f.0.join("relative-git").exists());

    script(
        &fake,
        "#!/bin/sh\necho read >> \"$FIXTURE_ROOT/git-reads\"\nexit 2\n",
    )?;
    fs::write(f.0.join("probe-response"), "exit 99")?;
    for provider in ["local", "remote"] {
        success(
            &command(&f, provider, "exec")
                .args(["--", "true"])
                .output()?,
        )?;
    }
    assert!(!f.0.join("git-reads").exists());
    Ok(())
}

#[test]
fn client_trace_and_config_overrides_never_reach_client_git() -> Result<()> {
    let f = running()?;
    let file = f.0.join("client/included");
    let before = fs::read(&file)?;
    // The command merely checks that both client values were selected. It
    // does not itself invoke Git with the deliberately hostile environment.
    let mut cmd = exec(
        &f,
        "remote",
        r#"test "$GIT_CONFIG_KEY_0" = user.name && test "$GIT_CONFIG_KEY_1" = user.email"#,
    );
    // Model an SSH boundary that leaves client-only variables on the client.
    let ssh = f.0.join("ssh");
    script(&ssh, &fs::read_to_string(&ssh)?.patch("unset GIT_CONFIG_GLOBAL", "unset GIT_CONFIG_GLOBAL GIT_CONFIG GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0 GIT_TRACE GIT_TRACE2_EVENT GIT_WORK_TREE"))?;
    success(
        &cmd.env("GIT_CONFIG", &file)
            .env("GIT_TRACE", &file)
            .env("GIT_TRACE2_EVENT", &file)
            .env("GIT_CONFIG_PARAMETERS", "malformed")
            .env("GIT_CONFIG_COUNT", "invalid")
            .env("GIT_CONFIG_KEY_0", "user.name")
            .env("GIT_CONFIG_VALUE_0", "unexpected")
            .env("GIT_WORK_TREE", f.0.join("provider/repo"))
            .output()?,
    )?;
    assert!(fs::read(file)? == before);
    Ok(())
}

#[test]
fn client_timeout_aborts_before_provider_contact() -> Result<()> {
    let f = running()?;
    script(&f.0.join("git"), "#!/bin/sh\nexec sleep 10\n")?;
    let result = command(&f, "remote", "ssh")
        .args(["--git-identity", "--start"])
        .output()?;
    refused(&result, "client Git identity read timed out")?;
    assert!(!f.0.join("contact").exists());
    Ok(())
}

#[test]
fn probe_uses_the_final_environment_delivery_without_the_client_identity() -> Result<()> {
    let f = running()?;
    // Save the probe's arguments before the final exec overwrites the record.
    fs::write(
        f.0.join("probe-response"),
        r#"set -eu
test -z "${GIT_CONFIG_COUNT+x}${GIT_CONFIG_VALUE_0+x}${GIT_CONFIG_VALUE_1+x}"
if [ -t 0 ] || IFS= read -r line; then exit 1; fi
test "$SESSION_LITERAL" = "$(cat "$FIXTURE_ROOT/literal")"
cp "$FIXTURE_ROOT/exec-args" "$FIXTURE_ROOT/probe-args"
printf 'SSHPOD_GIT_BEGIN\n00000\n00\nsupported\nSSHPOD_GIT_END\n'
"#,
    )?;
    let literal = "  # a ' \" ` $ , = 雪  ";
    fs::write(f.0.join("literal"), literal)?;
    for provider in ["local", "remote"] {
        let mut child = command(&f, provider, "exec")
            .args([
                "--git-identity",
                "--env",
                &format!("SESSION_LITERAL={literal}"),
                "--",
                "/bin/sh",
                "-c",
                r#"IFS= read -r line && printf '%s\n' "$line""#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing session stdin")?
            .write_all(b"session input\n")?;
        let result = child.wait_with_output()?;
        success(&result)?;
        assert_eq!(result.stdout, b"session input\n");
        let args = fs::read_to_string(f.0.join("probe-args"))?;
        assert!(!args.lines().any(|a| a == "-i" || a == "-it"));
        assert_eq!(args.contains(literal), provider == "remote");
        assert_eq!(args.contains("--env-file\n"), provider == "local");
        assert!(!args.contains(NAME) && !args.contains(EMAIL));
    }
    Ok(())
}
