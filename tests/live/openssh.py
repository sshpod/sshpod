"""Opt-in Linux integration test. Pass the path to a locally built sshpod binary."""

import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import pwd
import platform
import pty
import select
import shlex
import shutil
import socket
import subprocess as sp
import sys
import tempfile
import termios
import time
import uuid

from containers import workspace_containers


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextlib.contextmanager
def server(args, listen):
    with sp.Popen(args, stdin=sp.DEVNULL, stdout=sp.DEVNULL, stderr=sp.PIPE) as proc:
        try:
            for _ in range(100):
                if proc.poll() is not None:
                    raise RuntimeError(proc.stderr.read().decode())
                try:
                    with socket.create_connection(("127.0.0.1", listen), timeout=0.1):
                        break
                except OSError:
                    time.sleep(0.05)
            else:
                raise TimeoutError("fixture server did not start")
            yield
        finally:
            proc.terminate()
            proc.wait(timeout=10)
            if sys.exc_info()[0] is not None:
                print(proc.stderr.read().decode(), file=sys.stderr)


@contextlib.contextmanager
def terminal(args, cwd, env):
    master, slave = pty.openpty()
    try:
        try:
            termios.tcsetwinsize(slave, (24, 80))
            child = sp.Popen(args, cwd=cwd, env=env, stdin=slave, stdout=slave, stderr=sp.PIPE)
        finally:
            os.close(slave)
        with child:
            try:
                yield master, child
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(master)


def expect_terminal(master, marker):
    data = b""
    deadline = time.monotonic() + 20
    while marker not in data:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
            raise TimeoutError(data)
        try:
            data += os.read(master, 4096)
        except OSError as error:
            raise RuntimeError(f"Terminal closed before {marker!r}: {data!r}") from error


def tty_shell(args, cwd, env):
    with terminal(args, cwd, env) as (master, child):
        # Stderr is redirected locally. The command's stdin/stdout must still
        # be terminals, and the remote PTY must handle control characters.
        os.write(master, b'test -t 0 && test -t 1 && printf "tty-%s\\n" ready\n')
        expect_terminal(master, b"tty-ready")
        os.write(master, b'printf "wait-%s\\n" started; sleep 30\n')
        expect_terminal(master, b"wait-started")
        os.write(master, b"\x03")
        os.write(master, b"exit 23\n")
        assert child.wait(timeout=10) == 23


def disconnect_client(args, cwd, env):
    with terminal(args, cwd, env) as (master, _):
        os.write(master, b'printf "checkout-%s\\n" saved > reconnect-marker; printf "client-%s\\n" ready\n')
        expect_terminal(master, b"client-ready")
        # The fixture kills the client while the terminal is still attached.


def test(binary, root, rust, forward, require_arm64):
    git_port, ssh_port = port(), port()
    while ssh_port == git_port:
        ssh_port = port()
    workspace = "loop-" + uuid.uuid4().hex
    repo = root / "project"
    remote = root / "remote"
    home = root / "client"
    for directory in [repo, remote, home]:
        directory.mkdir()
    client_git = b'[gpg "ssh"]\n program = /usr/bin/ssh-keygen\n allowedSignersFile = ~/.config/git/signers\n'
    (home / ".gitconfig").write_bytes(client_git)
    env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"))
    env.pop("RUST_BACKTRACE", None)
    env.pop("RUST_LIB_BACKTRACE", None)
    env["SSHPOD_FIXTURE_SIDE"] = "client"
    env.pop("SSH_AUTH_SOCK", None)
    env.pop("GIT_CONFIG_GLOBAL", None)

    def run(*args, **kwargs):
        kwargs.setdefault("timeout", 90)
        return sp.run(args, cwd=repo, env=env, capture_output=True, **kwargs)

    def ok(*args, **kwargs):
        result = run(*args, **kwargs)
        if result.returncode:
            raise RuntimeError(f"{args[0]} exited {result.returncode}: {result.stderr!r}")
        return result.stdout

    for key in ["host", "identity"]:
        ok("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", root / key)
    alias = root / "ssh-config"
    alias.write_text(f"""Host fixture
    HostName 127.0.0.1
    Port {ssh_port}
    IdentityFile {root}/identity
    IdentitiesOnly yes
    BatchMode yes
    StrictHostKeyChecking accept-new
    UserKnownHostsFile {root}/known_hosts
    LogLevel ERROR
""")
    # Keep the remote checkout beneath the fixture. Podman uses the current
    # user's normal rootless runtime; only the unique test container is removed.
    server_git = b"# server settings\n" + client_git
    (remote / ".gitconfig").write_bytes(server_git)
    wrapper = root / "remote-shell"
    wrapper.write_text(f"#!/bin/sh\ncd {shlex.quote(str(remote))} || exit 1\n" +
                       'export XDG_DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"\n' +
                       f"export HOME={shlex.quote(str(remote))}\n" +
                       'export SSHPOD_FIXTURE_SIDE=provider\nexec /bin/sh -c "$SSH_ORIGINAL_COMMAND"\n')
    wrapper.chmod(0o700)
    config = root / "sshd-config"
    config.write_text(f"""ListenAddress 127.0.0.1
Port {ssh_port}
LogLevel ERROR
PidFile {root}/sshd.pid
HostKey {root}/host
AuthorizedKeysFile {root}/identity.pub
AllowUsers {pwd.getpwuid(os.getuid()).pw_name}
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
AuthenticationMethods publickey
DisableForwarding yes
ForceCommand {wrapper}
""")
    ok("git", "init", "-q")
    if rust:
        fixture = Path(__file__).resolve().parents[1] / "fixtures/workflows/rust"
        for item in ["src", ".devcontainer"]:
            shutil.copytree(fixture / item, repo / item)
        shutil.copyfile(fixture / "Cargo.toml", repo / "Cargo.toml")
        config_path = repo / ".devcontainer/devcontainer.json"
        project_config = json.loads(config_path.read_text())
    else:
        config_path = repo / ".devcontainer.json"
        project_config = {"image": "docker.io/library/alpine:latest"}
    destination = "/run/sshpod-secrets/files/token"
    project_config.update({
        "onCreateCommand": (
            "cp gitconfig.fixture ~/.gitconfig && "
            "printenv SSHPOD_WORKSPACE_ID > /tmp/sshpod-workspace-id"
        ),
        # Neither the initial clone nor the local forwarding target has a mapping.
        "postCreateCommand": (
            f'if [ "$SIDE" = provider ] && [ -e {destination} ]; then '
            f'test "$(stat -c %a {destination})" = 400 && '
            f'sha256sum {destination} > "$HOME/.fixture-secret-sha256"; fi'
        ),
        "workspaceFolder": "/project",
        "shutdownAction": "none",
        "mounts": [f"type=volume,source={workspace},target=/fixture-volume"],
        "remoteEnv": {"SIDE": "${localEnv:SSHPOD_FIXTURE_SIDE}"},
    })
    if forward:
        # Both providers use the same pinned image, listener and relay.
        service_port = port()
        if not rust:
            project_config["image"] = "docker.io/library/alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc"
        project_config.update({
            "forwardPorts": [service_port],
            "portsAttributes": {str(service_port): {"label": "echo", "protocol": "http"}},
        })
    config_path.write_text(json.dumps(project_config))
    # Only a generated public key reaches the container. No agent is needed.
    gitconfig = client_git + b"[user]\n signingkey = " + (root / "identity.pub").read_bytes()
    (repo / "gitconfig.fixture").write_bytes(gitconfig)
    ok("git", "add", ".")
    ok("git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
       "commit", "--no-gpg-sign", "-qm", "Create fixture")
    origin = f"git://127.0.0.1:{git_port}/project"
    ok("git", "remote", "add", "origin", origin)
    assert not workspace_containers(workspace, "sandbox")
    with server(["git", "daemon", "--listen=127.0.0.1", f"--port={git_port}",
                 "--export-all", f"--base-path={root}", str(repo)], git_port), \
         server([shutil.which("sshd") or "/usr/sbin/sshd", "-D", "-e", "-f", config], ssh_port):
        try:
            ok(binary, "provider", "add", "sandbox", "--type", "ssh", "--host", "fixture",
               "--ssh-arg=-F", "--ssh-arg", alias)
            untrusted = run(binary, "doctor", "--provider", "sandbox", "--output", "json")
            assert untrusted.returncode != 0, untrusted
            checks = json.loads(untrusted.stdout)["checks"]
            assert any(row["check"] == "SSH connection" and row["status"] == "fail" for row in checks), checks
            assert not (root / "known_hosts").exists()
            # Let the first up create the binding and earn the clone's purge receipt.
            ok(binary, "up", workspace, "--provider", "sandbox", timeout=1200 if rust else 90)
            secret = home / "client-token"
            secret.touch(mode=0o600)
            initial_token = uuid.uuid4().hex.encode()
            secret.write_bytes(initial_token)
            ok(binary, "secret", "map", workspace, secret, "--to", destination, "--provider", "sandbox")
            mappings = ok(binary, "secret", "maps", workspace, "--provider", "sandbox")
            assert mappings == f"{secret} -> {destination}\n".encode()
            # The existing container needs a rebuild to mount the secret tmpfs.
            ok(binary, "rebuild", workspace, "--provider", "sandbox", timeout=1200 if rust else 90)
            entry, = workspace_containers(workspace, "sandbox")
            container = entry["Name"]
            report = json.loads(ok(binary, "doctor", "--provider", "sandbox", "--output", "json"))
            assert any(row["check"] == "SSH connection" and row["status"] == "pass"
                       for row in report["checks"]), report
            assert all(row["status"] != "fail" for row in report["checks"]), report
            cid = sp.check_output(["podman", "container", "inspect", "--format", "{{.ID}}", container]).strip().decode()
            assert b"State: running" in ok(binary, "status", workspace)
            if require_arm64:
                assert ok(binary, "exec", workspace, "--", "uname", "-m").strip() in (b"aarch64", b"arm64")
            report = ok(binary, "check", "--provider", "sandbox")
            assert b"Static compatibility checks passed" in report and b"SSH connection" in report
            assert b"Finished onCreateCommand" in ok(binary, "logs", workspace)
            assert ok(binary, "exec", workspace, "--", "pwd") == b"/project\n"
            assert ok(binary, "exec", workspace, "--", "printenv", "SIDE") == b"provider\n"
            assert ok(binary, "exec", workspace, "--", "printenv", "SSHPOD") == b"true\n"
            hook_workspace = ok(binary, "exec", workspace, "--", "cat", "/tmp/sshpod-workspace-id")
            assert hook_workspace.decode().strip() == workspace
            hook_digest = ok(binary, "exec", workspace, "--", "sh", "-c", "cat ~/.fixture-secret-sha256")
            assert hook_digest.split()[0] == hashlib.sha256(initial_token).hexdigest().encode()
            if rust:
                ok(binary, "exec", workspace, "--", "cargo", "build", "--offline")
                assert ok(binary, "exec", workspace, "--", "cargo", "run", "--offline", "--quiet") == b"Hello from sshpod\n"
                assert b"1 passed" in ok(binary, "exec", workspace, "--", "cargo", "test", "--offline")
                ok(binary, "exec", workspace, "--", "touch", "remote-checkout-marker")
                assert not (repo / "remote-checkout-marker").exists()
            data = bytes(range(256))
            result = run(binary, "exec", workspace, "--", "sh", "-c",
                         'cat; printf "%s" "$1" >&2; exit 37', "sh", "two ' $ ; *", input=data)
            assert (result.returncode, result.stdout, result.stderr) == (37, data, b"two ' $ ; *")
            status_args = (binary, "status", workspace, "--output", "json")
            before = json.loads(ok(*status_args))
            assert before["container"] == container and before["started_at"], before
            rotated_token = uuid.uuid4().hex.encode()
            secret.write_bytes(rotated_token)
            ok(binary, "up", workspace, "--provider", "sandbox")
            rotated = ok(binary, "exec", workspace, "--", "sha256sum", destination)
            assert rotated.split()[0] == hashlib.sha256(rotated_token).hexdigest().encode()
            disconnect_client([binary, "ssh", workspace], repo, env)
            tty_shell([binary, "ssh", workspace, "--start"], repo, env)
            reconnected = json.loads(ok(*status_args))
            assert reconnected["state"] == "running", reconnected
            assert reconnected["started_at"] == before["started_at"], reconnected
            assert sp.check_output(["podman", "container", "inspect", "--format", "{{.ID}}", container]).decode().strip() == cid
            sp.run(["podman", "exec", "--user", "root", cid, "sh", "-c",
                    "echo volume-persistent > /fixture-volume/data"], check=True)
            ok(binary, "exec", workspace, "--", "sh", "-c",
               'test -z "${SSH_AUTH_SOCK:-}" && echo persistent > /tmp/fixture-data')
            ok(binary, "down", workspace)
            assert b"State: exited" in ok(binary, "status", workspace)
            tty_shell([binary, "ssh", workspace, "--start"], repo, env)
            restarted = json.loads(ok(*status_args))
            assert restarted["started_at"] and restarted["started_at"] != before["started_at"], restarted
            assert sp.check_output(["podman", "container", "inspect", "--format", "{{.ID}}", container]).decode().strip() == cid
            assert ok(binary, "exec", workspace, "--", "cat", "reconnect-marker") == b"checkout-saved\n"
            assert ok(binary, "exec", workspace, "--", "cat", "/fixture-volume/data") == b"volume-persistent\n"
            assert ok(binary, "exec", workspace, "--", "cat", "/tmp/fixture-data") == b"persistent\n"
            assert ok(binary, "exec", workspace, "--", "sh", "-c", 'cat ~/.gitconfig') == gitconfig
            if rust:
                ok(binary, "exec", workspace, "--", "test", "-f", "remote-checkout-marker")
                assert ok(binary, "exec", workspace, "--", "./target/debug/hello-sshpod") == b"Hello from sshpod\n"
            if os.environ.get("SSHPOD_TEST_SIGNING") == "1":
                # The ephemeral agent and both keys live solely in this container.
                if not rust:
                    ok(binary, "exec", workspace, "--", "apk", "add", "--no-cache", "git", "openssh-client")
                payload = Path(__file__).with_name("signing.sh").read_bytes()
                ok(binary, "exec", workspace, "--", "ssh-agent", "sh", "-s", input=payload)
                assert ok(binary, "exec", workspace, "--", "sh", "-c", 'cat ~/.gitconfig') == gitconfig
            if forward:
                from forwarding import exercise_both
                exercise_both(binary, workspace, cid, repo, env, service_port, rust)
            keys: list[str] = []
            for line in (home / ".config/sshpod/config.yaml").read_text().splitlines():
                field = line.lstrip()
                depth = (len(line) - len(field)) // 2
                key, _, value = field.partition(":")
                keys[depth:] = [key]
                if keys == ["targetOptions", workspace, "sandbox", "checkout"]:
                    leaf = value.strip().strip("'\"")
                    break
            else:
                raise AssertionError(f"Missing sandbox checkout for {workspace}")
            checkout = remote / ".local/share/sshpod/workspaces" / leaf
            assert (checkout / "reconnect-marker").read_bytes() == b"checkout-saved\n"
            sibling = checkout.parent / "keep"
            sibling.mkdir()
            (sibling / "marker").write_bytes(b"outside checkout\n")
            (checkout / "outside-link").symlink_to(sibling)
            # The reconnect marker and other untracked fixture files need Git consent.
            ok(binary, "delete", workspace, "--provider", "sandbox", "--purge", "--force",
               stdin=sp.DEVNULL, start_new_session=True)
            assert sp.run(["podman", "container", "exists", container]).returncode == 1
            assert not checkout.exists()
            assert (sibling / "marker").read_bytes() == b"outside checkout\n"
            assert (repo / "gitconfig.fixture").read_bytes() == gitconfig
            assert (home / ".gitconfig").read_bytes() == client_git
            assert (remote / ".gitconfig").read_bytes() == server_git
            assert sp.run(["podman", "volume", "exists", workspace]).returncode == 0
            assert b"Startup completed" in ok(binary, "logs", workspace, "--provider", "sandbox")
        finally:
            # Up can fail after creation. Only clean verified fixture IDs.
            for entry in workspace_containers(workspace, "sandbox"):
                sp.run(["podman", "rm", "-f", entry["Id"]], check=True, stdout=sp.DEVNULL)
            if sp.run(["podman", "volume", "exists", workspace]).returncode == 0:
                sp.run(["podman", "volume", "rm", workspace], check=True, stdout=sp.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rust", action="store_true", help="build and test the pinned Rust example")
    parser.add_argument("--forward", action="store_true", help="also test TCP forwarding on local and SSH providers")
    parser.add_argument("--require-arm64", action="store_true", help="require native Linux Arm64 in the host and workspace")
    args = parser.parse_args()
    if args.require_arm64:
        assert platform.system() == "Linux" and platform.machine() in ("aarch64", "arm64"), platform.uname()
    with tempfile.TemporaryDirectory() as temp:
        test(str(args.binary.resolve()), Path(temp), args.rust, args.forward, args.require_arm64)
    if args.forward:
        print("Passed local and OpenSSH TCP forwarding, port conflicts, binary streams and foreground cleanup")
    print("Passed loopback OpenSSH clone, secret mapping and rotation, terminal reconnect,",
          "streams, Git configuration, stop/start persistence and checkout purge")
