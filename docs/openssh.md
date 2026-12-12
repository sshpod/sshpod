# OpenSSH and editor access

Use `sshpod ssh` for a shell in any running workspace. For an OpenSSH client
or an editor with Remote SSH support, the workspace must also have a running
SSH server. Configure the server's login user, authorized keys, and persistent
host keys in your image or project setup. It can listen on container loopback.
The container also needs `socat` or BusyBox `nc` for the stdio relay.

The relay requires an observed separate container network namespace. Both
`ssh-proxy` and `ssh-config --check` reject host networking, namespace-path
joins, container or pod joins, and unavailable network observations before starting
the probe or relay. This applies to local and SSH providers at every port.
With host networking, services listen on the Podman host directly; over SSH,
the relay would reach the remote host's own loopback and could connect to its
SSH daemon. Use direct reachability or a separately configured SSH tunnel.
With a local provider, the relay would reach this host's own loopback.
Joined containers share another network namespace, so sshpod cannot relay safely.
Named Compose networks and other isolated networks remain usable.

`--port` changes only the relay destination; it neither configures an SSH
daemon nor publishes a port. Provider `sshArgs` port settings are independent.
Unchecked `ssh-config` still prints configuration, but the generated entry
cannot relay to a host-network workspace. Ordinary `sshpod ssh` and
`sshpod exec` use Podman exec and remain available.

```sh
sshpod up demo --provider vm
sshpod ssh-config demo --provider vm --port 2222 --user developer --check
```

Place the printed `Host` entry in the OpenSSH configuration used by your client.
The entry uses the absolute binary path, so your editor can connect even when
its PATH differs from your shell's. Regenerate the entry if you move the
binary or an upgrade removes the referenced executable. The optional `--check`
verifies that the running workspace's relay receives an SSH identification line
before printing the entry. It uses non-interactive SSH on providers and stops
after 30 seconds. It does not authenticate as the container user. Connect using the printed host entry.

```sh
ssh demo.vm.sshpod
```

Use the alias exactly as printed in the `Host` line. Regenerate entries for
targets with dots or underscores in their names. Use the same alias in your editor. OpenSSH performs authentication and host-key
verification with your regular client settings. The container daemon stays
responsible for those checks, and the project should retain its keys across a
rebuild. This connection requires a running workspace.

Run `cargo test --locked --test workspace_session ssh_config::` to verify entry
generation and the transport's loopback destination with local fixtures.
