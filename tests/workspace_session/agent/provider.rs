use super::{Fixture, fake_agent, fixture, script};
use crate::Patch as _;
use anyhow::{Context, Result, ensure};
use std::fs;

pub(super) fn remote_fixture() -> Result<Fixture> {
    let f = fixture()?;
    remote_transport(&f)?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            r#""sshpod.provider":"local""#,
            r#""sshpod.provider":"remote""#,
        ),
    )?;
    Ok(f)
}

fn remote_transport(f: &Fixture) -> Result<()> {
    f.configure_linux_ssh()?;
    let ssh = f.0.join("ssh");
    // Execute the transported shell argv, substituting only the provider's
    // runtime root. Never require access to the test runner's /run/user.
    // A lease records its argv. OpenSSH would create the remote listener;
    // a bound socket models it, and LEASE_DONE receives the lease's status
    // once its script exits.
    script(&ssh, &fs::read_to_string(&ssh)?.patch(
        "while [ \"$1\" = -o ]; do shift 2; done",
        r#"argv=$(printf '%s\n' "$@")
while [ "$1" = -o ]; do shift 2; done
if [ "$1" = -T ] && [ "$2" = -R ]; then
    printf '%s\n' "$argv" > "$HOME/lease-argv"
    [ "$4" = -i ] && [ "$5" = 'identity file' ] && [ "$6" = -o ] && [ "$7" = ConnectTimeout=5 ] && [ "$8" = -a ] && [ "$9" = -- ] && [ "${10}" = my-alias ] || exit 98
    printf 'lease\tstage\n' >&2
    if [ "${LEASE_PYTHON:-}" = no ]; then PATH="$HOME/without-python" exec /bin/sh -c "${11}"; fi
    python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "${3%%:*}"
    /bin/sh -c "${11}"
    status=$?
    [ -z "${LEASE_DONE:-}" ] || printf '%s\n' "$status" > "$LEASE_DONE"
    exit "$status"
fi"#)
    .patch(
        r#"exec /bin/sh -c "$6""#,
        r#"case "$6" in *' sshpod-agent-generation '*)
    exec /bin/sh -c "\"\$HOME/generation-shell\" ${6#/bin/sh }";;
esac
exec /bin/sh -c "$6""#))?;
    fs::create_dir(f.0.join("without-python"))?;
    std::os::unix::fs::symlink("/bin/rm", f.0.join("without-python/rm"))?;
    script(
        &f.0.join("generation-shell"),
        r#"#!/bin/sh
set -eu
[ "$#" = 6 ] && [ "$1" = -c ] && [ "$3" = sshpod-agent-generation ]
printf '%s %s\n' "$4" "$5" >> "$HOME/generation-argv"
body=$(printf '%s' "$2" | sed 's|^root=/run/user/\$uid$|root=$HOME|')
umask 077
if [ "${NO_PYTHON:-}" = yes ]; then
    for tool in id stat mkdir chmod; do
        ln -sf "$(command -v "$tool")" "$HOME/without-python/$tool"
    done
    PATH="$HOME/without-python"
fi
exec /bin/sh -c "$body" "$3" "$4" "${TEST_GENERATION:-$5}" "$6"
"#,
    )?;
    if cfg!(target_os = "macos") {
        script(
            &f.0.join("stat"),
            "#!/bin/sh\n[ \"$1 $2 $3\" = '-c %u:%a --' ] || exit 98\nexec /usr/bin/stat -f '%u:%Lp' \"$4\"\n",
        )?;
    }
    Ok(())
}

#[test]
fn missing_provider_python_stops_before_hooks_and_session() -> Result<()> {
    let f = remote_fixture()?;
    let runtime = f.0.canonicalize()?;
    let start = || {
        let mut cmd = f.command("remote");
        cmd.env("XDG_RUNTIME_DIR", &runtime)
            .env("SSH_AUTH_SOCK", runtime.join("client.sock"))
            .args([
                "ssh",
                "demo",
                "--provider",
                "remote",
                "--start",
                "--forward-agent",
            ]);
        cmd
    };
    let out = start().env("NO_PYTHON", "yes").output()?;
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr)?;
    assert!(
        error.contains("Python 3 (python3) on the provider"),
        "{error}"
    );
    assert!(!runtime.join("hook-args").exists());
    let worker = fake_agent(&f, 1)?;
    let out = start().env("LEASE_PYTHON", "no").output()?;
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr)?;
    assert!(
        error.contains("cannot establish provider lease")
            && error.contains("Python 3 (python3) on the provider"),
        "{error}"
    );
    assert!(error.contains(r"lease\tstage\n"), "{error}");
    assert!(!runtime.join("hook-args").exists());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
    let name = fs::read_to_string(runtime.join("generation"))?;
    let gen_dir = runtime.join("sshpod-agent").join(&name);
    assert!(gen_dir.is_dir());
    for invalid in ["abc", "0123456789abcdeG", "../00000000000000"] {
        let out = f
            .command("remote")
            .env("TEST_GENERATION", invalid)
            .args(["delete", "demo", "--provider", "remote"])
            .output()?;
        assert!(!out.status.success());
        assert!(gen_dir.exists());
    }
    fs::write(gen_dir.join(".unexpected"), "remove")?;
    let out = f
        .command("remote")
        .args(["delete", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!gen_dir.exists());
    let argv = fs::read_to_string(runtime.join("generation-argv"))?;
    for action in ["runtime", "create", "prepare", "remove"] {
        argv.lines()
            .find(|line| *line == format!("{action} {name}"))
            .with_context(|| format!("missing {action}: {argv}"))?;
    }
    Ok(())
}

fn forward_by_default(f: &Fixture) -> Result<()> {
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)?.patch("type: ssh", "type: ssh\n    forwardAgent: true"),
    )?;
    Ok(())
}

/// The lease pins the socket inode through `O_PATH` and `/proc/self/fd`, which
/// only a Linux provider offers; the test runs the provider script locally.
#[cfg(target_os = "linux")]
#[test]
fn ssh_lease_publishes_a_shared_socket_and_unlinks_it_on_exit() -> Result<()> {
    use std::{path::Path, process::Command, sync::mpsc, thread, time::Duration};
    let f = remote_fixture()?;
    forward_by_default(&f)?;
    let runtime = f.0.canonicalize()?;
    let up = f
        .command("remote")
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            "printf '%s\\n' \"$@\" > hook-args",
            r#"printf '%s\n' "$@" > hook-args
    for arg do
        case "$arg" in SSH_AUTH_SOCK=/run/sshpod-agent/*.sock)
            python3 -c 'import os, sys; print(oct(os.lstat(sys.argv[1]).st_mode & 0o7777))' "$(cat source)/${arg##*/}" > socket-mode;;
        esac
    done"#,
        ),
    )?;
    // The lease reports its exit through a FIFO: a deterministic signal
    // that its EXIT trap has run.
    let done = runtime.join("lease-done");
    ensure!(Command::new("mkfifo").arg(&done).status()?.success());
    let (sender, receiver) = mpsc::channel();
    let fifo = done.clone();
    thread::spawn(move || sender.send(fs::read_to_string(fifo)));
    let worker = fake_agent(&f, 1)?;
    let out = f
        .command("remote")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("SSH_AUTH_SOCK", runtime.join("client.sock"))
        .env("LEASE_DONE", &done)
        .args([
            "exec",
            "demo",
            "--provider",
            "remote",
            "--forward-agent",
            "--",
            "true",
        ])
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
    assert_eq!(receiver.recv_timeout(Duration::from_secs(20))??.trim(), "0");
    // The script reached `ready` only after making the socket shared.
    assert_eq!(
        fs::read_to_string(runtime.join("socket-mode"))?.trim(),
        "0o666"
    );
    let argv = fs::read_to_string(runtime.join("lease-argv"))?;
    let lines: Vec<_> = argv.lines().collect();
    let pinned = [
        "ControlMaster=no",
        "ControlPath=none",
        "ControlPersist=no",
        "ExitOnForwardFailure=yes",
        "ForwardAgent=no",
        "StreamLocalBindUnlink=yes",
        "StreamLocalBindMask=0111",
        "PermitLocalCommand=no",
        "RequestTTY=no",
        "BatchMode=yes",
    ]
    .into_iter()
    .flat_map(|option| ["-o", option])
    .chain(["-T", "-R"])
    .collect::<Vec<_>>();
    assert_eq!(lines.get(..pinned.len()), Some(&pinned[..]), "{argv}");
    let forward = lines.get(pinned.len()).context("missing forward")?;
    let (remote, _) = forward.split_once(':').context("forward spec")?;
    assert!(Path::new(remote).starts_with(runtime.join("sshpod-agent")));
    assert_eq!(
        lines.get(pinned.len() + 1..pinned.len() + 8),
        Some(
            &[
                "-i",
                "identity file",
                "-o",
                "ConnectTimeout=5",
                "-a",
                "--",
                "my-alias"
            ][..]
        ),
        "{argv}"
    );
    assert!(!Path::new(remote).exists(), "the EXIT trap kept {remote}");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
#[test]
fn ssh_lease_refuses_a_non_linux_provider_host_with_a_clear_message() -> Result<()> {
    let f = remote_fixture()?;
    forward_by_default(&f)?;
    let runtime = f.0.canonicalize()?;
    let up = f
        .command("remote")
        .env("XDG_RUNTIME_DIR", &runtime)
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    // The fake Podman records `hook-args` on every `podman exec`, including the one `up` ran.
    if let Err(error) = std::fs::remove_file(runtime.join("hook-args")) {
        ensure!(error.kind() == std::io::ErrorKind::NotFound, "{error}");
    }
    let worker = fake_agent(&f, 1)?;
    let out = f
        .command("remote")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("SSH_AUTH_SOCK", runtime.join("client.sock"))
        .args([
            "exec",
            "demo",
            "--provider",
            "remote",
            "--forward-agent",
            "--",
            "true",
        ])
        .output()?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr)?;
    assert!(
        error.contains("cannot establish provider lease")
            && error.contains("requires a Linux provider host")
            && !error.contains("Traceback"),
        "{error}"
    );
    assert!(!runtime.join("hook-args").exists());
    Ok(())
}

#[test]
fn ssh_rollback_restores_a_wiped_generation_through_the_provider_script() -> Result<()> {
    use std::{os::unix::fs::PermissionsExt, path::PathBuf};
    let f = Fixture::new()?;
    remote_transport(&f)?;
    forward_by_default(&f)?;
    let root = f.0.canonicalize()?;
    let podman = include_str!("../../fixtures/podman-rebuild.sh").patch(
        "[ ! -f fail-stop ] || exit 1",
        r#"[ ! -f fail-stop ] || exit 1
                if [ -f wipe-on-stop ] && case "$(cat "$container/name")" in sshpod-demo-remote.*) true;; *) false;; esac; then
                    rmdir "$(cat "$container/source")" && touch wiped
                fi"#,
    );
    script(&root.join("custom podman"), &podman)?;
    let ready = root.join("pass-hook");
    fs::write(&ready, "")?;
    fs::write(
        root.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image":"base", "onCreateCommand":["test","-f",ready]
        }))?,
    )?;
    let run = |action| {
        f.command("remote")
            .env("XDG_RUNTIME_DIR", &root)
            .env_remove("SSH_AUTH_SOCK")
            .args([action, "demo", "--provider", "remote"])
            .output()
    };
    let generation = || -> Result<(String, PathBuf)> {
        let args = fs::read_to_string(root.join("create-args"))?;
        let name = args
            .lines()
            .find_map(|arg| arg.strip_prefix("sshpod.agent-generation="))
            .context("missing label")?;
        Ok((name.to_owned(), root.join("sshpod-agent").join(name)))
    };
    let up = run("up")?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let (old_name, old) = generation()?;
    assert!(old.is_dir());
    fs::remove_file(&ready)?;
    fs::write(root.join("wipe-on-stop"), "")?;
    let failed = run("rebuild")?;
    assert!(!failed.status.success());
    assert!(root.join("wiped").exists());
    let (candidate_name, candidate) = generation()?;
    assert_ne!(candidate_name, old_name);
    assert!(!candidate.exists());
    assert_eq!(fs::metadata(&old)?.permissions().mode() & 0o777, 0o711);
    let argv = fs::read_to_string(root.join("generation-argv"))?;
    for line in [
        format!("remove {candidate_name}"),
        format!("ensure {old_name}"),
    ] {
        assert!(argv.lines().any(|seen| seen == line), "{line}: {argv}");
    }
    let config = fs::read_to_string(root.join("sshpod/config.yaml"))?;
    assert!(config.contains(&old_name) && !config.contains(&candidate_name));
    Ok(())
}

#[test]
fn restrictive_umask_and_concurrent_sockets_on_provider() -> Result<()> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketType, bind, socket};
    use std::os::unix::fs::PermissionsExt;

    let f = remote_fixture()?;
    forward_by_default(&f)?;
    let up = f
        .command("remote")
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let parent = f.0.join("sshpod-agent");
    let generation = parent.join(fs::read_to_string(f.0.join("generation"))?);
    assert_eq!(fs::metadata(&parent)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(&generation)?.permissions().mode() & 0o777,
        0o711
    );
    let fresh = generation.join("0000000000000001.sock");
    let aged = generation.join("0000000000000002.sock");
    for path in [&fresh, &aged] {
        let fd = socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
        bind(&fd, &SocketAddrUnix::new(path)?)?;
    }
    ensure!(
        std::process::Command::new("touch")
            .args(["-c", "-t", "200001010000"])
            .arg(&aged)
            .status()?
            .success()
    );
    let session = f
        .command("remote")
        .env("XDG_RUNTIME_DIR", &f.0)
        .env_remove("SSH_AUTH_SOCK")
        .args(["exec", "demo", "--provider", "remote", "--", "true"])
        .output()?;
    assert!(!session.status.success());
    assert!(String::from_utf8(session.stderr)?.contains("cannot start client relay"));
    assert!(fresh.exists());
    assert!(!aged.exists());
    Ok(())
}
