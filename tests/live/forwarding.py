"""Live TCP forwarding checks for the disposable OpenSSH/Podman fixture."""

import json
import os
import re
import select
import socket
import subprocess as sp
import time


# The first byte selects a behavior, allowing the test to observe EOF in
# either direction of a TCP connection independently.
STREAM_SERVER = """
import socketserver, sys, time
class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        conn = self.request
        first = conn.recv(1)
        if first == b'?':
            while conn.recv(4096):
                pass
            time.sleep(3)
            conn.sendall(b'done')
        elif first == b'~':
            conn.sendall(b'ready')
            while conn.recv(4096):
                pass
            time.sleep(45)  # keep the upstream socket open after client EOF
        elif first == b'!':
            conn.sendall(b'bye')
            conn.shutdown(1)
            while conn.recv(4096):
                pass
        else:
            conn.sendall(first)
            while chunk := conn.recv(8192):
                conn.sendall(chunk)
class Server(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True
Server(('127.0.0.1', int(sys.argv[1])), Handler).serve_forever()
"""


def exercise(binary, workspace, provider, cid, project, env, remote_port, socat):
    # The service binds only inside this container. No Podman ports are published.
    if socat:
        server = ["python3", "-uc", STREAM_SERVER, str(remote_port)]
    else:
        server = ["busybox", "nc", "-lk", "-p", str(remote_port), "-s", "127.0.0.1", "-e", "/bin/cat"]
    sp.run(["podman", "exec", "-d", cid, *server], check=True, stdout=sp.DEVNULL)
    args = [binary, "forward", workspace, "--provider", provider]
    if socat:
        args.extend(["--close-wait", "6"])
    else:
        bad = sp.run(args + ["--close-wait", "6"], cwd=project, env=env,
                     capture_output=True, timeout=15)
        assert bad.returncode and b"install socat" in bad.stderr, bad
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
                    if socat:
                        with socket.create_connection(endpoint, timeout=15) as delayed:
                            delayed.sendall(b"?")
                            delayed.shutdown(socket.SHUT_WR)
                            with delayed.makefile("rb") as reader:
                                reply = reader.read()
                            assert reply == b"done", "response lost after client half-close"
                        with socket.create_connection(endpoint, timeout=20) as finished:
                            finished.sendall(b"!")
                            with finished.makefile("rb") as reader:
                                assert reader.read(3) == b"bye"
                                started = time.monotonic()
                                assert reader.read(1) == b""
                                assert time.monotonic() - started < 10, "service-first EOF exceeded close wait"
                    idle.sendall(b"~" if socat else b"ready")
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
