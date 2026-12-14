# OpenSSH and editor access

## Client agent in workspace commands

`sshpod ssh` and `sshpod exec` can use your client agent without an SSH server
in the image. First create the workspace with `up --forward-agent`, or replace
an existing container with `rebuild --forward-agent` (this discards its
writable layer). Pass `--forward-agent` to a session or set `forwardAgent: true`
in the provider's user configuration. No repository key enables this feature.
Use `--no-forward-agent` to override the provider default. A disabled session
unsets `SSH_AUTH_SOCK` unless you supply it with `--env` or `--env-file`.
Do not combine an explicit socket assignment with forwarding.

Only an explicit `--forward-agent` on `up`, `rebuild`, or `ssh --start` forwards
to pending container startup hooks and the dotfiles installer. On attach, a
provider default forwards to the shell but unsets `SSH_AUTH_SOCK` for the
repository's `postAttachCommand`; pass `ssh --forward-agent` to grant that hook
access too. A `--recover` session forwards like an ordinary session; it runs
no hooks and locates the mount from the container, not the configuration.
Image builds, Feature installation, host initialization,
source checkout, probes and port forwarding do not receive the relay. Existing
provider-side access (including agent forwarding through provider `sshArgs`)
is independent. See [Compose workspace agent forwarding](compose.md#workspace-access-and-permissions)
for how to add the workspace agent mount at creation.

The client needs a responsive agent and a real, user-owned, mode-0700
`XDG_RUNTIME_DIR`. An SSH provider needs the same permissions on `/run/user/<uid>`,
remote Unix socket forwarding enabled, and Python 3 for safe socket handling.
There is no temporary-directory fallback. The relay allows only identity
listing and signing; keys added with destination constraints (`ssh-add -h`)
sign anything through it, because it connects to your agent as a local client. Each invocation gets a different socket under
`/run/sshpod-agent`; trust **all** processes in the workspace while it is live.
Opting out in one session does not invalidate a concurrent session's socket.
Even with forwarding disabled, repository mounts cannot target `/run/sshpod-agent`,
`/var/run/sshpod-agent`, or their ancestors or descendants. Repository bind
sources can already expose host paths; restrictions on sources reaching the
agent or runtime directory are future work.

The bind uses private relabeling on SELinux hosts. If host policy forbids
connecting to the host socket, the agent operation fails; sshpod does not add
`label=disable`. This path has not been live-tested on an enforcing host.

To run the optional end-to-end test with a disposable key, run
`sh tests/live/agent.sh /absolute/path/to/sshpod` (append an SSH host alias
to test a remote provider). It requires an existing private runtime directory,
a working provider, and access to build the test image.

## Connecting to an in-container SSH server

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
