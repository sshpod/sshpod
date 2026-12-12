"""Opt-in smoke test using a supplied SSH host, rootless Podman and the Dev Container CLI."""

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import select
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import uuid


def exercise(binary, host, tmp):
    name = "verify-" + uuid.uuid4().hex
    provider = "test"
    env = dict(os.environ, XDG_CONFIG_HOME=str(tmp / "client"))
    env.pop("RUST_BACKTRACE", None)
    env.pop("RUST_LIB_BACKTRACE", None)
    project = tmp / "project"
    fixture = Path(__file__).resolve().parents[1] / "fixtures/workflows/features"
    shutil.copytree(fixture, project)
    config = project / ".devcontainer/devcontainer.json"
    settings = json.loads(config.read_text())
    dockerfile = config.with_name("Dockerfile")
    dockerfile.write_text(f'FROM {settings.pop("image")}\nRUN echo built > /dockerfile-marker\n')
    settings["build"] = {"dockerfile": "Dockerfile", "context": "."}
    config.write_text(json.dumps(settings))

    def cli(*args):
        return subprocess.run([binary, *args], cwd=project, env=env, text=True,
                              check=True, stdout=subprocess.PIPE, timeout=600).stdout.strip()

    def remote(*args, stdin=None):
        return subprocess.check_output(["ssh", "-a", "-oBatchMode=yes", "--", host,
                                        shlex.join(args)], stdin=stdin, text=True, timeout=60).strip()

    def workspace(action, *args):
        return cli(action, name, "--provider", provider, *args)

    # Never print or copy the host's Git settings.
    git_state = 'if test -f "$HOME/.gitconfig"; then sha256sum < "$HOME/.gitconfig"; else echo absent; fi'
    original_git = remote("sh", "-ec", git_state)
    cli("provider", "add", provider, "--type", "ssh", "--host", host,
        "--ssh-arg=-a", "--ssh-arg=-oBatchMode=yes")
    parent = PurePosixPath(remote("sh", "-ec", 'realpath -- "${TMPDIR:-/tmp}"'))
    if not parent.is_absolute():
        raise RuntimeError("unexpected remote temporary directory")
    directory = PurePosixPath(remote("mktemp", "-d", "--", str(parent / "sshpod-fixture.XXXXXXXXXX")))
    if directory.parent != parent or not directory.name.startswith("sshpod-fixture."):
        raise RuntimeError("unexpected remote fixture directory")
    destination = directory / "project"
    store = tmp / "client/sshpod/config.yaml"
    configured = False
    try:
        remote("mkdir", "--", str(destination))
        archive = shutil.make_archive(str(tmp / "fixture"), "tar", root_dir=project)
        with open(archive, "rb") as stream:
            remote("tar", "-xf", "-", "-C", str(destination), stdin=stream)
        with store.open("a") as stream:
            stream.write(f"\nworkspaces:\n  {name}:\n    targets:\n      {provider}:\n"
                         f"        source: {json.dumps(str(destination))}\n")
        configured = True
        workspace("up")
        assert workspace("exec", "--", "cat", "/dockerfile-marker") == "built"
        assert workspace("exec", "--", "color") == "my favorite color is green"
        assert workspace("exec", "--", "cat", "/feature-message") == f"with two words {destination.name}"
        assert workspace("exec", "--", "printenv", "FEATURE_BAKED_ENV") == "from Feature"
        workspace("down")
        workspace("up")
        settings["features"]["./check-color"]["message"] = "rebuilt"
        config.write_text(json.dumps(settings))
        with config.open("rb") as stream:
            remote("tee", str(destination / ".devcontainer/devcontainer.json"), stdin=stream)
        workspace("rebuild")
        assert workspace("exec", "--", "cat", "/feature-message") == "rebuilt"

        # This echo service lives only inside this disposable container.
        workspace("exec", "--", "sh", "-ec",
                  "busybox nc -lk -p 38380 -s 127.0.0.1 -e /bin/cat </dev/null >/dev/null 2>&1 &")
        with subprocess.Popen([binary, "forward", name, "--provider", provider, "0:38380"],
                              env=env, cwd=project, stderr=subprocess.PIPE, text=True) as proc:
            try:
                if not select.select([proc.stderr], [], [], 30)[0]:
                    raise TimeoutError("no forwarding address")
                line = proc.stderr.readline()
                prefix = "Forwarding tcp://127.0.0.1:"
                if not line.startswith(prefix):
                    raise RuntimeError(f"unexpected forwarding output {line!r}")
                port = int(line[len(prefix):].split(" ", 1)[0])
                with socket.create_connection(("127.0.0.1", port), timeout=20) as stream:
                    payload = bytes(range(256)) * 32
                    stream.sendall(payload)
                    stream.shutdown(socket.SHUT_WR)
                    with stream.makefile("rb") as response:
                        assert response.read() == payload
            finally:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    raise
    finally:
        if configured:
            try:
                workspace("delete")
            except subprocess.SubprocessError as error:
                raise RuntimeError(f"could not remove the test workspace, leaving {directory} in place") from error
        if remote("realpath", "--", str(directory)) != str(directory):
            raise RuntimeError("remote fixture directory changed, leaving it in place")
        remote("rm", "-rf", "--", str(directory))
        assert remote("sh", "-ec", git_state) == original_git
    print("Passed independent SSH Dockerfile, ordered Features, restart, rebuild and TCP forwarding")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--host", required=True, help="authorized SSH test host or alias")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        exercise(args.binary.resolve(strict=True), args.host, Path(scratch))
