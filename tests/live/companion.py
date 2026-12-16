"""Opt-in Linux live Podman test for optional sshpod-agent integration.

Exercises:
1. Minimal Alpine workspace without openssh-server: --sshpod-agent fallback SSH
   (exec, workspaceFolder chdir, SSHPOD* identity, SFTP, PTY shell, -L port
   forwarding), plus status --health (text & JSON) and monitor --once --output json.
2. Shared SSH identity: installing openssh-server in the same workspace, switching
   ssh-config between --sshpod-agent and native --stdio, and reconnecting with
   StrictHostKeyChecking=yes against the same known_hosts file.
3. Ephemeral tmpfs staging fallback when ~/.local/state is unwritable, verifying
   that no .sshpod-agent.* directories remain after exit.
"""

import argparse
import contextlib
import json
import os
from pathlib import Path
import pty
import select
import shutil
import socket
import subprocess as sp
import sys
import tempfile
import termios
import time
import uuid

from containers import workspace_containers

ALPINE_IMAGE = (
    "docker.io/library/alpine@sha256:"
    "69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc"
)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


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


def expect_terminal(master: int, marker: bytes) -> bytes:
    data = b""
    deadline = time.monotonic() + 20
    while marker not in data:
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
            raise TimeoutError(f"timed out waiting for {marker!r}; saw {data!r}")
        try:
            data += os.read(master, 4096)
        except OSError as error:
            raise RuntimeError(f"terminal closed before {marker!r}: {data!r}") from error
    return data


def run_live(binary: str, root: Path, release_dir: Path | None) -> None:
    workspace = "agent-" + uuid.uuid4().hex[:12]
    repo = root / "project"
    home = root / "client"
    repo.mkdir()
    home.mkdir()
    (repo / ".devcontainer.json").write_text(
        json.dumps(
            {
                "image": ALPINE_IMAGE,
                "workspaceFolder": "/project",
                "shutdownAction": "none",
            }
        )
    )

    env = dict(
        os.environ,
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        XDG_CACHE_HOME=str(home / ".cache"),
    )
    env.pop("RUST_BACKTRACE", None)
    env.pop("RUST_LIB_BACKTRACE", None)
    env.pop("SSH_AUTH_SOCK", None)

    def run(*args, **kwargs):
        kwargs.setdefault("timeout", 180)
        return sp.run(args, cwd=repo, env=env, capture_output=True, **kwargs)

    def ok(*args, **kwargs) -> bytes:
        result = run(*args, **kwargs)
        if result.returncode != 0:
            raise RuntimeError(
                f"{args!r} exited {result.returncode}:\n"
                f"stdout={result.stdout.decode(errors='replace')}\n"
                f"stderr={result.stderr.decode(errors='replace')}"
            )
        return result.stdout

    key_path = root / "id_ed25519"
    pub_path = root / "id_ed25519.pub"
    ok("ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key_path))

    known_hosts = root / "known_hosts"
    ssh_config = root / "sshpod-hosts"
    alias = f"{workspace}.local.sshpod"

    def ssh_base(strict: str) -> list[str]:
        return [
            "ssh",
            "-F",
            str(ssh_config),
            "-i",
            str(key_path),
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            f"StrictHostKeyChecking={strict}",
            "-o",
            f"UserKnownHostsFile={known_hosts}",
            "-o",
            "LogLevel=ERROR",
        ]

    try:
        ok(binary, "provider", "add", "local", "--type", "local")
        if release_dir is not None:
            cfg = home / ".config/sshpod/config.yaml"
            existing = cfg.read_text()
            body = existing.removeprefix("---\n")
            cfg.write_text(f"---\nsshpodAgent:\n  releaseDir: '{release_dir.resolve()}'\n{body}")

        ok(binary, "up", workspace, "--provider", "local")

        # Confirm the minimal Alpine image lacks openssh-server.
        assert run(binary, "exec", workspace, "--provider", "local", "--", "command", "-v", "sshd").returncode != 0

        # 1. Opt-in embedded SSH fallback with key authorization & banner check.
        ok(
            binary,
            "ssh-config",
            workspace,
            "--provider",
            "local",
            "--sshpod-agent",
            "--authorize-key",
            str(pub_path),
            "--file",
            str(ssh_config),
            "--check",
        )
        assert "--sshpod-agent" in ssh_config.read_text()

        # Verify exec, native workspaceFolder chdir, and SSHPOD* identity over sshpod-agent.
        out = ok(
            *ssh_base("accept-new"),
            alias,
            "printf '%s|%s|%s|%s\n' \"$PWD\" \"$SSHPOD\" \"$SSHPOD_WORKSPACE_ID\" \"$SSHPOD_WORKSPACE_FOLDER\"",
        ).decode().strip()
        assert out == f"/project|true|{workspace}|/project", out
        assert known_hosts.is_file() and known_hosts.stat().st_size > 0

        # Verify interactive PTY shell over sshpod-agent.
        with terminal([*ssh_base("yes"), "-tt", alias], repo, env) as (master, child):
            os.write(master, b'test -t 0 && test -t 1 && printf "agent-pty-%s\\n" "$PWD"\n')
            expect_terminal(master, b"agent-pty-/project")
            os.write(master, b"exit 19\n")
            assert child.wait(timeout=15) == 19

        # Verify SFTP put + get over sshpod-agent.
        upload = root / "upload.txt"
        download = root / "download.txt"
        upload.write_text("sshpod-agent-sftp-roundtrip\n")
        sftp_script = f"put {upload} sftp-probe.txt\nget sftp-probe.txt {download}\nrm sftp-probe.txt\n"
        ok(
            "sftp",
            "-F",
            str(ssh_config),
            "-i",
            str(key_path),
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            f"UserKnownHostsFile={known_hosts}",
            "-b",
            "-",
            alias,
            input=sftp_script.encode(),
        )
        assert download.read_text() == "sshpod-agent-sftp-roundtrip\n"

        # Verify local TCP forwarding (-L) over sshpod-agent.
        remote_port = free_port()
        local_port = free_port()
        while local_port == remote_port:
            local_port = free_port()
        listener = sp.Popen(
            [
                binary,
                "exec",
                workspace,
                "--provider",
                "local",
                "--",
                "sh",
                "-c",
                f"printf 'forwarded-ok\\n' | nc -l -p {remote_port} -s 127.0.0.1",
            ],
            cwd=repo,
            env=env,
            stdin=sp.DEVNULL,
            stdout=sp.PIPE,
            stderr=sp.PIPE,
        )
        tunnel = None
        try:
            time.sleep(0.5)
            tunnel = sp.Popen(
                [
                    *ssh_base("yes"),
                    "-N",
                    "-o",
                    "ExitOnForwardFailure=yes",
                    "-L",
                    f"127.0.0.1:{local_port}:127.0.0.1:{remote_port}",
                    alias,
                ],
                cwd=repo,
                env=env,
                stdin=sp.DEVNULL,
                stdout=sp.PIPE,
                stderr=sp.PIPE,
            )
            received = b""
            for _ in range(40):
                try:
                    with socket.create_connection(("127.0.0.1", local_port), timeout=0.5) as sock:
                        received = sock.recv(64)
                        break
                except OSError:
                    time.sleep(0.1)
            assert received == b"forwarded-ok\n", received
        finally:
            if tunnel is not None:
                tunnel.terminate()
                tunnel.wait(timeout=10)
            listener.terminate()
            listener.wait(timeout=10)

        # 2. Verify status --health (text & JSON) and monitor --once --output json.
        health_text = ok(binary, "status", workspace, "--provider", "local", "--health").decode()
        assert "Workspace health: sampled" in health_text, health_text
        assert "Disk:" in health_text and "Inodes:" in health_text, health_text

        health_json = json.loads(
            ok(binary, "status", workspace, "--provider", "local", "--health", "--output", "json")
        )
        wh = health_json["workspace_health"]
        assert wh["schema_version"] == 1, wh
        assert wh["workspace"]["workspace_folder"] == "/project", wh
        assert wh["disk"] is not None, wh

        monitor_sample = json.loads(
            ok(binary, "monitor", workspace, "--provider", "local", "--once", "--output", "json")
        )
        assert monitor_sample["schema_version"] == 1, monitor_sample
        assert monitor_sample["source"] == "sshpod:health", monitor_sample
        assert "pressure_percent" in monitor_sample and "alerts" in monitor_sample, monitor_sample

        # 3. Shared SSH identity: install openssh-server, switch to native --stdio,
        #    reconnect with StrictHostKeyChecking=yes (same known_hosts), then switch back.
        ok(
            binary,
            "exec",
            workspace,
            "--provider",
            "local",
            "--",
            "apk",
            "add",
            "--no-cache",
            "openssh-server",
        )
        ok(
            binary,
            "ssh-config",
            workspace,
            "--provider",
            "local",
            "--stdio",
            "--file",
            str(ssh_config),
            "--check",
        )
        assert "--stdio" in ssh_config.read_text() and "--sshpod-agent" not in ssh_config.read_text()
        assert ok(*ssh_base("yes"), alias, "echo openssh-ok").decode().strip() == "openssh-ok"

        # Verify health & monitor work alongside native OpenSSH --stdio.
        native_health = json.loads(
            ok(binary, "status", workspace, "--provider", "local", "--health", "--output", "json")
        )
        assert native_health["workspace_health"]["schema_version"] == 1

        # Switch back to --sshpod-agent and verify StrictHostKeyChecking=yes still succeeds.
        ok(
            binary,
            "ssh-config",
            workspace,
            "--provider",
            "local",
            "--sshpod-agent",
            "--file",
            str(ssh_config),
            "--check",
        )
        assert ok(*ssh_base("yes"), alias, "echo agent-again-ok").decode().strip() == "agent-again-ok"

        # 4. Ephemeral tmpfs fallback: make ~/.local/state unwritable and verify
        #    staging succeeds and leaves no .sshpod-agent.* directories behind.
        ok(
            binary,
            "exec",
            workspace,
            "--provider",
            "local",
            "--",
            "sh",
            "-c",
            "rm -rf ~/.local/state/sshpod-agent && chmod 500 ~/.local/state",
        )
        try:
            ephemeral_health = json.loads(
                ok(binary, "status", workspace, "--provider", "local", "--health", "--output", "json")
            )
            assert ephemeral_health["workspace_health"]["schema_version"] == 1
            leftovers = ok(
                binary,
                "exec",
                workspace,
                "--provider",
                "local",
                "--",
                "sh",
                "-c",
                "find /tmp /dev/shm /var/tmp -maxdepth 1 -name '.sshpod-agent.*' 2>/dev/null || true",
            ).decode().strip()
            assert leftovers == "", f"ephemeral staging leaked: {leftovers!r}"
        finally:
            run(
                binary,
                "exec",
                workspace,
                "--provider",
                "local",
                "--",
                "chmod",
                "700",
                "/root/.local/state",
            )

        ok(binary, "delete", workspace, "--provider", "local")
    finally:
        for entry in workspace_containers(workspace, "local"):
            sp.run(["podman", "rm", "-f", entry["Id"]], check=False, stdout=sp.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument(
        "--release-dir",
        type=Path,
        default=None,
        help="Optional local directory containing pinned SHA256SUMS and tarballs",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        run_live(str(args.binary.resolve()), Path(temp), args.release_dir)
    print(
        "Passed live Podman sshpod-agent verification: minimal image SSH/PTY/SFTP/-L, "
        "OpenSSH <-> sshpod-agent shared host-key switching, status --health, monitor, "
        "and ephemeral tmpfs cleanup"
    )
