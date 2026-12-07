"""Live TCP forwarding checks for the disposable OpenSSH/Podman fixture."""

import json
import os
import re
import select
import socket
import subprocess as sp
import time


def exercise(binary, workspace, provider, cid, project, env, remote_port, socat):
    # The service binds only inside this container. No Podman ports are published.
    if socat:
        server = ["socat", f"TCP4-LISTEN:{remote_port},bind=127.0.0.1,reuseaddr,fork", "EXEC:/bin/cat"]
    else:
        server = ["busybox", "nc", "-lk", "-p", str(remote_port), "-s", "127.0.0.1", "-e", "/bin/cat"]
    sp.run(["podman", "exec", "-d", cid, *server], check=True, stdout=sp.DEVNULL)
    args = [binary, "forward", workspace, "--provider", provider]
    with socket.socket() as occupied:
        occupied.bind(("127.0.0.1", remote_port))
        occupied.listen()
        bad = sp.run(args + [str(remote_port)], cwd=project, env=env,
                     capture_output=True, timeout=15)
        assert bad.returncode != 0 and b"choose a free local port" in bad.stderr, bad
        with sp.Popen(args, cwd=project, env=env, stdin=sp.DEVNULL, stderr=sp.PIPE,
                      stdout=sp.DEVNULL) as proc:
            try:
                assert select.select([proc.stderr], [], [], 15)[0], "no forwarding status"
                line = proc.stderr.readline()
                m = re.fullmatch(rb'Forwarding http://127\.0\.0\.1:(\d+) -> 127\.0\.0\.1:(\d+) \("echo"\)\n', line)
                assert m and int(m[2]) == remote_port and int(m[1]) != remote_port, line
                endpoint = ("127.0.0.1", int(m[1]))
                with socket.create_connection(endpoint, timeout=15) as idle, \
                     socket.create_connection(endpoint, timeout=15) as stream:
                    data = bytes(range(256)) * 128
                    stream.sendall(data)
                    stream.shutdown(socket.SHUT_WR)
                    result = bytearray()
                    while chunk := stream.recv(8192):
                        result.extend(chunk)
                    assert result == data, f"{provider} received {len(result)} of {len(data)} bytes"
                    idle.sendall(b"ready")
                    with idle.makefile("rb") as reader:
                        assert reader.read(5) == b"ready"
                    proc.terminate()
                    assert proc.wait(timeout=6) == 0
                try:
                    with socket.create_connection(endpoint, timeout=1):
                        raise AssertionError("forwarder still listening after SIGTERM")
                except ConnectionRefusedError:
                    pass
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                if proc.returncode:
                    print(proc.stderr.read().decode())
    for _ in range(50):
        procs = sp.check_output(["podman", "top", cid, "args"])
        if b"TCP-CONNECT:" not in procs and b"nc -w" not in procs:
            break
        time.sleep(0.2)
    else:
        raise AssertionError(f"relay still running after shutdown: {procs!r}")


def exercise_both(binary, workspace, ssh_cid, project, env, remote_port, socat):
    exercise(binary, workspace, "sandbox", ssh_cid, project, env, remote_port, socat)
    # Preserve Podman's normal rootless storage while isolating sshpod and Git.
    local_env = dict(env, XDG_DATA_HOME=os.environ.get("XDG_DATA_HOME",
                         os.path.expanduser("~/.local/share")))
    name = f"sshpod-{workspace}-local"
    assert sp.run(["podman", "container", "exists", name]).returncode == 1
    try:
        sp.run([binary, "provider", "add", "local", "--type", "local"], cwd=project,
               env=local_env, check=True, timeout=15)
        sp.run([binary, "up", workspace, "--provider", "local"], cwd=project,
               env=local_env, check=True, timeout=90)
        info, = json.loads(sp.check_output(["podman", "inspect", name]))
        exercise(binary, workspace, "local", info["Id"], project, local_env, remote_port, socat)
    finally:
        found = sp.run(["podman", "container", "inspect", name], capture_output=True)
        if found.returncode == 0:
            entry, = json.loads(found.stdout)
            labels = entry["Config"]["Labels"]
            if (labels.get("sshpod.managed"), labels.get("sshpod.workspace"),
                labels.get("sshpod.provider")) == ("true", workspace, "local"):
                sp.run(["podman", "rm", "-f", entry["Id"]], check=True, stdout=sp.DEVNULL)
