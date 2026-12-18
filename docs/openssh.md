# OpenSSH and editor access

## Client agent in workspace commands

`sshpod ssh`, `sshpod exec`, and `sshpod pull` can use your client agent without an SSH server
in the image. First create the workspace with `up --forward-agent`, or replace
an existing container with `rebuild --forward-agent` (this discards its
writable layer). Pass `--forward-agent` to a session or `pull`, or set `forwardAgent: true`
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
or an editor with Remote SSH support, sshpod starts OpenSSH over stdio by default. Use `--port` to relay to an SSH
server already listening inside the container.

### Start OpenSSH over stdio

Install `openssh-server` in the workspace image and add your client public key
to the login user's `~/.ssh/authorized_keys`. By default, each connection
starts `sshd -i` as the workspace session user and carries SSH directly over
the container's standard input and output. This mode needs no background
daemon, `socat`, BusyBox `nc`, or listening TCP port. It works with
`--network=host` on both local and SSH providers. OpenSSH handles SFTP and
client agent forwarding. Add `--forward-agent` to enable forwarding in the
generated host entry. [OpenSSH server manual](https://man.openbsd.org/sshd.8)

The generated server configuration passes resolved `remoteEnv` assignments
to authenticated sessions via OpenSSH `SetEnv`. Reference a container variable
with `${containerEnv:NAME}` in `remoteEnv` to pass it to this transport.
OpenSSH chooses the login shell from the account, and shell startup files can
still override environment values. The `--sshd-config` and `--port` transports
use the environment configured by their server administrator. The embedded
`--sshpod-agent` server inherits the container environment and applies
`remoteEnv` through its process environment.

The generated stdio server stages single-line assignments over a separate
private stream and removes the configuration when the session closes.
An SSH provider may open a second connection for staging. Use key-based
authentication or connection sharing to avoid a second password prompt.
The temporary directory is private and normally lives in `/dev/shm`, the
tmpfs Podman gives every container, so resolved values never reach a disk.
When `/dev/shm` is full or absent, sshpod stages the file under `/tmp`
instead of refusing the connection, because a login is most needed when the
workspace is in trouble. If `/tmp` is not a tmpfs either, each connection
prints a warning that the resolved `remoteEnv` values rest on the container's
disk until the session closes. A container killed during such a session can
leave that file behind until it is rebuilt. Free space in `/dev/shm`, or mount
a tmpfs at `/tmp` with
`"mounts": ["type=tmpfs,destination=/tmp,tmpfs-mode=1777"]`, to keep the
values in memory. Use workspace secret files for sensitive data.

The launcher uses the workspace's resolved `HOME`, `XDG_STATE_HOME`, and `PATH` to
start the server, so an existing host-key volume remains in use. The encoded
environment is bounded to 120 KiB. Quote or backslash escapes require the
OpenSSH 8.7+ parser. Because OpenSSH splits configuration files at literal
newlines, stdio skips multiline assignments and warns with each variable's
name. `check` and `up` also warn when they find literal or resolved multiline
values. Use the embedded transport for multiline non-sensitive values and workspace
secret files for sensitive data.

```sh
sshpod up demo --provider vm
sshpod ssh-config demo --provider vm --authorize-key ~/.ssh/id_ed25519.pub --check
```

By default sshpod uses public-key authentication and generates an Ed25519 host
key in `${XDG_STATE_HOME:-$HOME/.local/state}/sshpod-sshd` on the first
connection. To keep the same host identity across rebuilds, add a named
volume at that directory. For example, for a workspace user named `developer`
with the default state directory, add this to `devcontainer.json`.

```json
{
  "mounts": [
    "type=volume,source=demo-sshd-state,target=/home/developer/.local/state/sshpod-sshd"
  ]
}
```

The session user must own and be able to write to the mounted directory.
Keep its parent directories under trusted control. If the image uses a
different home directory or sets `XDG_STATE_HOME`, adjust the mount target
accordingly.

Use `--sshd-config /etc/ssh/workspace_sshd_config` to supply a custom
configuration at an absolute path inside the container. In that mode the
configuration and its host keys must be readable by the workspace session user,
and the project manages their persistence. The generated proxy command always
includes `--stdio` for this transport. [OpenSSH server configuration manual](https://man.openbsd.org/sshd_config.5)

### Optional embedded SSH fallback (`--sshpod-agent`)

Native OpenSSH `--stdio` remains the default, zero-agent path. For minimal
Linux images that do not install `openssh-server`, pass `--sshpod-agent` to
`sshpod ssh-config`:

```sh
sshpod up demo --provider vm
sshpod ssh-config demo --provider vm --sshpod-agent --authorize-key ~/.ssh/id_ed25519.pub --check
```

`sshpod` pins the [`sshpod-agent`](https://github.com/sshpod/agent) release
(`0.1.3`, static Linux musl `x86_64` and `aarch64`), verifies `SHA256SUMS`,
the archive digest, and the extracted ELF binary digest on the client, caches
the verified binary on the client and provider host, detects the container
architecture (`uname -m`, falling back to `podman image inspect`), and stages
it on demand into a session-user `0700` directory inside the container
(`${XDG_STATE_HOME:-$HOME/.local/state}/sshpod-agent`, private
`XDG_RUNTIME_DIR`, or an unpredictable ephemeral tmpfs cleaned up on exit and
signals). Unverified binaries are never downloaded from inside the container.
For air-gapped environments or internal mirrors, configure
`sshpodAgent.releaseDir` or `sshpodAgent.releaseBaseUrl` in `config.yaml`;
both still enforce the pinned SHA-256 verification.

`--sshpod-agent` uses the exact same Host alias (`<workspace>.<provider>.sshpod`),
`~/.local/state/sshpod-sshd/ssh_host_ed25519_key`, and `~/.ssh/authorized_keys`
contract as native `--stdio`, so switching a workspace between `--stdio` and
`--sshpod-agent` preserves `known_hosts` verification and Herdr reconnects.
Interactive shells and `exec` start natively in `SSHPOD_WORKSPACE_FOLDER`, and
SFTP, agent forwarding (`--forward-agent`), local `-L` forwarding, and
`--network=host` work without a listening port or background daemon.
`sshpod-agent` accepts Ed25519, RSA, and NIST ECDSA public keys (`sk-*`
security keys are rejected before writing `authorized_keys`).

To run the optional live Podman companion test locally:
`python3 tests/live/companion.py /absolute/path/to/sshpod`.

### Relay to a running SSH server

Pass `--port 22` to relay to port 22 on container loopback.
Configure the listening daemon, login user, authorized keys, and persistent
host keys in your image or project setup. The container also needs `socat`
or BusyBox `nc`.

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
`--port` conflicts with `--stdio` and `--sshd-config`. The loopback transport
requires an isolated network even when you generate the entry offline. Ordinary `sshpod ssh` and
`sshpod exec` use Podman exec and remain available.

```sh
sshpod up demo --provider vm
sshpod ssh-config demo --provider vm --port 2222 --user developer --check
```

### Use the host entry

By default, `sshpod ssh-config` writes the workspace and provider's `Host`
entry to `~/.ssh/sshpod`. Re-running it updates the entry in place and
keeps omitted connection settings, including the login user, agent
forwarding, and server transport. Changes to existing options are reported.
Add this line near the top of `~/.ssh/config` once.

```sshconfig
Include ~/.ssh/sshpod
```

sshpod leaves `~/.ssh/config` untouched and prints an Include hint when it
cannot find a matching active directive there. New directories use mode
`0700`, and sshpod replaces the managed file atomically with mode `0600`.
Keep the destination in a trusted directory. sshpod refuses symlinks at the
file, its immediate parent, and within `~/.ssh`.

If your client config already has `Include ~/.ssh/config.d/*`, set a
top-level default in `~/.config/sshpod/config.yaml` (or
`$XDG_CONFIG_HOME/sshpod/config.yaml`).

```yaml
sshConfigPath: ~/.ssh/config.d/sshpod
```

Use an absolute path or a path starting with `~/` in YAML. An explicit
`--file PATH` also accepts paths relative to the current directory. A
successful write with `--file` remembers that absolute destination for the
workspace and provider. If you used `--file` before this feature, pass it
once when updating the entry to remember the destination. An explicit
`--file` selects that file. When the destination has no entry, it inherits
settings from the previously selected entry and reports the earlier copy.
Remove either copy explicitly with `--remove --file PATH`.
Use `--stdout` to generate a fresh raw `Host` entry for scripts.

A workspace with one recorded target reuses its provider when
`--provider` is omitted. If several targets have entries, specify the
provider. For a new entry, sshpod uses the configured provider selection,
OpenSSH stdio, and `ForwardAgent no`.

```sh
sshpod ssh-config demo --provider vm --forward-agent
sshpod ssh-config demo --provider vm --no-forward-agent
sshpod ssh-config demo --provider vm --stdio
```

Use `--port PORT` to switch to a loopback relay, `--sshpod-agent` to
select the embedded server, and `--stdio` to select native OpenSSH with
the default server configuration. Supply `--sshd-config PATH` to use a
custom native server configuration.

Run `sshpod ssh-config demo --provider vm --remove` to remove the entry
without deleting the workspace. Both `sshpod delete` and
`sshpod delete --purge` also try the remembered, configured, or default file.
Supply `--file` to remove an entry from another file. Specify the provider
if the workspace binding has already been deleted.

### Refresh after moving or upgrading sshpod

sshpod uses the absolute path from the invocation or the first executable
on `PATH` when it identifies the running binary. This preserves stable
symlinks and lets an editor connect with a different `PATH`. If neither
path fits, sshpod uses the running executable's path.

```sh
sshpod ssh-config --refresh
sshpod ssh-config --refresh --file ~/.ssh/config.d/sshpod
```

Refresh covers `sshConfigPath` or `~/.ssh/sshpod` and each remembered file.
Use `--file` for an individual file, including older custom files sshpod
has yet to remember. It updates the executable token in every marked entry,
preserves connection settings and surrounding text, and writes each file
atomically. Start sshpod through its stable symlink or
its normal `PATH` entry before refreshing. If a marked entry is ambiguous
or its proxy uses unsupported shell syntax, sshpod reports the error and
leaves that file untouched. Legacy unmarked snippets are user-managed.

### Check a workspace or verify an entry

```sh
sshpod ssh-config demo --provider vm --check
sshpod ssh-config --verify demo --provider vm
```

`--check` probes the banner before writing or printing an entry. Both
`--check` and the authorization flags try to detect the workspace session
user when the entry has no recorded `User` and `--user` is omitted. If the
lookup fails, OpenSSH uses its configured login name.
With neither `--check` nor an authorization flag, a write operates offline.

`--verify` reads the recorded entry and checks that its ProxyCommand
executable is available and executable. It uses the running sshpod
binary to probe the saved target with non-interactive provider SSH. It
checks the native or loopback SSH banner and, for the default stdio and
embedded servers, the session user's authorized keys when applicable.
The native stdio probe uses existing host keys and the container's
environment without staging a session environment. For the embedded
server, verification checks workspace access and keys and skips the
banner because running the server requires staging it. These probes
leave the SSH configuration, workspace resources, and authorized keys
untouched. Full client login, including OpenSSH's host-key and identity
selection, is exercised by connecting to the alias.

If `delete` cannot remove the managed OpenSSH entry, it reports a `warn`
diagnostic on stderr, subject to `SSHPOD_LOG_LEVEL`. The workspace deletion
still succeeds.

### Authorize client public keys

Use `--authorize-key PATH` for a local OpenSSH public-key file, or
`--authorize-agent` for all public keys listed by the local SSH agent. You can
repeat `--authorize-key` and combine the two flags. sshpod validates the keys
on the client and installs them as the workspace session user in
`$HOME/.ssh/authorized_keys` and use that account's login name for a missing
`User` in the entry, including with `--stdout`. An explicit `--user` overrides
a saved login name. If the entry selects a different user, configure that
user's keys separately.
If your server uses a custom `AuthorizedKeysFile`, configure that file in
the workspace.

The installer merges keys with existing entries, preserves their options, sets
directory and file permissions to 0700 and 0600, and refuses symlinks at
`~/.ssh` or `~/.ssh/authorized_keys`. Keep the home directory and its
parents under trusted control. Authorization works on local and SSH
providers. Add `--check` to verify the server before installation and use
BatchMode for the provider.

After a successful installation sshpod confirms how many distinct keys it
sent and where they came from, for example
`Authorized 2 public keys from the local SSH agent for workspace "demo" on provider "vm"`.
The line appears even when the managed entry itself is unchanged and reported
as `Kept`, such as after a rebuild. Keys the workspace already had are counted
too: the line states what is authorized now, and never prints key material.
With `--stdout` it goes to standard error, so standard output holds only the
entry.

When a managed entry uses the default stdio server or `--sshpod-agent`,
`up` after creating a container and `rebuild` check the session user's key
file and print a reauthorization command when it is empty or missing. Keys
installed in the discarded container layer need to be authorized again.
The warning uses the remembered, configured, or default managed file.
For an older entry in a separate file, include its `--file` path when
running the authorization command.
`ssh-config --check` checks this default file when the login account matches
the workspace session user. The recovery command preserves the entry's
login user and agent forwarding settings. Use `--authorize-key PATH` if you
keep the key in a file, or `--authorize-agent` for identities already loaded
into your SSH agent.

```sh
sshpod ssh-config demo --provider vm --authorize-agent --check
```

### Connect

Connect using the alias shown in the confirmation.

```sh
ssh demo.vm.sshpod
```

Use the alias exactly as shown in the confirmation. Regenerate entries for
targets with dots or underscores in their names. Use the same alias in your editor. OpenSSH performs authentication and host-key
verification with your regular client settings. This connection requires a
running workspace.

Run `cargo test --locked --test workspace_session ssh_config::` to verify entry
generation and both transports with local fixtures.
