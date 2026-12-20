use super::{Fixture, script};
use crate::Patch as _;
use anyhow::{Context, Result, ensure};
use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, process::Output};

type Run<'a> = dyn Fn(&[&str]) -> io::Result<Output> + 'a;

#[path = "agent/generations.rs"]
mod generations;
#[path = "agent/policy.rs"]
mod policy;
#[path = "agent/provider.rs"]
mod provider;

fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        r#"#!/bin/sh
set -eu
case " $* " in *' sshpod-user-env-probe '*)
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0;;
esac
cd "$HOME"
. "$MAPPING_FIXTURE"
case "$1:${2:-}" in
--version:) echo version;;
image:inspect) printf '["%s",null,""]' "$CID";;
image:exists) ;;
container:exists) test -f created;;
container:inspect)
    test -f created || exit 125
    case "$4" in
        *NetworkMode*) echo inspect >> runtime-inspections
            [ "${RUNTIME_RESULT:-}" != failure ] || exit 125
            printf '{"AgentSources":["%s",null],"NetworkMode":"bridge"}' "$(cat source)";;
        *) labels='"sshpod.managed":"true","sshpod.provider":"local","sshpod.workspace":"demo"'
            for record in fingerprint:sshpod.fingerprint metadata-record:sshpod.image-metadata mapping-record:sshpod.user-mapping; do
                [ ! -f "${record%%:*}" ] || labels="$labels,\"${record#*:}\":\"$(cat "${record%%:*}")\""
            done
            # Podman projects only the labels the requested template names.
            case "$4" in *'"sshpod.agent-generation"'*)
                labels="$labels,\"sshpod.agent-generation\":\"$(cat generation)\"";;
            esac
            printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":{%s}}}]' "$CID" "$labels";;
    esac;;
create:*)
    printf '%s\n' "$@" > create-args
    for arg do
        case "$arg" in
            sshpod.agent-generation=*) printf %s "${arg#*=}" > generation;;
            sshpod.fingerprint=*) printf %s "${arg#*=}" > fingerprint;;
            sshpod.image-metadata=*) printf %s "${arg#*=}" > metadata-record;;
            sshpod.user-mapping=*) printf %s "${arg#*=}" > mapping-record;;
            type=bind,source=*,target=/run/sshpod-agent,*) src=${arg#type=bind,source=}; printf %s "${src%%,*}" > source;;
        esac
    done
    touch created
    echo "$CID";;
start:*) ;;
stop:*) touch stopped;;
exec:*)
    # Inline the private environment file so its values sit among the argv.
    count=$#
    while [ "$count" -gt 0 ]; do
        arg=$1; shift; count=$((count - 1))
        if [ "$arg" = --env-file ]; then
            file=$1; shift; count=$((count - 1))
            while IFS= read -r line; do set -- "$@" --env "$line"; done < "$file"
        else
            set -- "$@" "$arg"
        fi
    done
    printf '%s\n' "$@" > hook-args;;
rm:*) rm created;;
*) exit 96;;
esac
"#,
    )?;
    let settings = f.0.join("sshpod/config.yaml");
    fs::write(
        &settings,
        fs::read_to_string(&settings)?.patch("type: local", "type: local\n    forwardAgent: true"),
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"base","onCreateCommand":"true","remoteEnv":{"SSH_AUTH_SOCK":"/repository"}}"#,
    )?;
    Ok(f)
}

#[test]
fn restart_policy_keeps_the_agent_mount_outside_the_login_runtime() -> Result<()> {
    let f = fixture()?;
    let home = f.0.canonicalize()?;
    let runtime = home.join("login-runtime");
    fs::create_dir(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    let config = home.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?
            .patch("type: local", "type: local\n    restart: unless-stopped"),
    )?;
    let run = |action| {
        f.command("local")
            .env("XDG_RUNTIME_DIR", &runtime)
            .args([action, "demo", "--provider", "local"])
            .output()
    };
    let up = run("up")?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let source = fs::read_to_string(home.join("source"))?;
    let source = Path::new(&source);
    fs::remove_dir_all(&runtime)?;
    assert!(
        source.starts_with(home.join(".sshpod-agent")) && source.is_dir(),
        "Podman's bind source vanished with the login runtime: {source:?}"
    );
    let deleted = run("delete")?;
    ensure!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    assert!(!source.exists());
    Ok(())
}

#[test]
fn default_adds_private_generation_not_hook_access_and_failed_cleanup_keeps_binding() -> Result<()>
{
    let f = fixture()?;
    let runtime = f.0.canonicalize()?;
    let run = |args: &[&str]| {
        f.command("local")
            .env("XDG_RUNTIME_DIR", &runtime)
            .env_remove("SSH_AUTH_SOCK")
            .args(args)
            .output()
    };
    let result = run(&["up", "demo", "--provider", "local"])?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let name = fs::read_to_string(runtime.join("generation"))?;
    let gen_dir = runtime.join("sshpod-agent").join(&name);
    assert_eq!(name.len(), 16);
    for (path, mode) in [(&gen_dir, 0o711), (&runtime.join("sshpod-agent"), 0o700)] {
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, mode);
    }
    let args = fs::read_to_string(runtime.join("create-args"))?;
    assert!(args.contains(&format!("sshpod.agent-generation={name}")));
    assert!(args.contains("target=/run/sshpod-agent,bind-propagation=rprivate"));
    let args = fs::read_to_string(runtime.join("hook-args"))?;
    assert!(args.contains("env\n-u\nSSH_AUTH_SOCK\n--\n"));
    assert!(!args.contains("/repository"));
    let status = run(&["status", "demo", "--provider", "local", "--output", "json"])?;
    let status: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(
        status.get("agent_mount"),
        Some(&serde_json::Value::Bool(true))
    );
    let config = runtime.join("sshpod/config.yaml");
    let binding = fs::read(&config)?;
    let explicit = run(&["up", "demo", "--provider", "local", "--forward-agent"])?;
    ensure!(
        explicit.status.success(),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );
    let conflict = run(&[
        "exec",
        "demo",
        "--provider",
        "local",
        "--env",
        "SSH_AUTH_SOCK=/user",
        "--",
        "true",
    ])?;
    assert!(String::from_utf8(conflict.stderr)?.contains("conflicts with agent forwarding"));
    let off = run(&[
        "exec",
        "demo",
        "--provider",
        "local",
        "--no-forward-agent",
        "--env",
        "SSH_AUTH_SOCK=/user",
        "--",
        "true",
    ])?;
    ensure!(off.status.success());
    assert!(
        fs::read_to_string(runtime.join("hook-args"))?
            .lines()
            .any(|line| line == "SSH_AUTH_SOCK=/user")
    );
    delete_keeps_binding_until_cleanup_is_verified(&run, &runtime, &name, &binding)
}

/// Delete refuses, and keeps the saved binding, until it can remove exactly
/// the recorded generation directory.
fn delete_keeps_binding_until_cleanup_is_verified(
    run: &Run<'_>,
    runtime: &Path,
    name: &str,
    binding: &[u8],
) -> Result<()> {
    let gen_dir = runtime.join("sshpod-agent").join(name);
    let config = runtime.join("sshpod/config.yaml");
    fs::create_dir(gen_dir.join("nested\nentry"))?;
    let failed = run(&["delete", "demo", "--provider", "local"])?;
    assert!(!failed.status.success());
    assert!(String::from_utf8(failed.stderr)?.contains(r"nested\nentry"));
    assert!(runtime.join("stopped").exists());
    assert_eq!(fs::read(&config)?, binding);
    assert!(runtime.join("created").exists());
    fs::remove_dir(gen_dir.join("nested\nentry"))?;
    fs::write(gen_dir.join(".unexpected"), "remove")?;
    std::os::unix::fs::symlink(runtime, gen_dir.join("external"))?;
    // The observed source is not cleanup authority. Without a matching
    // record, neither that path nor the saved binding may be removed.
    fs::write(
        runtime.join("source"),
        runtime.to_str().context("fixture path")?,
    )?;
    fs::write(runtime.join("generation"), "0000000000000000")?;
    let unknown = run(&["delete", "demo", "--provider", "local"])?;
    assert!(!unknown.status.success());
    let error = String::from_utf8(unknown.stderr)?;
    assert!(
        error.contains("Retry when the provider is reachable") && error.contains("manual cleanup")
    );
    assert_eq!(fs::read(&config)?, binding);
    assert!(gen_dir.exists());
    // A recorded generation mounted from another directory is not removed.
    fs::write(runtime.join("generation"), name)?;
    let moved = run(&["delete", "demo", "--provider", "local"])?;
    assert!(!moved.status.success());
    let error = String::from_utf8(moved.stderr)?;
    assert!(
        error.contains("but sshpod recorded") && error.contains("preserving workspace binding"),
        "{error}"
    );
    assert_eq!(fs::read(&config)?, binding);
    assert!(gen_dir.exists());
    fs::write(
        runtime.join("source"),
        gen_dir.to_str().context("fixture path")?,
    )?;
    let removed = run(&["delete", "demo", "--provider", "local"])?;
    ensure!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(!gen_dir.exists());
    assert_ne!(fs::read(&config)?, binding);
    Ok(())
}

#[test]
fn missing_mount_warns_for_default_but_refuses_explicit_requests() -> Result<()> {
    let f = Fixture::new()?;
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?.patch("type: local", "type: local\n    forwardAgent: true"),
    )?;
    let invoke = |flags: &[&str]| -> Result<_> {
        Ok(f.command("local")
            .args(["exec", "demo", "--provider", "local"])
            .args(flags)
            .args(["--", "true"])
            .output()?)
    };
    let default = invoke(&[])?;
    assert!(default.status.success());
    assert_eq!(
        String::from_utf8(default.stderr)?
            .matches("rebuild --forward-agent")
            .count(),
        1
    );
    let explicit = invoke(&["--forward-agent"])?;
    assert!(!explicit.status.success());
    assert!(String::from_utf8(explicit.stderr)?.contains("rebuild --forward-agent"));
    for explicit in [false, true] {
        let mut up = f.command("local");
        up.args(["up", "demo", "--provider", "local"]);
        if explicit {
            up.arg("--forward-agent");
        }
        let output = up.env_remove("SSH_AUTH_SOCK").output()?;
        let diagnostic = String::from_utf8(output.stderr)?;
        assert_eq!(output.status.success(), !explicit, "{diagnostic}");
        assert_eq!(
            diagnostic.matches("rebuild --forward-agent").count(),
            1,
            "{diagnostic}"
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("relay-executions")).context("session ran")?,
        "exec\n"
    );
    Ok(())
}

pub(crate) fn fake_agent(
    f: &Fixture,
    probes: usize,
) -> Result<std::thread::JoinHandle<Result<()>>> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        thread,
        time::{Duration, Instant},
    };
    let runtime = f.0.canonicalize()?;
    let upstream = runtime.join("client.sock");
    let listener = UnixListener::bind(&upstream)?;
    Ok(thread::spawn(move || -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        for _ in 0..probes {
            // Wait for a pending connection, so a missing probe fails within
            // the bound instead of blocking the test forever.
            let remaining = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))?;
            let mut ready = [PollFd::new(&listener, PollFlags::IN)];
            ensure!(
                poll(&mut ready, Some(&remaining))? == 1,
                "the agent was not probed in time"
            );
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = [0; 5];
            stream.read_exact(&mut request)?;
            ensure!(request == [0, 0, 0, 1, 11]);
            stream.write_all(&[0, 0, 0, 5, 12, 0, 0, 0, 0])?;
        }
        Ok(())
    }))
}

#[test]
fn ssh_start_only_grants_pending_and_attach_hooks_an_explicit_lease() -> Result<()> {
    for explicit in [false, true] {
        let f = fixture()?;
        let runtime = f.0.canonicalize()?;
        let worker = fake_agent(&f, if explicit { 2 } else { 1 })?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"base","onCreateCommand":"startup","postAttachCommand":"ls /run/sshpod-agent > attach","remoteEnv":{"SSH_AUTH_SOCK":"/repository"}}"#,
        )?;
        let podman = f.0.join("custom podman");
        script(&podman, &fs::read_to_string(&podman)?.patch(
            "printf '%s\\n' \"$@\" > hook-args",
            r#"case "$*" in *" startup") stage=startup;; *" attach") stage=attach;; *) stage=session;; esac
            ls "$(cat source)" > "$stage-entries"
            printf '%s\n' "$@" > "$stage-args""#))?;
        let mut cmd = f.command("local");
        cmd.env("XDG_RUNTIME_DIR", &runtime)
            .env("SSH_AUTH_SOCK", runtime.join("client.sock"))
            .args(["ssh", "demo", "--provider", "local", "--start"]);
        if explicit {
            cmd.arg("--forward-agent");
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        for stage in ["startup", "attach", "session"] {
            let args = fs::read_to_string(runtime.join(format!("{stage}-args")))?;
            let grant = explicit || stage == "session";
            let entries = fs::read_to_string(runtime.join(format!("{stage}-entries")))?;
            assert_eq!(entries.is_empty(), !grant, "{stage}: {entries}");
            assert_eq!(
                args.contains("SSH_AUTH_SOCK=/run/sshpod-agent/"),
                grant,
                "{args}"
            );
            assert_eq!(
                args.contains("env\n-u\nSSH_AUTH_SOCK\n--\n"),
                !grant,
                "{args}"
            );
        }
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
    }
    Ok(())
}

#[test]
fn default_sessions_require_a_responsive_client_before_exec() -> Result<()> {
    let f = fixture()?;
    let runtime = f.0.canonicalize()?;
    let mut cmd = f.command("local");
    let up = cmd
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let execution = runtime.join("hook-args");
    fs::remove_file(&execution)?;
    let dead = runtime.join("dead.sock");
    drop(std::os::unix::net::UnixListener::bind(&dead)?);
    for action in ["ssh", "exec"] {
        for socket in [None, Some(&dead)] {
            let mut cmd = f.command("local");
            cmd.env("XDG_RUNTIME_DIR", &runtime)
                .env_remove("SSH_AUTH_SOCK")
                .args([action, "demo", "--provider", "local"]);
            if action == "exec" {
                cmd.args(["--", "true"]);
            }
            if let Some(path) = socket {
                cmd.env("SSH_AUTH_SOCK", path);
            }
            let out = cmd.output()?;
            assert!(!out.status.success());
            assert!(String::from_utf8(out.stderr)?.contains("responsive SSH agent"));
            assert!(!execution.exists());
        }
    }
    Ok(())
}

#[test]
fn explicit_hooks_and_foreground_client_hold_distinct_leases_until_exit() -> Result<()> {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let f = fixture()?;
    let runtime = f.0.canonicalize()?;
    let upstream = runtime.join("client.sock");
    let worker = fake_agent(&f, 2)?;
    let fake = f.0.join("custom podman");
    let text = fs::read_to_string(&fake)?.patch(
        "printf '%s\\n' \"$@\" > hook-args",
        r#"
        for arg do
            case "$arg" in SSH_AUTH_SOCK=/run/sshpod-agent/*.sock)
                file="$(cat source)/${arg##*/}"
                test -S "$file" || exit 97
                echo "$file" >> endpoints
                [ "$2" != -i ] || exit 23
                exit 0;;
            esac
        done
        exit 98"#,
    );
    script(&fake, &text)?;
    let run = |args: &[&str]| {
        f.command("local")
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("SSH_AUTH_SOCK", &upstream)
            .args(args)
            .output()
    };
    let hooks = run(&["up", "demo", "--provider", "local", "--forward-agent"])?;
    ensure!(
        hooks.status.success(),
        "{}",
        String::from_utf8_lossy(&hooks.stderr)
    );
    let session = run(&["exec", "demo", "--provider", "local", "--", "true"])?;
    assert_eq!(
        session.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&session.stderr)
    );
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fake upstream failed"))??;
    let endpoints = fs::read_to_string(f.0.join("endpoints"))?;
    let (first, second) = endpoints
        .trim_end()
        .split_once('\n')
        .context("missing session endpoint")?;
    assert_ne!(first, second);
    // Each relay unlinks its endpoint after sshpod and the session have
    // exited, from a process that shares no descriptor with this test, so no
    // signal marks the unlink. Poll with a bound instead.
    let deadline = Instant::now() + Duration::from_secs(2);
    for path in [first, second].map(std::path::Path::new) {
        while path.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!path.exists());
    }
    Ok(())
}
