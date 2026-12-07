"""Opt-in Linux integration test. Pass the path to a locally built sshpod binary."""

import argparse
import contextlib
import json
import os
from pathlib import Path
import pwd
import pty
import select
import shlex
import shutil
import socket
import subprocess as sp
import sys
import tempfile
import time
import uuid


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


def tty_shell(args, cwd, env):
    master, slave = pty.openpty()
    try:
        with sp.Popen(args, cwd=cwd, env=env, stdin=slave, stdout=slave, stderr=slave) as child:
            os.close(slave)
            try:
                # A real terminal must reach the container. Wait for the shell to
                # process input before sending the next command.
                os.write(master, b'test -t 0 && test -t 1 && printf "tty-%s\\n" ready\n')
                data = b""
                deadline = time.monotonic() + 20
                while b"tty-ready" not in data:
                    if time.monotonic() >= deadline:
                        raise TimeoutError(data)
                    if select.select([master], [], [], 0.2)[0]:
                        data += os.read(master, 4096)
                os.write(master, b'printf "wait-%s\\n" started; sleep 30\n')
                deadline = time.monotonic() + 10
                data = b""
                while b"wait-started" not in data:
                    if time.monotonic() >= deadline:
                        raise TimeoutError(data)
                    if select.select([master], [], [], 0.2)[0]:
                        data += os.read(master, 4096)
                os.write(master, b"\x03")
                os.write(master, b"exit 23\n")
                assert child.wait(timeout=10) == 23
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(master)


def test(binary, root, rust, sync, forward):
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
    project_config.update({
        "onCreateCommand": "cp gitconfig.fixture ~/.gitconfig",
        "workspaceFolder": "/project",
        "remoteEnv": {"SIDE": "${localEnv:SSHPOD_FIXTURE_SIDE}"},
    })
    if forward:
        # Both providers use an identical BusyBox relay/server and versioned image.
        service_port = port()
        project_config.update({
            "image": "docker.io/library/alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc",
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
    ok("git", "remote", "add", "origin", f"git://127.0.0.1:{git_port}/project")
    container = f"sshpod-{workspace}-sandbox"
    assert sp.run(["podman", "container", "exists", container]).returncode == 1
    cid = None
    with server(["git", "daemon", "--listen=127.0.0.1", f"--port={git_port}",
                 "--export-all", f"--base-path={root}", str(repo)], git_port), \
         server([shutil.which("sshd") or "/usr/sbin/sshd", "-D", "-e", "-f", config], ssh_port):
        try:
            ok(binary, "provider", "add", "sandbox", "--type", "ssh", "--host", "fixture",
               "--ssh-arg=-F", "--ssh-arg", alias)
            if sync:
                (repo / ".git").rename(root / "unused-local-git")
                (repo / ".gitignore").write_text("ignored-file\n")
                (repo / ".ssh").mkdir()
                (repo / ".ssh/secret").write_text("fixture")
                (repo / "ignored-file").write_text("local cache")
                ok(binary, "sync", workspace, "--provider", "sandbox")
                checkout, = (remote / ".local/share/sshpod/synced").iterdir()
                assert not (checkout / ".ssh").exists()
                assert not (checkout / "ignored-file").exists()
                tricky = "a ' file; #"
                (repo / tricky).write_text("from client")
                ok(binary, "sync", workspace)
                assert (checkout / tricky).read_text() == "from client"
                (checkout / tricky).write_text("remote edits")
                (repo / tricky).write_text("second version")
                assert run(binary, "sync", workspace).returncode != 0
                assert (checkout / tricky).read_text() == "remote edits"
                ok("git", "-C", checkout, "restore", "--", tricky)
                ok(binary, "sync", workspace)
                assert (checkout / tricky).read_text() == "second version"
                (repo / tricky).unlink()
                (checkout / "remote-only").write_text("preserve")
                ok(binary, "sync", workspace)
                assert not (checkout / tricky).exists()
                assert (checkout / "remote-only").read_text() == "preserve"
                (repo / "remote-only").write_text("incoming collision")
                assert run(binary, "sync", workspace).returncode != 0
                assert (checkout / "remote-only").read_text() == "preserve"
                (repo / "remote-only").unlink()
                (checkout / "ignored-file").write_text("ignored remote data")
                (repo / ".gitignore").write_text("")
                assert run(binary, "sync", workspace).returncode != 0
                assert (checkout / "ignored-file").read_text() == "ignored remote data"
                (repo / ".gitignore").write_text("ignored-file\n")
                # An independent commit must be retained even with a clean checkout.
                original_head = ok("git", "-C", checkout, "rev-parse", "HEAD").strip()
                ok("git", "-C", checkout, "-c", "user.name=Fixture", "-c",
                   "user.email=fixture@example.invalid", "commit", "--allow-empty",
                   "--no-gpg-sign", "-qm", "Remote edit")
                assert run(binary, "sync", workspace).returncode != 0
                ok("git", "-C", checkout, "reset", "--soft", original_head)
                ok(binary, "sync", workspace)
            ok(binary, "up", workspace, "--provider", "sandbox", timeout=1200 if rust else 90)
            cid = sp.check_output(["podman", "container", "inspect", "--format", "{{.ID}}", container]).strip().decode()
            assert b"State: running" in ok(binary, "status", workspace)
            assert ok(binary, "exec", workspace, "--", "pwd") == b"/project\n"
            assert ok(binary, "exec", workspace, "--", "printenv", "SIDE") == b"provider\n"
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
            tty_shell([binary, "ssh", workspace], repo, env)
            ok(binary, "exec", workspace, "--", "sh", "-c",
               'test -z "${SSH_AUTH_SOCK:-}" && echo persistent > /tmp/fixture-data')
            ok(binary, "down", workspace)
            assert b"State: exited" in ok(binary, "status", workspace)
            ok(binary, "up", workspace)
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
                exercise_both(binary, workspace, cid, repo, env, service_port)
            assert (home / ".gitconfig").read_bytes() == client_git
            assert (remote / ".gitconfig").read_bytes() == server_git
        finally:
            if not cid:
                # Up can fail after creation. Only clean the labeled fixture ID.
                found = sp.run(["podman", "container", "inspect", container], capture_output=True)
                if found.returncode == 0:
                    entry, = json.loads(found.stdout)
                    labels = entry["Config"]["Labels"]
                    if (labels.get("sshpod.managed"), labels.get("sshpod.workspace"),
                        labels.get("sshpod.provider")) == ("true", workspace, "sandbox"):
                        cid = entry["Id"]
            if cid:
                sp.run(["podman", "rm", "-f", cid], check=True, stdout=sp.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--rust", action="store_true", help="build and test the pinned Rust example")
    parser.add_argument("--sync", action="store_true", help="test directory synchronization instead of cloning an origin")
    parser.add_argument("--forward", action="store_true", help="also test TCP forwarding on local and SSH providers")
    args = parser.parse_args()
    if args.rust and args.forward:
        parser.error("--forward uses the Alpine fixture; run --rust separately")
    with tempfile.TemporaryDirectory() as temp:
        test(str(args.binary.resolve()), Path(temp), args.rust, args.sync, args.forward)
    if args.forward:
        print("Passed local and OpenSSH TCP forwarding, port conflicts, binary streams and foreground cleanup")
    print("Passed loopback OpenSSH", "sync," if args.sync else "clone,", "terminal, streams, exit status, Git configuration and resume")
