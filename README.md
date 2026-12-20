<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/banner-light.svg">
    <img alt="sshpod — Podman development workspaces, locally or over SSH" src="docs/banner-light.svg" width="760">
  </picture>
</p>

[![Documentation](https://img.shields.io/badge/docs-www.sshpod.com-0B6FD1)](https://www.sshpod.com)
[![CI](https://github.com/sshpod/sshpod/actions/workflows/ci.yml/badge.svg)](https://github.com/sshpod/sshpod/actions/workflows/ci.yml)
[![codecov](https://codecov.io/github/sshpod/sshpod/graph/badge.svg?token=29EBUDHTAW)](https://codecov.io/github/sshpod/sshpod)
[![Crates.io](https://img.shields.io/crates/v/sshpod.svg)](https://crates.io/crates/sshpod)
[![License](https://img.shields.io/crates/l/sshpod.svg)](https://github.com/sshpod/sshpod/blob/develop/LICENSE)

# sshpod

sshpod is an early-stage Dev Container orchestrator for Podman development
workspaces running locally or on an existing Linux machine over SSH. It discovers
and interprets `devcontainer.json`, then creates and manages the corresponding
Podman workspace. It is a small, focused alternative to DevPod for developers who
only need these two execution targets.

Full guides and CLI documentation are available at [www.sshpod.com](https://www.sshpod.com).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/architecture-light.svg">
    <img alt="sshpod architecture: single Rust CLI orchestrating local rootless Podman or remote Linux hosts over system OpenSSH, with TCP port forwarding" src="docs/architecture-light.svg" width="760">
  </picture>
</p>

[D2 source for the architecture diagram](docs/architecture.d2)

The development branch supports persistent, interactive workspaces on a local
or SSH provider. The commands below describe this checkout. Install from source
to try them before the next release.

## Quick start with local Podman

Run these commands on a Linux machine with Git, Rust 1.89 or later, and Podman
working under your user account. Use a Git repository with a
`.devcontainer/devcontainer.json` that specifies an `image` or a supported Dockerfile
`build`. If you need a project to try, use the [bundled Rust example](#build-the-rust-example).

![Local workflow from provider registration and Git clone to container shell and cleanup](docs/local-workflow.svg)

### 1. Install sshpod and register a local provider

From this sshpod checkout, install the CLI and create a provider named `local`.

```sh
cargo install --path . --locked
podman info
sshpod provider add local --type local
sshpod provider list
```

### 2. Clone the project and start its container

Replace the example URL with your repository URL. `myproject` is the workspace name
you choose. Run the first `up` from the project root so sshpod can associate the
workspace with that checkout.

```sh
git clone https://github.com/your-org/your-project.git myproject
cd myproject
sshpod up myproject --provider local
sshpod status myproject --provider local
```

Look for `running` in the `State` row. Use a different workspace name when
adding another project to the same provider.

Interactive `list` shows a table with one row per provider target, its
state, and the configured source. Interactive `status` shows the selected
target in more detail, and `provider list` shows the configured providers
in the same style. Narrow terminals can show the rows as labeled fields.
Redirected output keeps the formats used by scripts.

When setup is incomplete, `status` shows the command for the selected
provider. Use `up` to resume pending hooks and `rebuild` to recover an
interrupted replacement. Interactive output highlights the setup row in yellow.

`up`, `rebuild`, `down`, and `delete` report progress on stderr with ISO 8601
UTC timestamps, elapsed time, and color-coded levels in terminals. Successful
steps display `done` at notice severity. Set `SSHPOD_LOG_LEVEL` to `emerg`,
`alert`, `crit`, `error`, `warn`, `notice`, `info` (default), or `debug` to
set the verbosity. Redirected stderr and terminals with `NO_COLOR` display
plain labels. Git, Podman, and lifecycle output streams as it runs.

`up` exits after setup completes and leaves the container running for a later
`sshpod ssh`. It prints the workspace result on stdout and shows the command
to open a shell in interactive terminals.

### 3. Work inside the container

```sh
sshpod ssh myproject --provider local
```

Run `pwd` and `ls` in the shell to confirm you can see your project files. With the
default bind mount, edits to the project are visible in the local Git checkout.
Run `exit` to return to your host shell. To run one command without opening an
interactive shell, use `sshpod exec myproject --provider local -- pwd`.

### 4. Stop the workspace or remove the provider

`down` stops the container so you can resume it later with the same `up` command.

```sh
sshpod down myproject --provider local
```

When you are finished with the workspace, delete it before removing the provider.
Workspace deletion removes the container and its writable layer. The Git checkout
and named volumes stay on disk. Provider deletion removes its registration and
workspace bindings, so delete any other managed containers you no longer need
before deleting their provider.

```sh
sshpod delete myproject --provider local
sshpod provider delete local
sshpod provider list
```

### Dev Container configuration discovery

Discovery on both providers allows at most 64 KiB of UTF-8 workspace-relative
candidate names, counting one NUL terminator per name. SSH transfers relative
records, so the checkout prefix does not reduce this budget. Saved selections
undergo the same full discovery checks, including invalid-UTF-8 sibling refusal.
Candidate names are escaped and bounded when displayed.


sshpod checks `.devcontainer/devcontainer.json`, then `.devcontainer.json`, then
`.devcontainer/<folder>/devcontainer.json`. If several nested configurations are
available, an interactive terminal prompts for one. In scripts, select it with
`--config .devcontainer/rust/devcontainer.json`. sshpod saves the selection for the
workspace and provider. If no configuration is found, `up` reports the checked
locations and stops.

To start from a repository URL, run this from any directory:

```sh
sshpod up https://github.com/your-org/myproject.git --provider local
```

sshpod clones into the physical directory for
`$HOME/.local/share/sshpod/workspaces`. Use `--name`, `--ref`, or `--subdir`
to select a workspace name, Git revision, or repository subdirectory. You can
also use `sshpod up myproject --provider local --repo <git-url>`. Later starts
reuse the checkout. Run `sshpod pull myproject --provider local` to bring a
clean checkout up to date inside the running container. See
[Git URLs and refs](docs/git-ref.md) for requirements and checkout behavior.

[D2 source for the local workflow](docs/local-workflow.d2)

## Quick start with an SSH provider

Use an OpenSSH host, address, or alias for a Linux VM with Podman and Git.
SSH providers also require `timeout` and `head` (coreutils) for every
configuration load, including ordinary sessions without `--recover`. These
utilities and `find` must be available in `/usr/bin:/bin:/usr/sbin:/sbin`. If the
SSH login differs from your local username, use `--host user@address`.

```sh
sshpod provider add sandbox --type ssh --host sandbox

sshpod up https://github.com/your-org/myproject.git --provider sandbox
sshpod status myproject --provider sandbox
sshpod ssh myproject --provider sandbox
```

On the first start, sshpod clones the repository on `sandbox` and discovers the
Dev Container configuration there. The remote host needs read access to the
repository. The URL supplies the workspace name. Use `--name` to override it
or `--ref` to select a branch, tag, commit, or a pull or merge request ref such
as `refs/pull/123/head`. The clone uses the provider account's Git credentials.
`sshpod up --forward-agent` forwards into the workspace after checkout. For
private repositories, configure an SSH key for the Git host on the provider,
or use HTTPS with a Git credential helper there. From a local clone,
`sshpod up myproject --provider sandbox` can infer the URL from `remote.origin.url`.
A new checkout also initializes Git submodules over `http`, `https`, `ssh`, or
`git` URLs, without running hooks or downloading Git LFS content; see
[Git URLs and refs](docs/git-ref.md#submodules).
In a monorepo, add `--subdir services/api` to use that directory of the
checkout as the workspace root; see
[Workspace subdirectories](docs/git-ref.md#workspace-subdirectories).
Later starts reuse the remote checkout and its local edits. Run
`sshpod pull myproject --provider sandbox` to
[fast-forward a clean checkout](docs/git-ref.md#refresh-an-existing-checkout).

### Keep remote agents running

sshpod leaves a workspace running after a client disconnects. On a systemd
provider, enable lingering for the rootless Podman login account when
workspaces must outlive the last login session:

```sh
sudo loginctl enable-linger USER
```

This keeps the account's systemd user manager running after logout and starts
it at boot. Run it on the provider, replacing `USER` with the provider login
account. [loginctl manual](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html#enable-linger%20USER%E2%80%A6)

Use `"shutdownAction": "none"` in `devcontainer.json` for editor-managed
sessions, and `sshpod down` when you want to stop the workspace.

For persistent agent sessions inside the container, install `openssh-server`
and add the alias reported by [`sshpod ssh-config`](docs/openssh.md) to Herdr:

```sh
herdr machine add myproject.sandbox.sshpod
```

Herdr reconnects to the remote server and running panes after client loss.
Use the provider's SSH alias when the agents should run on the Podman host
itself. See [Herdr machine setup](https://herdr.dev/tui/docs/connecting-machines/#add-a-machine)
for remote setup and authentication.

### Recover after a provider reboot

By default, standalone workspaces stay stopped after a reboot. Run
`sshpod up myproject --provider sandbox` to start the existing container and
reuse its checkout and persistent data. A reboot clears tmpfs session secrets.
`up` republishes configured secret mappings, and files delivered by
`sshpod secret put` need to be sent again.

For optional automatic restart of standalone workspaces on a provider, add
`restart: unless-stopped` to that provider in the client configuration:

```yaml
providers:
  sandbox:
    type: ssh
    host: sandbox
    restart: unless-stopped
```

Enable the service on the provider as the rootless Podman user with
`systemctl --user enable podman-restart.service`, and enable lingering for
that account. Run `sshpod doctor --provider sandbox` to check enablement and
whether the installed unit's commands support the policy. The unit may name
Podman by its configured or resolved absolute path. Where the installed
unit starts only `always` containers, as before Podman 5.8.0, enabling the
service does not help and doctor does not suggest it. The setting applies on
creation or rebuild.

Workspaces created or rebuilt with both automatic restart and agent forwarding
keep their agent bind directory under `~/.sshpod-agent` on the provider so it
survives reboot. The forwarded connection still ends with the client session.
If an existing workspace was created with a runtime-directory bind, run
`sshpod rebuild myproject --provider sandbox --forward-agent` before removing
any boot-time workaround.

Upstream Podman 5.8.0 first included `unless-stopped` in the boot service's
startup filter. Earlier upstream units select only `always`, so these
workspaces stay stopped after reboot. Podman 5.8.0 and 5.8.1 can also leave
workspaces stopped after a clean shutdown of the service. Use 5.8.2 or later
for the upstream shutdown fix, or verify your distribution's unit with
`doctor`. Run `sshpod up` to recover stopped workspaces and reconcile automatic
secret delivery after boot. For standalone workspaces, `up` also runs
`postStartCommand` once for a start it detects from Podman. The first `up`
after upgrading can run the command for the current start if the client has
no completion record. Failed or interrupted hooks are retried on the next
`up`. Compose services use their own restart settings.
[Podman v5.7.1 unit](https://raw.githubusercontent.com/containers/podman/v5.7.1/contrib/systemd/system/podman-restart.service.in),
[v5.8.0 unit](https://raw.githubusercontent.com/containers/podman/v5.8.0/contrib/systemd/system/podman-restart.service.in),
[v5.8.2 unit](https://raw.githubusercontent.com/containers/podman/v5.8.2/contrib/systemd/system/podman-restart.service.in).

Provider SSH uses the system OpenSSH client. To reuse connections, opt in on
the provider's alias in your private `~/.ssh/config`:

```sshconfig
Host sandbox-vm
    ControlMaster auto
    ControlPath ~/.ssh/sshpod-%C
    ControlPersist 60s
```

Use a shared connection only for a trusted host. It keeps the original
connection's authentication and agent forwarding settings. Provider commands
default to a 10-second connect timeout and three unanswered keepalives at
15-second intervals. Use provider `sshArgs` to override these defaults.
SSH options, identities,
proxy jumps, and hostnames remain in `~/.ssh/config`; sshpod invokes the system
`ssh` command and does not implement or duplicate SSH configuration.

## Check, diagnose, and troubleshoot

### Runtime approval trust model

sshpod's runtime approval framework applies when creating or replacing a
standalone workspace container, preventing silent or unintended container
privilege elevation. Approval comes only from the client's provider configuration
or a temporary command-line grant. `pull` also checks provider grants, plus any
`--allow` grants given for that run, before updating a checkout. Repository
configuration, image metadata,
Features, and saved workspace checkpoints do not themselves grant approval.

`providers.<p>.allow` is only as trustworthy as the host account. Local
`initializeCommand` hooks run with the user's privileges and can modify sshpod's
configuration, including provider allow lists. Review `initializeCommand` in
untrusted repositories before running `up`. The approval gate does not isolate
the host or sshpod's configuration file from repository hooks.

Add an optional `allow` sequence to a provider in
`$XDG_CONFIG_HOME/sshpod/config.yaml` (or `$HOME/.config/sshpod/config.yaml`):

```yaml
providers:
  local:
    type: local
    allow: [selinux-label-disable, "cap-add:NET_RAW"]
  vm:
    type: ssh
    host: vm
    allow: [host-network]
```

Provider grants apply to every workspace using that provider. Alternatively,
repeat `--allow <SETTING>` on `up`, `rebuild`, or `pull`, always with an
explicit `--provider`:

```sh
sshpod up demo --provider vm --allow selinux-label-disable --allow seccomp-unconfined
sshpod rebuild demo --provider local --allow selinux-label-disable
sshpod up demo --provider local --allow cap-add:NET_RAW
```

The command uses the union of that provider's grants and the one-run grants.
One-run grants expire with the command and are never saved. `ssh --start` uses
provider grants only. Grants do not change creation fingerprints. Revoking a
grant does not affect an existing container until rebuild; resuming an existing
container needs no new approval. Interrupted rebuild rollback and cleanup also
restore existing state without new approval.

Capability additions and security-option relaxations are executable with approval in image and Dockerfile
workspaces. `check` reports `Requires approval: <identifier>` or
`Approved by provider "<name>": <identifier>`, including when a separate
`--userns` value still needs provider resolution. Literal host networking needs
`host-network` approval. A small vetted list of raw `runArgs` options
needs separate `raw-run-args` approval.

Accepted identifiers are `host-network`, `raw-run-args`, `selinux-label-disable`,
`seccomp-unconfined`, `apparmor-unconfined`, and `cap-add:<CAPABILITY>`.
Fixed identifiers are case-sensitive; capability names accept either case and
an optional `CAP_` prefix, and normalize to uppercase without the prefix.
Duplicates collapse. Unknown names, whitespace, Unicode, wildcards, comma
lists, and entries longer than 64 bytes are rejected.

Features can request `init`, `capAdd` and `securityOpt`. sshpod merges
these with the project's settings using the specification's property rules
rather than letting the project override a Feature: `init` is enabled when
either side enables it, so a project `"init": false` does not cancel a
Feature's `true`, and capability additions and security options form
canonical unions. After the Feature build, and before any user-mapping probe,
saved checkpoint, rebuild journal or container change, sshpod checks the
complete merged request against the grants the command started with. A
Feature can never grant approval or select `raw-run-args`. A denial leaves
no candidate container, and a running container keeps running. The Feature
installers have already run by then: build-time code is not gated by runtime
approval. A grant is per client and provider, not per source, so
`cap-add:NET_RAW` covers that capability whether the project or a Feature
requests it. `up` and `rebuild` print
`Feature "<id>" requests runtime settings: ...` for each requesting Feature.
For standalone workspaces, failed Feature builds report a diagnostic summary
in the command error and in `sshpod logs`. The summary can identify a declared
Feature when the builder reports its installer failure. sshpod keeps raw
builder output private at every log level because it may contain Feature options.
The Feature builder copies only some manifest properties into the label, so
before the build sshpod also reads each local Feature's staged
`devcontainer-feature.json` as JSONC, with repeated keys rejected, and
fails on the same unsupported runtime properties, such as `waitFor`,
`initializeCommand`, `mounts`, `entrypoint`, lifecycle hooks,
`containerUser` or `privileged: true`. A local dependency must be declared by
the project. An indirect OCI dependency can instead be pinned by the
`devcontainer-lock.json` (or `.devcontainer-lock.json` for a dotfile
configuration). When the lockfile exists, it must include every directly
declared OCI Feature. The Dev Container CLI verifies the complete lockfile in
frozen mode. sshpod applies the same runtime approval policy to direct and
indirect Features. Descriptive and build-time fields such as `version`,
`options` and `containerEnv` are
accepted, and keys outside the metadata vocabulary, such as `$schema`, are
ignored. An OCI Feature's manifest is not read: properties the builder omits
from its label are not applied. sshpod records the Feature settings it
applied in a container label, so a resumed container, which is not rebuilt,
reports them as in effect; a container without that record reports only the
project's settings. For local Features, `check` reads
`devcontainer-feature.json` with the same rules, reports runtime requests
and identifies the grants they require. It reports any dependency missing
from both the project declarations and the verified OCI lockfile. OCI Features appear as
`Feature "<id>": runtime metadata unresolved`, because their metadata is
known only after the build.
`provider list`, including JSON output, shows each
provider's grants.

Standalone workspaces apply `remoteEnv` from local Feature manifests and
attributed Feature entries in the built image's `devcontainer.metadata`.
In installation order, each Feature can replace or remove a base-image
default or an earlier Feature's entry. Project `remoteEnv` takes precedence,
followed by session `--env-file` and `--env` settings. A `null` value removes
a name. Feature metadata cannot set `SSHPOD*`, `REMOTE_CONTAINERS` or
`SSH_AUTH_SOCK`. Feature templates can read container environment values
with `${containerEnv:NAME}`. Provider environment references (`${localEnv:NAME}`
and `${env:NAME}`) are rejected.

sshpod checks the inherited metadata on the created container against a
digest of the verified build label. Hooks, sessions and `pull` read defaults
from that container. The Dev Container CLI omits `remoteEnv` from Feature
entries it generates, so sshpod carries the verified local manifest values
in the build's private project metadata. OCI Feature values are available
only if the builder includes the property in a verified Feature entry.
Feature environment values become image metadata. Use managed secrets for
credentials.

Privileged execution and capability additions `ALL` and `SYS_ADMIN` are always
rejected, even with an attempted grant. Every `--privileged` argument is rejected,
including `--privileged=false`; the property `"privileged": false` requests
nothing. Supported `init` and `keep-id` modes need no approval. Security
option support is limited to exact individual tokens: `label=disable`,
`seccomp=unconfined`, `apparmor=unconfined`, and the standard hardening option
`no-new-privileges`. Commas, whitespace, bundled values, prefixes, and host-file
paths are rejected. `label=disable` is intended for extra mounts that
cannot be relabeled; the default workspace mount already uses shared relabeling.
It disables SELinux label separation for the entire container. It does not skip
the default mount's `relabel=shared` or its source guard. Repository bind mounts
are outside the approval policy: a provider-wide `selinux-label-disable` grant
applies to every workspace on that provider, including `--repo` checkouts.
`no-new-privileges` needs no grant, but can prevent tools that depend on setuid
or file capabilities from working.
Rootless capabilities remain constrained by the user namespace and cannot grant
privileges beyond the launching user. Approval promises neither host-root
authority nor that a workload will succeed. If a provider's Podman runs rootful,
approval does not imply user-namespace confinement.

This policy does not cover Compose service settings in the compose file,
repository bind mounts, `initializeCommand`, Feature install scripts, or
clone-time Git behavior. Host initialization still executes repository code,
and Feature installers execute build-time code. Review repositories before
running them. Compose requires separate policy work before any broader guarantee;
`check` explicitly reports this coverage boundary.
A Compose file can add capabilities, and sshpod does not inspect or block those
keys. Top-level Dev Container `capAdd` and Features remain unsupported with
Compose.
Compose-file networking is outside this approval policy. Compose `runArgs`
remain rejected; relay guards still inspect the actual container network.

Older versions reject provider entries containing `allow`, causing commands
that load configuration to fail until the key is removed. Empty lists are
omitted when sshpod saves configuration; existing configurations without grants
retain their serialized form.

A failed managed OpenSSH entry cleanup after `delete` is a `warn` diagnostic
on stderr and follows `SSHPOD_LOG_LEVEL`. See
[OpenSSH entries](docs/openssh.md#refresh-or-verify-entries).

The `monitor` help lists a five-second default sampling interval and a 90%
default for memory, CPU, disk, and inode pressure thresholds.

### Troubleshooting commands

Use these read-only commands to check a host and checkout before the first
start or inspect a failed provisioning attempt.

```sh
sshpod doctor --provider sandbox            # Podman, rootless mode, subordinate IDs, SELinux, SSH and checkout tools
sshpod check --provider sandbox             # Dev Container compatibility plus provider readiness
sshpod status myproject --provider sandbox  # state, checkout, Git ref, subdirectory and pending setup
sshpod logs myproject --provider sandbox    # timeline of the latest up or rebuild
```

Provider readiness reports the optional Dev Container CLI for Feature builds
and Python 3 for `delete --purge`. A missing optional tool shows `skip`.

For more detail during a startup attempt, run `up` with debug logging. This
can build and start the workspace.

```sh
SSHPOD_LOG_LEVEL=debug sshpod up myproject --provider sandbox
```

| Symptom | What to do |
| --- | --- |
| A lifecycle hook or dotfiles installer failed | Fix the cause, then run `up` again (or `ssh --start`) to resume at the pending step. |
| `apt-get` reports `Unable to mkstemp /tmp/apt.sig.*` after a multi-Feature build | Check the [/tmp permissions workaround](#tmp-permissions-after-multi-feature-builds). |
| A non-root hook cannot write under a named volume's parent directory | See [named volumes under non-root home directories](#named-volumes-under-non-root-home-directories). |
| `up` reports changed creation settings | Restore the previous settings or apply the changes with `rebuild` for a standalone container. For Compose, follow the [replacement workflow](docs/compose.md). |
| `doctor` fails `Subordinate UIDs` or `Subordinate GIDs` | Rootless Podman has no ID range for the provider user. Ask the administrator to add ranges to `/etc/subuid` and `/etc/subgid` (or the identity service), install `newuidmap` and `newgidmap`, then run `podman system migrate`. See [runtime checks](docs/preflight.md#runtime-checks). |
| Checkout reads or hooks fail with `Permission denied` on an SELinux host | Run `doctor --provider <name>` to see the SELinux mode; `enforcing` is expected and handled by the default mount's [shared relabeling](#runtime-support), while `permissive` hides denials until SELinux enforces. For an image/Dockerfile workspace using the default mount, run `sshpod rebuild <workspace> --provider <name>` once to acquire shared relabeling. If using explicit mounts, configure their labels yourself. Back up anything needed from the old container's writable layer before rebuilding. |
| A legacy container warns that its fingerprint is missing | Run `sshpod rebuild <workspace> --provider <name>` to record creation settings and acquire the corrected default mount. Resuming the legacy container does not change its mount. |
| The default mount refuses to relabel a source directory | Use a project subdirectory outside protected system trees. An explicit `workspaceMount` for an image/Dockerfile workspace makes you responsible for the mount and its labeling. |
| A rebuild was interrupted | Run the same `rebuild` command again to restore the original container or finish the replacement. |
| A command reports that a workspace or provider is busy | Another sshpod command is using that target or provider. Wait for it to finish, then retry. See [concurrent operations](#concurrent-operations). |
| The SSH host is unreachable | Run `doctor --provider <name>`. `status` and `logs` still show the saved details offline. |
| A project uses unsupported settings | Run `check` to see which settings fail static compatibility checks before starting. |

See [provider readiness](docs/preflight.md), [provisioning logs](docs/workspace-logs.md),
and [lifecycle progress](docs/progress.md) for details.

#### /tmp permissions after multi-Feature builds

Rootless Podman 5.8.11 on Fedora 44 was reported to change the image's
`/tmp` mode from `1777` to `0755` during the second Feature's build mount.
The same build on rootless Podman 5.4.2 on Debian 13 retained mode `1777`.
A later Feature or an `apt-get update` lifecycle hook can fail when the
unprivileged `_apt` account cannot write temporary files. Non-root sessions
can also lose write access to `/tmp`. [Version comparison](https://github.com/sshpod/sshpod/issues/64#issuecomment-7708857241)

If the build completes but hooks or sessions fail, add this runtime mount to
the standalone project's `devcontainer.json` and run `sshpod rebuild` for
an existing workspace.

```json
{
  "mounts": ["type=tmpfs,destination=/tmp,tmpfs-mode=1777"]
}
```

The mount gives the running container a writable, sticky `/tmp` backed by
temporary storage. Feature installation runs before runtime mounts are
available. If a Feature installer itself fails because of this regression,
build on a provider with a Podman/Buildah version that preserves the mode.

## Reach a service inside a workspace

Start the service inside the container, then run this on the client in a second
terminal. Open `http://127.0.0.1:18080` to reach container port 8080. Press
Ctrl-C in the forwarding terminal to release its listeners and connections.

```sh
sshpod forward myproject --provider sandbox 18080:8080
```

Both providers bind TCP on the client's IPv4 loopback interface. The container
image needs `socat` or BusyBox with `nc`. Each client connection runs the relay
inside the managed container as the session user. SSH targets use the configured
OpenSSH client transport. A service can bind only to loopback inside its
container. Other local users with access to the client's loopback can connect.

`forward` refuses containers observed using host networking or joining a
namespace path, another container, or a pod, even with an explicit mapping. It also
refuses when network inspection is unavailable. Services in host mode listen
on the **Podman host's** addresses directly. With an SSH provider this is the
remote host: a relay would reach its own loopback, including its SSH daemon.
With a local provider, a relay would reach this host's own loopback.
Use direct reachability or a separately configured SSH tunnel for host networking.
Joined containers share another network namespace, so sshpod cannot relay safely.
Named networks, including Compose networks, and ordinary isolated networks remain
supported.
Changing the project configuration cannot override the observed-mode guard.

Host mode with nonempty `forwardPorts` is deliberately rejected during static
normalization, even while another runtime value needs resolution. Empty arrays
are harmless. This restriction can be revisited if remote host-network relay
support is added. `forwardPorts` configures client relays and does not publish
Podman ports; `appPort` publishes on the provider (see below) and is rejected
with host mode the same way.

To use the project settings, run `sshpod forward myproject` without a mapping.
For example, `"forwardPorts": [8080, "db:5432"]` forwards container port 8080
and connects to `db:5432` through the container's network. A declared port
falls back to a free local port on a conflict unless `requireLocalPort` is
true. An explicit mapping requires the requested local port. Use `0:8080` to
request a free local port. The command reports each listening address on stderr.

`portsAttributes` matches host:port, port number, then numeric range (first
matching range). Write selector ports as decimal numbers from 1 through 65535
without signs or leading zeros. Required local ports are reserved first. Two
destinations cannot both require the same local port. `otherPortsAttributes`
supplies a fallback. Labels and the
`http`/`https` protocol change the displayed address. The relay passes TCP
bytes unchanged. For declared ports, `notify` prints the address, `silent`
suppresses it, and `ignore` skips the binding. Browser/preview actions require
an explicit CLI mapping. Command-regex selectors and automatic elevation are
unsupported. For `elevateIfNeeded` on a restricted port, select an unprivileged
local port explicitly. Each foreground session allows up to 64 bindings and 64
active streams. If a relay fails, an open foreground forwarder keeps its
listeners available for new connections. Restart the forwarder after a
rebuild to point it at the replacement container.

Podman's attached exec stream delivers client-facing EOF when the relay exits.
If either side closes its write half, socat gives the other side two seconds
by default. For a service that computes its response after reading request
EOF, use `sshpod forward myproject --close-wait 10 18080:8080` to allow a
longer reply. Values from 1 through 30 seconds are supported with socat.
This setting also delays EOF for a client that keeps its write half open after
the service finishes. BusyBox uses `nc -w 5`; its handling of final reads
depends on the image's nc applet. Stopping the forwarder closes local
connections immediately. A relay waiting on a silent service inside the
container can remain briefly through its close timeout.

### Publish ports on the provider with `appPort`

Image and Dockerfile workspaces publish `appPort` entries when the container is
created, on the local and SSH providers. Ports bind to the **provider's** IPv4
loopback, `127.0.0.1`, only. sshpod never tunnels them to the client: reach
them from the provider itself, or use `sshpod forward` with `forwardPorts`,
which stays independent of `appPort`. Publishing needs no runtime approval
because nothing binds beyond the provider's loopback.

```json
{ "appPort": [8080, "9000:3000", "127.0.0.1:7000-7002:8000-8002/tcp"] }
```

- A number `N` publishes provider port `N` to container port `N`.
- A string is `host:container`, or equal-length ascending ranges `A-B:C-D`.
  An optional `127.0.0.1:` prefix and `/tcp` suffix are accepted.
- Ports are decimal ASCII from 1 through 65535 without signs, leading zeros, or
  whitespace. A bare string such as `"80"` must be written `"80:80"` or `80`.
  Other bind addresses, `/udp`, variables, and more than 128 entries are
  reported as unsupported, as are more than 256 published ports in total,
  counting every port of each range. Identical mappings are merged;
  overlapping host ports are rejected. Numbers written with a fraction or
  exponent, such as `8080.0` or `1e3`, are unsupported; integers beyond the
  port range, however written, are out of range. `null` and fractional
  numbers, including `80.000000000000001`, are invalid JSON for the schema.
  Errors name `/appPort` or `/appPort/<index>`.
- The provider's Podman engine must run on the provider: sshpod asks the engine
  whether it is a remote service before `initializeCommand`, and again
  immediately before creating or restarting a retained container, and fails
  when the answer is yes, unknown, or late, because ports would open on another
  host. Running reuse also checks locality before host hooks.
- **Podman machine guests are refused.** When the provider is a Podman machine
  guest (for example an SSH provider pointing into `podman machine`), Podman
  drops the `127.0.0.1` bind address inside the guest so its port forwarder
  can reach the port, which then listens on every guest interface; sshpod
  therefore refuses a nonempty `appPort` before `initializeCommand`.
  sshpod detects a guest by the marker file `/etc/containers/podman-machine`
  that Podman machine images install and Podman itself reads; a guest without
  that file is not detected. An indeterminate lookup, including an inaccessible
  parent directory, refuses publishing. Use `sshpod forward` with `forwardPorts`
  there.
- Host networking and nonempty `appPort` are rejected, statically and again
  after variable resolution. sshpod acts on a new container only after its
  name proves it is the one Podman created. Before starting it, sshpod
  confirms by ID, within a time bound, that its network mode publishes ports
  (`pasta`, `slirp4netns`, `bridge`, `private`, or `default`; never `host`,
  `none`, a shared namespace, or an unrecognized mode); otherwise it removes
  the container while it is stopped and fails. A rebuild checks this before
  stopping the original. Cleanup has its own deadline and output bound; a
  timeout reports the verified ID and an unknown removal outcome. A candidate
  another client started before it was journaled survives rollback and recovery,
  with the recovery journal kept. Before `up` starts a stopped container, including
  one whose creation was interrupted, it repeats the engine and network checks
  before `initializeCommand` and leaves the container untouched on failure.
  Recovery checks the original's creation-time bindings, locality, and network
  before restarting it; if publishing cannot be verified, it stays stopped.
- Raw `-p`, `--publish`, `-P`, `--publish-all`, `--net`, `--pod`, `--ip`, and
  non-host `--network` values in `runArgs` stay rejected, with or without
  `appPort`.
- Mappings are part of the creation fingerprint in a canonical sorted form, so
  `8080` and `"8080:8080"` are the same; changing them requires `rebuild`.
  Drift and legacy containers without a fingerprint are rejected before host
  hooks and publishing checks when mappings cannot be confirmed.
- `check` lists the requested mappings. `up` lists them after start, even when
  observing the bindings fails, and reports the bindings Podman observes.
  `status` shows the requested mappings whenever the checkout is readable,
  also before a container exists, and the observed bindings of a running
  container; observed wildcard or IPv6 bindings are reported as such, never as
  loopback.
- When Podman's create or start fails, sshpod adds advice without parsing
  Podman's message: free a port that is in use and run `up` again. sshpod's
  own verification failures carry no such advice. A stopped container keeps
  its creation-time mappings, so changing them requires `rebuild`.
- Compose configurations keep rejecting `appPort`; publish ports in the Compose
  file instead. Their requested and observed port fields are `null` in status;
  stored loopback bindings cannot establish their scope inside a machine guest.

## Build the Rust example

From the sshpod checkout containing this guide, install the CLI with Rust 1.89
or later. On the local Linux host, install Podman with rootless user namespaces
configured and check that your account can run it. Register the local provider
once. The first start downloads the digest-pinned Debian Trixie Rust development
image from Microsoft Container Registry.

```sh
cargo install --path . --locked
podman info
sshpod provider add local --type local

project=$(mktemp -d)
cp -R tests/fixtures/workflows/rust/. "$project/"
cd "$project"
sshpod up hello-rust --provider local
sshpod status hello-rust --provider local
sshpod ssh hello-rust --provider local
# Inside the workspace shell
cargo build --offline
cargo run --offline --quiet    # Hello from sshpod
cargo test --offline           # 1 passed
exit

sshpod down hello-rust --provider local
sshpod up hello-rust --provider local
sshpod exec hello-rust --provider local -- ./target/debug/hello-sshpod
```

Use a fresh workspace name for a different project. Keep this project directory
to continue editing it on the host. Container and host see the same source files.
The last command runs the binary built before the stop.

To try this example over SSH, commit the project to a Git repository the provider
can read and use the remote quick start above. The host needs Podman, Git and
access to the image registry. Edits made in the container persist in the remote checkout.

On rootless Podman (4.3 or later), sshpod maps the host account to the
non-root session user automatically for new image and Dockerfile workspaces,
locally and over SSH. The pinned image's `vscode` user can write to the
checkout even when its IDs differ from the host account. The process user
remains the project's `containerUser` or the image default.

Set `"updateRemoteUserUID": false` to opt out. An explicit `--userns` in
`runArgs` takes precedence even with that opt-out. A bare `--userns=keep-id`
maps the host UID to the same UID inside the container, **not** to the image
user. With automatic mapping, files written as the session user belong to the
host account; container root is no longer that account. Files written with
`sudo` or as root are owned by a subordinate UID on the host.

Existing containers keep their namespace. Run `sshpod rebuild <workspace>`
to adopt automatic mapping (rebuild discards the writable layer). Root
sessions and rootful providers do not need automatic mapping. For Compose,
configure [the service's user namespace](docs/compose.md#workspace-access-and-permissions).

## Working in a workspace

`exec` runs the UTF-8 arguments after `--` directly in the running container.
It uses the workspace directory and `remoteUser` when configured. The client
inherits stdin, stdout and stderr and returns the command's exit status. Pipes
carry binary data. When stdin and stdout are terminals, sshpod requests a
PTY even with local stderr redirected. The terminal handles signals and
combines remote terminal output.
`sshpod ssh` tries the container's executable `$SHELL`, then Bash, then
`/bin/sh`. Both commands use an existing, running target by default.
Use `sshpod ssh demo --provider vm --start` to start an already
configured target and finish pending setup before attaching. A running target
with completed setup opens without rerunning startup hooks.

Both commands accept one-time [session environment overrides](docs/session-environment.md)
with `--env NAME=VALUE`, `--env NAME` (inherit a client variable), or
`--env-file PATH`.

### Interrupting an exec command

When either stdin or stdout is not a terminal, `sshpod exec` runs without a
PTY. On a local provider with Podman older than 6.2, sending `SIGINT` or
`SIGTERM` to the client can leave the command running in the container. This
can happen when a script times out the client or stops a background job.
Podman 6.2 added signal forwarding to attached `podman exec` sessions.
See the [Podman 6.2 release notes](https://github.com/podman-container-tools/podman/releases/tag/v6.2.0).

To stop a command that is still running, open another session on the same
workspace and provider. Find the command's container PID with `ps -eo pid,args`
if the image has `ps` with those options. You can also get the container name
from `sshpod status` and run `podman top <container> pid args` on the provider
host. Verify the PID belongs to your command, then send `SIGTERM` from inside
the container. This example uses PID `1234`.

```sh
sshpod exec demo --provider local -- sh -c 'kill -TERM "$1"' sh 1234
```

To apply a timeout inside the container, use the image's `timeout` command if
available. For example, run `sshpod exec demo -- timeout 5m ./task`.

### Recovery sessions

Both commands load and validate the Dev Container configuration before
entering. If an edit made inside the workspace breaks it, add `--recover` to
open a session in the still-running container and fix the file:

```sh
sshpod ssh demo --provider vm --recover
sshpod exec demo --provider vm --recover -- vi .devcontainer/devcontainer.json
```

Configuration reads have a 30-second SSH deadline, including interactive
password, passphrase, and host-key authentication, consistent with other bounded
provider calls. A timeout is fatal and never permits recovery. The provider must
have `timeout` and `head` available for every configuration load: its reader has
a separate 25-second deadline and checks for a regular file before reading. If
either utility is unavailable, the read fails without starting a reader; install
coreutils on the provider before retrying.
Configuration files and directories may be symlinks on either provider. Local
reads follow the link, open non-blocking, and verify the opened descriptor is a
regular file. Configuration link containment is unchanged by recovery support.
Both providers enforce the 1 MiB read limit.

Agent forwarding applies to a recovery session as to an ordinary one, using the
container's recorded agent mount.

With a configuration that loads, `--recover` changes nothing; a failure after
the configuration has loaded is reported as usual. Recovery applies only when
the selected configuration was read and then failed to parse or validate. A
missing, unreadable, or ambiguous configuration, a failed provider variable
read, and any SSH or provider failure, such as an unreachable host, remain
errors, and so is a provider directory that cannot be entered. Local and SSH
providers read the file's exact bytes, so both treat the same file the same
way. On either provider a configuration may hold at most 1 MiB: a file of
exactly 1 MiB is parsed, and a larger one, valid or not, is a read failure
that never permits recovery. A failed load, recovered or refused, leaves its
kind (never the configuration's contents) in `sshpod logs`.

A recovery session uses only what sshpod recorded on the container when it
created it. It runs in the recorded workspace folder, as the session user that
automatic user mapping recorded (`--user UID:GID`). It skips `remoteUser`,
`remoteEnv`, `userEnvProbe`, and `postAttachCommand`. `--env` and `--env-file`
overrides still apply, except for the variables sshpod sets itself. The
session inherits the container's environment, including variables that
`remoteEnv: null` removes from ordinary sessions. The shell starts without
login or interactive flags, so its startup files may not run.

Before trusting recovery labels, sshpod inspects the container's immutable image
ID. An image carrying `sshpod.fingerprint`, `sshpod.user-mapping`, or
`sshpod.folder` makes the recorded session user unknown, even if the labels match:
older containers may have inherited them rather than received them at creation.
For `containerUser` and image-user origins, recorded process and session IDs must
also match. A distinct `remoteUser` remains supported.

sshpod refuses recovery when the container has no recorded session user: for
example on a rootful provider, a root session user,
`updateRemoteUserUID: false`, an explicit `--userns`, or a container created
before the mapping was recorded. Compose recovery uses the non-root numeric
identity and folder [saved at service creation](docs/compose.md#workspace-access-and-permissions).
Recovery also requires a valid recorded
workspace folder. Repair the configuration from the provider or rebuild
instead. `--recover` cannot be combined with `ssh --start`. An interrupted
rebuild still blocks every session, recovery included, until `sshpod rebuild`
recovers it, because the container to enter is not settled until then. A
rebuild that fails to load the configuration records nothing, so it never
blocks recovery.

sshpod prints one notice before a recovery session, even with
`SSHPOD_LOG_LEVEL=error`. The notice names the configuration path, whether
it failed to parse or validate, and where: the line and column of a syntax
error (the byte offset of a file that is not UTF-8), or the first rejected
property. A key the repository chose, such as a `remoteEnv`, `containerEnv`,
or `secrets` name, may itself be a secret, so the notice names only the
property that holds it:

```text
notice Recovery session: the Dev Container configuration ".devcontainer.json" failed validation at "/remoteEnv"; running as 1000:1000 in the recorded workspace folder without remoteUser, remoteEnv, userEnvProbe, or postAttachCommand
```

The notice and refusals escape these fields, bound each to 120 escaped bytes,
and never include parser text or configuration values; the recorded workspace
folder is used as is, bidirectional controls included, but never printed; run the command without `--recover` to see the full
error. For an OpenSSH client or an editor with Remote SSH support,
install `openssh-server` in the container and run
`sshpod ssh-config demo --provider vm --check`. It adds or updates the entry in
`~/.ssh/sshpod`. Add `Include ~/.ssh/sshpod` near the top of your
`~/.ssh/config` once. Set `sshConfigPath` in the global YAML or pass
`--file PATH` to use a different destination. Use `--stdout` to print the raw
entry, or `--remove` to remove a managed entry. The default transport uses
native OpenSSH over stdio. Use `--authorize-agent` or
`--authorize-key ~/.ssh/id_ed25519.pub` to install client public keys for the
workspace session user. Authorization and `--check` fill in a missing `User`
with the session login name when it can be resolved. For minimal images
without `openssh-server`, opt into
`--sshpod-agent` to stage the pinned, SHA-256-verified static
[`sshpod-agent`](https://github.com/sshpod/agent) binary on demand while
reusing the same Host alias, `~/.local/state/sshpod-sshd/ssh_host_ed25519_key`,
and `~/.ssh/authorized_keys` contract. For an existing daemon
listening inside the container, use `--port`; see
[OpenSSH and editor access](docs/openssh.md) and
[agent forwarding](docs/agent-forwarding.md).

`status` shows the provider, container, Podman state, checkout path, saved
configuration, observed security options, observed capability additions, and any
incomplete setup. Pass `--health` to opt into a validated v1 cgroup v2 and
workspace disk/inode snapshot via `sshpod-agent` (plain `status` remains
zero-agent), or run `sshpod monitor` for continuous sampling and optional
[Herdr](https://herdr.dev) `sshpod:health` notifications alongside either
native OpenSSH or `--sshpod-agent`. These observations come from the verified container, independently of repository edits and
current grants. Monitor shows binary memory and disk units and CPU cores used
between samples. `--once` takes a baseline before printing its sample. The
sample includes rows like these:

```text
Workspace folder: "/workspaces/myproject"
Memory: 512.0 MiB / 1.0 GiB (50% of limit)
CPU: 0.10 cores in use, 50000 µs quota / 100000 µs (20% of limit)
Disk: 26.5 GiB / 31.4 GiB available
Inodes: 16415160 / 16514048 available
Disk pressure: 15%
Inode pressure: 0%
```

Memory text and alerts use the cgroup v2 working set, `memory.current - inactive_file`
floored at zero, as in Docker's cgroup v2 stats. JSON retains the raw
`memory.current_bytes`, `memory.inactive_file_bytes` and `memory.max_bytes`.
When the inactive file counter is unavailable, working-set usage and pressure
are unavailable. If a container has no memory or CPU limit, the CLI compares
its working set or CPU usage against the provider's total memory or logical
CPUs when those facts are available.
[Docker container stats](https://docs.docker.com/reference/cli/docker/container/stats/).
This is the workspace's share of provider capacity. Herdr reporting still comes from
the pinned agent and uses its container limits. Failed or unavailable inspection is shown as `unavailable`
(`null` in JSON); an observed empty set is `none` (`[]` in JSON).
Unrecognized entries are shown only as `unexpected security option`.
Capability names are normalized without `CAP_`; unknown values become
`unexpected capability`. Podman reconstructs capability additions by comparing
container capabilities with defaults, so an explicit addition of an already-default
capability such as `CHOWN` may be invisible. Observed capability additions cannot
reconstruct every original request or prove approval. Stopped containers are
inspected too; an SSH disconnect reports the target as unreachable.
For a running container, status also shows the start time, approximate uptime,
and Podman health when available. `down` stops the same container ID;
the writable layer, source and volumes survive the next start. Repeated
`up` reuses a running container. sshpod verifies all three ownership labels
before entering, starting or stopping an existing container.

`sshpod delete myproject --provider sandbox` removes that provider's container
and its local target binding. Its writable container layer is discarded.
Bind-mounted files, the provider checkout, named volumes and other targets are
preserved. If the managed container is already missing, delete clears the
remaining target binding.

Use `sshpod delete myproject --provider sandbox --purge` to irreversibly remove
a standalone managed Git checkout on either provider when sshpod has its
creation receipt. Checkout purge requires `python3` and `timeout` on the
provider's PATH. User-supplied local directories, explicit remote paths,
Compose and legacy checkouts, shared checkouts,
and all volumes are kept. Dirty, unpublished or unverifiable work requires
typing `yes` at the controlling terminal. With no terminal the operation aborts.
`--purge --force` skips only that Git check and prompt. sshpod keeps trees with
unreadable directories, special files, nested mounts or unusual Git layouts.
It checks other client bindings and Podman resources, but cannot discover
hand-made host bind mounts or external symlinks into the checkout.
**Purge deletes the checkout directory like `rm -r`; do not point other tools into it.**

If removal is interrupted, fix the reported cause and repeat the exact
`delete --purge` command shown by `sshpod status`. Creation receipts are kept
in the private `checkout-receipts.yaml` beside `config.yaml`. A clone earns
one only when `~/.local/share/sshpod/workspaces` on the provider is not writable
by group or others; sshpod creates it that way, and `chmod go-w` fixes an older one.
See [checkout ownership and recovery](docs/workspace-identity.md#checkout-ownership-and-recovery).

### Sibling worktrees

A new standalone container whose checkout is mounted at `/workspaces/<name>`
gets a writable tmpfs at `/workspaces`, limited to 1 GiB, so
`git worktree add ../branch` works for the session user. Worktrees in the
tmpfs disappear when the container stops. Mount a named volume under
`/workspaces` for worktrees that must persist. See
[sibling worktrees](docs/workspace-identity.md#sibling-worktrees).

### Session secrets

To deliver a client file before container hooks, save a mapping on a trusted
local or SSH target (image or Dockerfile). No repository change is needed.

```sh
sshpod secret map demo ~/.kube/config --to /run/sshpod-secrets/files/kubeconfig
sshpod secret maps demo
sshpod rebuild demo  # once if the existing container lacks the dedicated tmpfs
sshpod secret unmap demo --to /run/sshpod-secrets/files/kubeconfig
sshpod up demo       # reconcile even if already running
```

`up`, `rebuild` and `ssh --start` publish the complete set on private tmpfs.
Modes 0400/0500 restrict access but the owner can change them. After an
external restart, run `sshpod up` to [restore mapped files](docs/session-secrets.md#automatic-mappings).

For one-time delivery to a running local or SSH workspace, give the session
user a private Podman tmpfs. For image and Dockerfile workspaces, add
`"mounts": ["type=tmpfs,destination=/run/secrets,tmpfs-mode=0700,U=true"]`
to `devcontainer.json`. For Compose, [define the tmpfs on the workspace
service](docs/session-secrets.md#prepare-the-workspace) in the Compose file.

```sh
sshpod secret put demo ./config ./token --to /run/secrets/app
sshpod status demo --secrets
sshpod secret rm demo --to /run/secrets/app
```

A put replaces the whole set under a managed symlink. Supply up to 64 regular
files totaling at most 1 MiB. Stopping the workspace clears the tmpfs.
Use only trusted workspaces and providers. Privileged processes can read
the files and tmpfs can swap. See [Session secrets](docs/session-secrets.md)
for requirements, atomic replacement semantics and recovery.

### Git and SSH signing

Use `sshpod ssh demo --git-identity`, `sshpod ssh demo --start --git-identity`, or
`sshpod exec demo --git-identity -- git status` to supply missing
`user.name` and `user.email` for one session from the client’s global Git
settings and their includes. The client read runs from `/` and could read repository
configuration only if `/` itself were a Git repository trusted by Git (on normal
systems, it is not). sshpod never writes Git configuration
or sets `gpg.ssh.program`. You control signing independently. sshpod disables `GIT_TRACE` and all Trace2
output for its identity reads. Git commands you run later use your trace settings.

**Identity precedence is a snapshot at session entry in the workspace folder.**
After any attach hook, sshpod checks each key as the session user. A configured
key (even an empty one) wins. Injected values override later file edits,
branch-dependent includes, and identities in nested or other repositories
during that session. An existing Git environment configuration stack conflicts
if injection is needed. The flag sends identity to the provider. On SSH
providers, injected values appear in process arguments. With verbose `sshArgs`
(such as `-v`), OpenSSH may print the remote command and its injected values.
Hooks, builds, editor
connections, and sshd sessions receive no identity overlay.
See [session environment](docs/session-environment.md#git-identity).

For a trusted standalone workspace, `sshpod up demo --forward-agent` mounts a
dedicated directory and grants the startup hooks and dotfiles installer access
to the client agent. Use `sshpod ssh demo --forward-agent` or
`sshpod exec demo --forward-agent -- ssh-add -l` for subsequent sessions.
To enable the mount and session forwarding by default, set `forwardAgent: true`
on the provider in your user configuration. That default does **not** grant
startup hooks, dotfiles, or `postAttachCommand` signing access, unless another
forwarded session of the same workspace is live: its socket is visible to every
process in the container. The shell still
gets the agent; pass `--forward-agent` on `ssh` to grant its attach hook access
as well. With `ssh --start`, the same explicit flag authorizes pending startup
hooks. `--no-forward-agent` overrides the provider default.
Sessions and hooks without a relay unset `SSH_AUTH_SOCK`, including a value
from the image `ENV` or `remoteEnv`. To supply your own socket to a session,
use `--no-forward-agent --env SSH_AUTH_SOCK=...`.
Existing containers need `rebuild --forward-agent` to add the mount; rebuilding
replaces the writable layer. `status` reports the mount only when it is the
directory sshpod recorded for the container.

**This is not process isolation.** The relay permits only listing keys and
signing, but *any* process in the container can request signatures while a
forwarded session is live. Keys added with destination constraints
(`ssh-add -h`) sign anything through the relay, which connects to your agent
as a local client. Opting out does not revoke another session.
Repository bind mounts can already expose host paths, including agent and
runtime directories; sshpod does not yet restrict those sources. On SELinux
hosts sshpod privately relabels the generation, never adds `label=disable`,
and cannot override host policy denying socket connections. After logout or
reboot, `sshpod up` restores missing generation directories before starting a
stopped workspace. It relies on the container's
`relabel=private` mount option rather than changing labels itself. It restores
the directory recorded at creation; if that runtime directory no longer exists,
restore it or replace the container with `rebuild`. If the
runtime does not reapply the private label on start and access is denied,
use `rebuild --forward-agent` to apply it at creation (this replaces the
writable layer). See `docs/openssh.md` for prerequisites.

sshpod leaves host and container Git configuration under your control. It
does not write signing settings, install a signing helper, copy private keys,
or mount your original agent socket. A literal public `user.signingkey` continues to use
the signer Git selects, including native `ssh-keygen -Y sign -U` when a
matching agent is available. An agent explicitly forwarded to an SSH host
requires separate configuration to be available inside a container.

Review a project's Dev Container configuration before starting it. Its
`initializeCommand` runs as your user on the selected host, its mounts grant
the declared host access, and its lifecycle commands run inside the container.

### SELinux agent forwarding

On an enforcing SSH provider, Podman labels the agent bind directory
`container_file_t`. Provider policy must allow the OpenSSH session domain
(`sshd_session_t` on recent Fedora) to create and remove the forwarded socket
there. If `sshpod exec --forward-agent` reports `remote port forwarding failed
for listen path`, run `sshpod doctor --provider NAME` and ask the provider
administrator to check the SELinux audit log. For a matching denial, use a
provider policy that permits the session to traverse the directory and create,
manage, and unlink the socket while retaining workspace label separation.
Doctor reports the permission to check based on the provider's enforcement
mode.

A generated OpenSSH workspace entry with `ForwardAgent yes` forwards to the
workspace's own SSH server over that connection. It can carry the agent even
when SELinux blocks the provider socket used by `sshpod exec --forward-agent`
and lifecycle hooks.

## Providers and configuration

Run `sshpod <command> --help` for command options. Running `sshpod` without
arguments lists workspaces in text format.

```text
# Workspaces
sshpod
sshpod list [--output text|json]
sshpod up <workspace> [--provider <name>] [--config <path>] [--repo <url>] [--ref <ref>] [--subdir <path>] [--allow <setting>]... [--forward-agent | --no-forward-agent]
sshpod up <git-url> [--provider <name>] [--config <path>] [--name <workspace>] [--ref <ref>] [--subdir <path>] [--allow <setting>]... [--forward-agent | --no-forward-agent]
sshpod down <workspace> [--provider <name>]
sshpod rebuild <workspace> [--provider <name>] [--allow <setting>]... [--forward-agent | --no-forward-agent]
sshpod delete <workspace> [--provider <name>] [--purge [--force]]
sshpod status <workspace> [--health] [--secrets] [--provider <name>] [--output text|json]
sshpod monitor <workspace> [--provider <name>] [--once] [--output text|json] [--interval <seconds>] [--memory-threshold <pct>] [--cpu-threshold <pct>] [--disk-threshold <pct>] [--inode-threshold <pct>] [--herdr-machine <id-or-label>] [--herdr-workspace <id>]
sshpod logs <workspace> [--provider <name>]
sshpod pull <workspace> [--provider <name>] [--ref <branch>] [--allow <setting>]... [--forward-agent | --no-forward-agent]

# Sessions
sshpod secret map <workspace> <client-file> --to <container-file> [--provider <name>]
sshpod secret unmap <workspace> --to <container-file> [--provider <name>]
sshpod secret maps <workspace> [--provider <name>]
sshpod secret put <workspace> <client-path>... --to <container-dir> [--provider <name>]
sshpod secret rm <workspace> --to <container-dir> [--provider <name>]
sshpod ssh <workspace> [--provider <name>] [--start | --recover] [--forward-agent | --no-forward-agent] [--git-identity] [--env <NAME[=VALUE]>]... [--env-file <path>]...
sshpod exec <workspace> [--provider <name>] [--recover] [--forward-agent | --no-forward-agent] [--git-identity] [--env <NAME[=VALUE]>]... [--env-file <path>]... -- <command> [args...]
sshpod forward <workspace> [--provider <name>] [--close-wait <seconds>] [[LOCAL:]REMOTE]
sshpod ssh-config <workspace> [--provider <name>] [--port <port> | --sshpod-agent | [--stdio] [--sshd-config <path>]] [--user <user>] [--check] [--forward-agent | --no-forward-agent] [--authorize-agent] [--authorize-key <path>]... [--stdout | --file <path>]
sshpod ssh-config --verify <workspace> [--provider <name>] [--file <path>]
sshpod ssh-config --refresh [--file <path>]
sshpod ssh-config <workspace> [--provider <name>] --remove [--file <path>]
sshpod customizations <workspace> [--provider <name>] [--tool <name>]

# Providers and diagnostics
sshpod provider list [--output text|json]
sshpod provider show <name> [--check] [--output text|json]
sshpod provider add <name> --type local [--podman <command>]
sshpod provider add <name> --type ssh --host <ssh-config-host> [--podman <command>] [--ssh-arg <arg>]...
sshpod provider delete <name>
sshpod doctor [--provider <name>] [--output text|json]
sshpod check [--provider <name>] [--config <path>]
```

Configuration is YAML at `$XDG_CONFIG_HOME/sshpod/config.yaml`. If
`XDG_CONFIG_HOME` is unset, empty, or relative, sshpod falls back to
`$HOME/.config/sshpod/config.yaml`. Reading configuration does not create either
the file or its directory; commands that write configuration create the directory
when needed. Use `--output json` with `list`, `status`, `monitor`,
`provider list`, `provider show`, and `doctor` for
[scripts](docs/json-output.md).

```yaml
---
defaultProvider: local

providers:
  local:
    type: local

  sandbox:
    type: ssh
    host: sandbox

  infra-vm:
    type: ssh
    host: build-host
    podman: podman
    sshArgs:
      - -J
      - bastion

workspaces:
  myproject:
    targets:
      local:
        source: /home/me/projects/myproject
      sandbox:
        source: git@github.com:example/myproject.git
        devcontainer: .devcontainer/rust/devcontainer.json
```

Only `local` and `ssh` provider types are supported. `podman` defaults to
`podman`, and `sshArgs` defaults to an empty list, so neither needs to be written
in a minimal provider. SSH `host` values are passed to the system OpenSSH client,
which means aliases from `~/.ssh/config` can be used directly.

To install personal dotfiles in new workspace targets, add this optional
top-level block to your configuration. Replace the example URL with a repository
you trust and set `script` to the installer path within that repository.
See the [dotfiles guide](docs/dotfiles.md) for prerequisites and existing
workspaces.

```yaml
dotfiles:
  repository: https://github.com/example/dotfiles.git
  script: install.sh
```

An explicit `--provider` selects the target. Otherwise sshpod uses
`defaultProvider` when it is among the eligible providers. A sole candidate
is selected automatically. Multiple remaining candidates prompt on a terminal
or require `--provider` in scripts. For a new workspace all providers are
eligible. For an existing workspace the candidates are its saved targets.

The same workspace name can have a local target and one or more SSH targets.
From a Git checkout, add an SSH target by naming its registered provider on
the first `up`. sshpod uses the checkout's Git origin to clone on that host.

```sh
sshpod up myproject --provider local
sshpod up myproject --provider sandbox
sshpod ssh myproject --provider sandbox
```

The local target mounts the local checkout. The SSH target uses a separate
checkout on its provider. Each target has its own container and setup state.

`podman` selects the executable on the provider. Each `sshArgs` entry is one
OpenSSH argument. Connection flags include `-i`, `-J`, `-F`, `-l`, `-p`
and selected connection-related `-o` options, including `IdentityAgent` and
`ControlPath` for the provider connection. Agent forwarding leases ignore
both: they pin `ControlPath=none` and forward the client relay. For example, use
`--ssh-arg=-i --ssh-arg=/path/to/identity`. Use an OpenSSH host alias for
more complex settings. sshpod supplies the destination, command and terminal
mode. `doctor` checks the local `podman` on PATH. Use `doctor --provider <name>`
to check the configured provider and its prerequisites.

Each target stores its source, selected configuration and, while setup is in
progress, the next lifecycle hook. An SSH source can be an existing absolute
directory on that host. Deleting a provider removes its local bindings and
leaves its containers and source directories intact.

Workspaces synchronized with sshpod 0.2.0 keep using their existing remote
checkouts. If the first sync was interrupted, finish it with sshpod 0.2.0 from
the original local checkout before starting or rebuilding that target. You can
also use a new workspace name to clone the repository with `up --repo`.

### Container and checkout names

A new target's container is named `sshpod-<workspace>-<provider>.<hash>`. A
target cloned from Git uses the checkout
`~/.local/share/sshpod/workspaces/<workspace>-<provider>.<hash>`. The readable
part keeps the first 15 sanitized characters of each name, and the hash is the
first 24 hexadecimal digits of a SHA-256 over the exact workspace and provider
names. Names that differ only in punctuation, such as workspaces `a.b` and
`a-b`, get separate containers and checkouts. The hash is finite, so sshpod still
checks the ownership labels of every container it uses. It refuses a container
that belongs to another target and never removes it. If a checkout path has a
component longer than 255 bytes, `up` fails instead of shortening it.

sshpod records these names in the target's configuration. The record decides
which container and checkout a target uses; container labels only confirm
ownership. Targets created by earlier releases keep their resources. On first
use, sshpod keeps the earlier container name `sshpod-<workspace>-<provider>` when
that container is labeled for the same workspace and provider. Otherwise the
target moves to the new name. An existing checkout keeps its earlier directory
name, even if it must be cloned again, so mounts and drift checks stay stable.

Two targets from an earlier release can share one earlier checkout directory.
The target whose container exists keeps the directory and the others get new
ones. If none or more than one of them has a container, sshpod refuses and names
the targets. Run `sshpod delete <workspace> --provider <provider>` for each
target that should not keep the directory, then run `sshpod up` again.

Recording names is a one-way upgrade. Earlier sshpod releases refuse to read a
configuration that contains them. To go back, restore a configuration backup
from before the upgrade.

### Concurrent operations

`up`, `rebuild`, `down`, `delete`, and `ssh --start` for different targets run
at the same time, including targets on the same provider. While one workspace
builds, you can start, stop, or delete another. Each operation holds a lock on
its own workspace and provider pair for its whole run. Another command for the
same target fails at once:

```text
workspace "demo" on provider "local" is busy with another sshpod operation
```

`provider delete` fails at once while any operation uses one of the provider's
targets. `provider add` waits only for in-flight configuration writes.

Operations read the configuration again before every write and change only
their own target, so concurrent commands keep each other's changes. A write
waits up to 5 seconds for another write to finish, then fails with `another
sshpod operation holds the configuration lock; retry after it finishes`. If
that happens during a rebuild after the containers have changed, sshpod leaves
every container in place; run the same `rebuild` command again to recover.
Provider prompts, Git, builds, and lifecycle hooks never run while the
configuration lock is held. The OS releases every lock when a command exits or
is killed.

Lock files live in a private `locks` directory next to `config.yaml` and are
never removed. sshpod refuses a lock directory that other users can access, or
a lock path that is a symbolic link or not a regular file. Earlier sshpod
releases hold `config.lock` for a whole operation, so a newer command waits up
to 5 seconds for an older one, then fails with the busy message. Earlier
releases do not take the per-target and per-provider locks.

## Dev Container support

Dev Container parsing is independent from Podman orchestration. The public
`sshpod::devcontainer` module discovers every specification-defined candidate,
parses strict JSONC (`//` and `/* ... */` comments), validates known properties,
and returns a normalized model with the configuration path and directory.

The parser models the current official base schema, including image, Dockerfile
and Compose sources; runtime, workspace, environment and user fields; port and
mount unions; all lifecycle command representations; Features and install order;
host requirements; secrets; and customizations. Variable expressions are retained
verbatim for a later resolution phase. Unknown top-level properties are preserved
and reported as warnings for forward compatibility; malformed known properties
remain errors. Relative build and Compose paths are not resolved during parsing,
so the runtime planner can apply the specification's path semantics later.

sshpod also accepts the [read-only bind object extension](#read-only-bind-mounts).
For library callers, `Mount::Object` now includes `read_only: bool`. This is a
deliberate 0.x library API break: constructors must set `read_only`, and code
that renders mounts must bind and honor that field.

### Runtime support

- Use [Compose workspaces](docs/compose.md) with a selected service and one or
  more Compose files on a local or SSH Podman provider.
- Use an image, or build a Dockerfile with a
  configuration-relative path and context. With the default
  `overrideCommand: true`, the image needs `/bin/sh` and `sleep`: sshpod
  replaces its entrypoint with a shell that waits for a stop signal. Dockerfile builds support
  `build.args` and `build.target`. sshpod uses the resulting image ID.
  `build.cacheFrom` accepts untagged Buildah cache repositories populated
  with `podman build --layers --cache-to`. Docker inline cache tags use a
  different format. Supported `build.options` are `--add-host`, `--platform`,
  `--label`, `--network` (none/default/private), `--no-cache` and `--pull`.
  Specify each argument as an array entry. Unsupported flags fail before
  the build starts.
- For `features`, install stable Dev Container CLI 0.92.0 or later on the provider
  (tested with `npm install --global @devcontainers/cli@0.92.0` and
  rootless Podman 5.4.2). sshpod calls its build command through the
  configured Podman executable. A fully qualified OCI reference or a
  relative directory beneath `.devcontainer` can supply a Feature.
  Local Feature directories require Bash, GNU tar, coreutils and findutils
  and must contain only regular files and directories. Options and
  `overrideFeatureInstallOrder` follow the upstream resolver. The project's
  existing lockfile is enforced and kept byte-identical. Without a lockfile,
  use digest-pinned OCI references for repeatable builds.
- Compose workspaces can apply Features to an image-backed workspace service.
  The merged service must have no `build` or `platform`; companion services
  retain their own settings. The workspace service uses a private local image
  with `pull_policy: never`, and restart reuses its verified image without a
  rebuild. Compose Feature builds require a committed, digest-pinned
  `devcontainer-lock.json` that covers every OCI Feature, including
  dependencies; generate it with the Dev Container CLI, for example
  `devcontainer upgrade --workspace-folder .`, then commit it. The build runs
  with `--frozen-lockfile` and fails rather than update it. Each locked OCI
  Feature must be published with the `dev.containers.metadata` manifest
  annotation; use one without it through an image or Dockerfile configuration
  instead. See [Compose Features](docs/compose.md#features) for the lockfile rules, base
  pull policies, user selection, metadata restrictions, and lifecycle ordering.
  `initializeCommand` runs before model resolution and building; image verification
  gates all container hooks. Feature `containerEnv` is baked into the workspace
  image and does not affect companion services.
- The Feature builder stages its configuration in a private directory on the
  provider. Its cleanup traps are installed before writing private configuration;
  it removes this directory on completion and on HUP, INT and TERM during the build. A disconnected build can finish on the provider.
  After a hard kill or host crash, check for leftovers with
  `find /tmp -maxdepth 1 -type d -user "$(id -un)" -name 'sshpod-feature.??????????'`.
  Once your builds have stopped, set `dir` to the exact leftover directory,
  verify its owner and permissions using `stat -- "$dir"` and remove that directory with
  `rm -rI -- "$dir"`. Feature options can appear in generated image layers
  and build caches. Keep credentials out of Feature options.
- An interrupted image user lookup can also leave a stopped
  `sshpod-probe-<token>` container on the provider. sshpod retries cleanup
  after a failure and reports the probe name if it cannot confirm removal.
  Once the lookup has stopped, list probes with `podman ps -a --filter label=sshpod.probe`,
  verify the exact name and matching `sshpod.probe` token, and remove that
  stopped container with `podman rm <name>`.
- Feature installers run as root during the image build. Review the Feature
  and its dependencies before starting the project. Image-baked tools and
  environment variables work. Feature `init`, `capAdd` and `securityOpt`
  requests are applied with the [runtime approval](#runtime-approval-trust-model)
  rules. `privileged: true`, `mounts`, `entrypoint`, lifecycle hooks and
  every other runtime property fail before the workspace container is
  created with `Feature "<id>": unsupported property "<name>"`;
  `privileged: false` and `customizations` are inert.
- sshpod attributes Feature settings from the built image's
  `devcontainer.metadata` label. It must begin with exactly the base image's
  own entries, followed by entries for direct and locked transitive Features
  in installation order and an optional final configuration entry without an `id`. Base
  entries and the final entry stay inert. A declared Feature can reuse an
  ID in the base prefix if it also has its own entry after that prefix.
  A changed base prefix, an entry for a Feature outside the project and
  the verified frozen lockfile, a missing direct Feature entry, a repeated
  Feature ID after the base prefix, a repeated key anywhere in an entry,
  more than 128 entries or more than 64 KiB fails closed before the user-mapping probe.
- For image/Dockerfile workspaces, the default source bind mount targets
  `/workspaces/<workspace>` or the configured `workspaceFolder`. It uses the
  canonical checkout path on the selected provider and `relabel=shared` (`z`),
  so SELinux-enforcing hosts can read the checkout and multiple containers can
  share it. This applies locally and over SSH; Podman skips relabeling when
  SELinux is disabled. Explicit `workspaceMount` and additional `mounts` retain
  their options and are your responsibility, including SELinux labeling.
  New Compose bindings apply shared relabeling to the generated checkout bind
  on SELinux-enabled providers. Existing Compose bindings keep their saved mount.
- Relabeling changes host file labels recursively. Plan for a relabel walk on
  each container creation; the first run rewrites labels and can be slow on
  large checkouts. Shared labels permit access by multiple containers that
  otherwise have access to the mount. Delete, rebuild, and rollback do not
  restore the previous host labels.
- Before creating a container with that mount, sshpod resolves symlinks on the provider.
  If SELinux is enabled (`/sys/fs/selinux/enforce` exists), it
  rejects `/`, home directories, their ancestors, and top-level directories:
  `/home`, `/var`, `/var/home`, `/tmp`, `/var/tmp`, `/opt`, `/srv`, `/mnt`,
  `/media`, `/run/media`, `/root`, and `/var/roothome`. Home roots include immediate children
  of `/home` and `/var/home`, the provider's absolute `HOME`, and the effective
  user's passwd home when available (locally through Linux procfs and
  `/etc/passwd`, over SSH through `id -u` and `/etc/passwd`, without NSS lookups). Ordinary project subdirectories
  remain allowed, including `/root/project` and `/var/roothome/project`.
  Entire system trees are rejected: `/bin`, `/sbin`, `/lib`, `/lib64`, `/usr`,
  `/etc`, `/boot`, `/dev`, `/proc`, `/sys`, `/run`, `/ostree`, `/sysroot`,
  `/var/lib`, `/var/log`, `/var/cache`, `/var/spool`, `/nix`, `/gnu`, `/snap`,
  and `/efi`. `/run/media` and its immediate children are rejected, but deeper
  removable-media paths such as `/run/media/alice/disk/project` are allowed.
  A project beneath the canonical `HOME` or passwd home is exempt from a tree
  rule only when that home is strictly inside that tree, including service
  accounts such as `/var/lib/builder`. A home equal to `/` or any protected
  root grants no exemption.
  Protected roots with a symlink in any path component also protect their canonical aliases with
  the same exact-directory or tree rule. Ancestors of protected roots and their
  aliases are rejected. Ordinary roots are not traversed, avoiding automounts.
  When SELinux is disabled, these relabel source restrictions do not apply;
  the generated mount still includes `relabel=shared`, keeping its fingerprint
  independent of SELinux availability. Generated source and target paths cannot
  contain commas, double quotes, or control characters; backslashes are allowed.
- The source guard runs only for creation and rebuild, after `initializeCommand`, and prevents
  accidental relabeling. It is not a sandbox: host hooks already run arbitrary
  commands as your provider user, and canonicalization does not prevent
  concurrent path replacement or detect bind-mount aliases. Per-user home
  symlinks such as `/home/bob -> /data/bob` are not detected unless they are the
  effective user's canonical `HOME` or passwd home. Resuming an existing
  container does not run the guard or change its mount.
- `overrideCommand: false` keeps the image's own ENTRYPOINT and CMD for image
  and Dockerfile workspaces on local and SSH providers; Compose services keep
  their command as before. The image then owns PID 1: it must reap child
  processes and handle `SIGTERM` for a graceful `sshpod down`, unless `init`
  (or `--init` in `runArgs`) adds Podman's init process. Hooks, sessions, and
  relays still use separate `podman exec` calls, so string-form hooks, the
  default interactive shell, and port forwarding still need `/bin/sh` in the
  image; array-form hooks and explicit `exec` commands do not.
- After each start, sshpod checks that the container keeps running: two
  observations of the same start instance (Podman's `StartedAt`) at least one
  second apart, within a 10-second deadline, before any hook runs. Running
  containers are rechecked before hooks and before `up` succeeds. An
  entrypoint that exits, even with status 0, or daemonizes fails with its
  exit code. A container that is restarted fails without an exit code,
  because a different instance than the one first observed is running.
  Paused, missing, and unreadable containers, a state sshpod does not
  recognize (reported as unknown, never echoed), a failed `podman start`,
  and an unreachable provider each have their own message. Only an OCI
  runtime launch failure of a container that is not running and carries
  Podman's zero start time reports that the entrypoint never ran. A `podman start` that fails otherwise, is killed, or does not
  finish within 60 seconds, and a timed-out or disconnected check, leave the
  outcome unknown and never start the container again automatically. The
  ownership inspection that finds the container is bounded too. No finite
  check proves later survival or service readiness. A failing hook stays
  pending, and a container that dies after a hook keeps that hook's
  checkpoint. Errors never include container output or Podman diagnostics,
  which can hold secrets; they name `<podman> logs --tail 20 <container ID>`
  to run as the same Podman user on the provider. A failed rebuild candidate
  that rollback removes takes its logs with it; one that rollback could not
  remove is named with its logs command. Rebuild checks the candidate again
  through the workspace name, just before the commit point, so a candidate
  that lost the name is rolled back instead of committed. Rollback
  checks the restored original by ID and reports it as not running or, when
  its state cannot be read, as unknown, instead of declaring success.
  Recovery of a committed rebuild confirms that an `overrideCommand: false`
  replacement keeps running before it removes the original, and preserves
  the original otherwise; once the original is gone, recovery only clears
  the journal. An original that no longer holds its backup name but still
  exists, or whose existence cannot be checked, keeps the journal, and the
  error names its ID.
- `containerEnv` and `containerUser` apply at creation. `remoteEnv` and
  `remoteUser` apply to sessions and container hooks. Workspace path variables
  resolve on the selected provider, `${localEnv:NAME}` reads its environment,
  and `${containerEnv:NAME}` in `remoteEnv` reads the container configuration.
  Variable names must be non-empty and must not contain `=`, `*`, whitespace,
  NUL, or control characters, or start with `#`; values must not contain NUL.
- Environment values stay out of Podman's process arguments and out of its
  process environment. Container creation, lifecycle hooks, the dotfiles
  installer, `postAttachCommand`, and local `ssh` and `exec` sessions pass them
  in a private `--env-file`. Locally, sshpod writes a 0600 file in a fresh 0700
  directory under `$XDG_RUNTIME_DIR` or the temporary directory, removes the
  directory at once, and passes the open, unlinked descriptor as `/dev/fd/N`,
  so nothing is left on disk even if sshpod is interrupted. The descriptor stays
  close-on-exec in sshpod; only the selected child's pre-exec setup makes it
  inheritable. Local sessions with private files keep a supervisor to forward
  signals to the Podman client and preserve its exit status without exposing
  the descriptor to another thread's fork. The local
  provider's Podman command must therefore inherit open file descriptors; a
  wrapper that re-executes Podman through `sudo` or `doas` closes them, and
  Podman cannot read the file. Over SSH, a fixed
  `sh` wrapper reads the file from stdin into a `mktemp -d` directory, checks
  its size, runs Podman, and removes the directory on exit, including when
  only the wrapper is signalled during reception or while Podman runs. It
  needs only `sh`, `mktemp`, `cat`, `wc`, `kill`, and `rm`.
- Without a controlling terminal (cron, CI, or a detached process), SSH calls
  that send private data on stdin (the environment file, the Compose
  override, and the Feature build configuration) add `-o BatchMode=yes`, because
  OpenSSH would otherwise read password, passphrase, and host-key answers
  from stdin. Those calls require non-interactive authentication such as an
  agent or an unencrypted key, and a known host key. With a terminal, OpenSSH
  prompts there as usual.
  `--env-file` is long supported by `podman create` and `podman exec`, so the
  minimum Podman version is unchanged. Podman may print the file path.
  Podman reads each line up to the first `=` as the name and the rest
  verbatim, so `#`, surrounding whitespace, quotes, further `=`, `$`, and
  Unicode arrive unchanged.
- Known residuals: values an environment file cannot hold stay
  `--env NAME=VALUE` arguments. These are multi-line values (containing a line
  feed or carriage return), values over 32 KiB, and values whose
  `NAME=VALUE` line would exceed Podman's 64 KiB line limit. `up`, `ssh`,
  and `exec` name each such variable in a warning without its value. On an SSH provider, interactive sessions (`ssh`, `exec`,
  `ssh-proxy`, and the session after `ssh --start`) still pass values as
  arguments, because the session owns stdin. Compose values travel in the
  stdin override as before; Dockerfile build arguments and Feature options are
  unchanged. Other users on the provider or client can read process arguments.
- New containers on local and SSH providers get `SSHPOD=true`,
  `SSHPOD_WORKSPACE_ID` (the workspace name), `SSHPOD_WORKSPACE_UID` (the same
  stable value as `${devcontainerId}`), and `REMOTE_CONTAINERS=true`. These
  values take precedence over matching `containerEnv` entries. Shell prompts
  can check `SSHPOD` and display `SSHPOD_WORKSPACE_ID`. For an existing
  container, run `sshpod rebuild` to add the variables to its environment.
- `initializeCommand` runs on the provider on each `up`. Creation runs
  `onCreateCommand`, `updateContentCommand`, then `postCreateCommand`.
  `postStartCommand` runs after a start. A failing hook stops setup. Fix its
  cause and run `up` again to resume at the pending hook. A hook interrupted
  before its successful completion was recorded can run again. Object-form hooks
  run named commands concurrently in batches of up to 16. The next stage waits
  for all commands to finish. `sshpod ssh` runs `postAttachCommand` before the
  shell, except in a recovery session. `sshpod exec` runs the requested
  command directly.
- Every valid `waitFor` value is accepted. The specification lets a client
  continue once the named hook finishes while later hooks run in the
  background. sshpod instead finishes every scheduled hook through
  `postStartCommand`, including dotfiles installation, before `up`, `rebuild`,
  or `ssh --start` succeeds, so `waitFor` does not change when it returns.
  `up` does not run `postAttachCommand`. A `waitFor` in image metadata is
  not applied.
- `userEnvProbe` is supported and defaults to `loginInteractiveShell`;
  `none` turns probing off and an explicit `null` is rejected. Once per
  operation, before the first container hook that runs a command and again
  after the dotfiles installer, sshpod runs the session user's login shell in
  the container in the requested mode and captures its environment. The
  captured variables apply to container hooks, `postAttachCommand`, and local
  `ssh` and `exec` sessions, beneath `remoteEnv` and session overrides. They
  are not cached beyond the sshpod command and travel through the same private
  environment file as `remoteEnv`, with the same residual over SSH. On an SSH
  provider, the interactive `ssh` shell starts in the probed mode instead of
  receiving probe values, so profile assignments there take precedence over
  `remoteEnv` and `--env`; after a failed default-mode probe it starts as
  before. `exec` on an SSH provider neither probes nor applies probe values,
  because the command owns stdin and no private transport exists for them;
  debug logging (`SSHPOD_LOG_LEVEL=debug`) reports this. If the probe fails,
  an explicit mode fails the operation and the default mode warns and
  continues without it. `check` reports the effective mode and whether it was set or defaulted.
  See
  [the user environment probe](docs/session-environment.md#user-environment-probe)
  for limits and SSH session behavior.

### Runtime compatibility matrix

| Scenario | Local Podman | Loopback OpenSSH | Separate SSH host |
| --- | --- | --- | --- |
| Generated Ubuntu Noble image | Started and checked OS identity | — | — |
| Rust Trixie, source bind mount, offline Cargo build/run/test | Passed | Passed from a remote clone | Passed from a remote clone |
| Interactive terminal, exit status, stop/start | PTY and persistent container ID | PTY, Ctrl-C, remote edits and container state | PTY, Ctrl-C, edits and compiled binary survived restart |
| Dockerfile build | Tested relative paths, project-root context, reuse and invalid Dockerfile recovery | — | Built a Dockerfile and read a marker created by the build |
| Ordered OCI and local Features | Tested image and Dockerfile bases, options, frozen locks and drift | — | Tested frozen lock, build order, environment, restart and changed options on rebuild |
| Lifecycle hooks and named volumes | Checked ordering, concurrent hooks, attachment and volume persistence | — | Volume and source survived rollback, replacement and deletion |
| Explicit rebuild and delete | Recovered after failed hooks, competing creation and interrupted swaps | Tested replacement and removal | Restored original ID on failure and promoted a new ID on success |
| Foreground TCP forwarding | BusyBox and socat, binary streams, conflict handling and shutdown | Same checks through OpenSSH | Binary round trip over a loopback-only listener |
| Git signing across sessions | Compared host and container Git configuration bytes | Compared configuration and signed with a disposable container agent | Checked Git configuration with agent forwarding disabled |

Feature runtime settings (`init`, `capAdd`, `securityOpt`) are covered by
fixture tests and an opt-in live test that are not yet recorded in this matrix.

These runs used Linux amd64 and rootless Podman. The separate host ran Debian
13 and Podman 5.4.2. A dash indicates that the scenario was not exercised on
that target. A separate [Linux Arm64 CI job](.github/workflows/test.yml) runs
the loopback OpenSSH workflow for workspace creation, lifecycle hooks, sessions,
forwarding, and cleanup.

When creating an image or Dockerfile workspace, sshpod reads the base image's
`devcontainer.metadata` before installing Features. Project `containerUser`
takes precedence over the image's `containerUser`, and the effective setting
participates in automatic mapping and creation drift detection. Sessions,
hooks and dotfiles use the project's `remoteUser` first, the recorded image
`remoteUser` second, and otherwise the container's process user.
Automatic mapping resolves named accounts and bare
UIDs from the final image's account files in a never-started container; a
numeric `uid:gid` needs no lookup. Sessions and hooks use the recorded numeric
IDs. Changing the session selector on a mapped container requires a rebuild.
Without automatic mapping, project user edits still take effect on the next
session. `status` shows the creation decision and observed user namespace.

Metadata `containerEnv` and `remoteEnv` supply defaults per name. Installed
Feature `remoteEnv` can replace the base image's session defaults. Project
settings take precedence, including `remoteEnv: null` removals. Session
overrides apply last, and sshpod protects its workspace markers. Image
`userEnvProbe` is used when the project omits it. Image environment templates
can reference container values in `remoteEnv`, with provider environment
lookups reserved for project configuration.

The label must be strict JSON (one object or up to 128 objects, at most 64 KiB).
Base Feature entries, lifecycle hooks, and security options stay inert.
Features the project installs are attributed separately, as described under
[Runtime support](#runtime-support). These defaults apply to standalone
workspaces created with this support.

### Read-only bind mounts

sshpod accepts lowercase `readonly` on bind objects in `mounts` as an extension:

```jsonc
"mounts": [
  {
    "source": "${localEnv:XDG_RUNTIME_DIR}/secrets/vault-key",
    "target": "/run/secrets/vault-key",
    "type": "bind",
    "readonly": true
  }
]
```

`true` makes the bind read-only; `false` and omission keep it writable. Only
booleans are accepted. Volume objects reject `readonly`, including `false`,
and other unknown object options remain errors. The planned read-only bind
ends in the fixed option `,readonly`.

The upstream schema rejects this property. Other implementations following that
schema may reject or ignore it, so a shared configuration might be writable
elsewhere. The portable string equivalent is:

```jsonc
"mounts": [
  "type=bind,source=${localEnv:XDG_RUNTIME_DIR}/secrets/vault-key,target=/run/secrets/vault-key,readonly"
]
```

String mounts retain their existing behavior. Mount variables resolve on the
selected provider, where `${localEnv:XDG_RUNTIME_DIR}` reads the provider's
environment. If unset, it expands to an empty string: the example would then
mount `/secrets/vault-key`, potentially retargeting the mount. Ensure the
provider variable points to the intended directory.

Changing the access mode changes the container's creation fingerprint. `up`
stops on that mismatch; use `sshpod rebuild <workspace> --provider <name>` to
apply it. `false` and omission are equivalent. A legacy container without a
fingerprint is resumed without this check and needs a rebuild to apply the
mode.

On SELinux-enforcing hosts, a host bind may be unreadable without a label
option. sshpod does not add label options to explicit mounts. Compose
workspaces still reject the Dev Container `mounts` property.

### Named volumes under non-root home directories

Rootless Podman can create missing ancestors of a mount target as container
root. A mount at `/home/vscode/.local/share/mise` can therefore leave
`/home/vscode/.local` unwritable to `vscode`, causing a hook that creates
`$HOME/.local/bin` to fail.

Create the missing directories with the intended ownership in the image,
before Podman mounts the volume. For a Dockerfile whose base already contains
the `vscode` user and group, run this in a root build step.

```dockerfile
RUN install -d -o vscode -g vscode /home/vscode/.local \
    /home/vscode/.local/share /home/vscode/.local/share/mise
```

To also opt into Podman's ownership change for a dedicated named volume, use
a string mount in a standalone `devcontainer.json`.

```json
{
  "mounts": ["type=volume,source=infra-mise-data,target=/home/vscode/.local/share/mise,U=true"]
}
```

`U=true` recursively changes the volume's contents to match the container
process UID and GID. It leaves the mount's parent directories in the image
filesystem untouched. Podman uses the process identity from `containerUser`
or the image's `USER` even when `remoteUser` selects a different session
user. Check ownership before
using this option on a shared or populated volume, since other containers may
rely on the existing ownership. Use `sshpod rebuild` to apply the mount change
to an existing workspace. [Podman volume options](https://docs.podman.io/en/stable/markdown/podman-run.1.html#mount-type-type-type-specific-option)

### Variables and tool settings

The planner resolves `${localWorkspaceFolder}`, `${containerWorkspaceFolder}`,
their `Basename` variants, `${localEnv:NAME}` and `${devcontainerId}`.
The ID identifies a workspace, provider and checkout and survives rebuilds.
Session environment values can also use `${containerEnv:NAME}`. An unset
environment variable expands to an empty string or to the fallback after a
second colon. Substitution preserves argument boundaries in array-form hooks.
Use that form when a value can contain whitespace or shell syntax. Shell-form
hooks accept simple substituted words and preserve native shell expressions.

`${localEnv:NAME}` and its alias `${env:NAME}` read the **selected provider's**
environment, not the client's. This differs from tools that read the machine
running the CLI. For the local provider that is sshpod's own environment. For
an SSH provider it is the environment of a non-interactive remote command:
login profiles such as `~/.profile` are not sourced, and the client's
`SendEnv` and the server's `AcceptEnv` decide which client variables arrive.
Some shells, such as dash, drop names that start with a digit from the
environment they pass on, so sshpod reads each such name with its own
`printenv` run directly by the remote login shell; if that login shell drops
the name, it reads as unset. `sshpod check` prints a note when a configuration reads
provider variables; it never reads them itself. `sshpod exec --env NAME`
still reads the client's environment.

On an SSH provider, each operation (`up`, `rebuild`, `ssh`, `exec`, and the
others that load the project) reads every variable the configuration
references before resolving it, in one batched round trip for the names that
are shell identifiers plus one call for each distinct name that starts with a
digit, then reuses those values for
the rest of the operation. The values are frozen at that first read: a
variable that a hook changes is seen only by the next operation. `ssh --start`
reloads the project before the session and reuses the values startup read,
unless the provider's configuration (host, `sshArgs`, Podman command) changed
in between, in which case the session reads them again; a name that only the
reloaded configuration references is read then, never treated as unset. Only resolved properties are read: unknown properties and
`secrets` never cause a read. The read keeps the values only in memory and never
writes them to disk, to logs, or into its error messages. A substituted
value then follows its property's existing handling: for example,
`containerEnv` goes into the private environment file and Feature options
into the private build configuration. An unset variable and an empty one remain distinct, so a
fallback applies only when the variable is unset. The read fails, rather than
treating anything as unset, when the provider is unreachable, `printenv` is
missing, the output is malformed or invalid UTF-8, or a limit is exceeded:
at most 256 names and 16 KiB of names per read, 64 KiB per value, and 1 MiB
of values in total. The read times out after 30 seconds. A failed read reports
the provider and the exit status, timeout, or limit, but never the remote
output, which can contain values; a rejected value names the first property
that references it, such as `runArgs[1]` or `containerEnv.TOKEN`.

On SSH, Feature options and `containerUser`/`remoteUser` are resolved once.
A provider value that itself contains `${...}` is rejected for Feature
installation instead of being expanded. The local provider still expands such
a value a second time.

Tool settings belong to the client that consumes them. For example, run
`sshpod customizations myproject --tool vscode` to print that project's
resolved VS Code settings as JSON. Omit `--tool` to print all project tool
namespaces. This command also works when the container is stopped.

### Configuration changes

New containers carry a SHA-256 fingerprint of creation settings, including
the image reference or Dockerfile path, contents, context path, arguments and
stage, resolved mounts, workspace folder, container environment and user,
user namespace mode, init, security options, canonical capability additions, network mode, and
creation hooks. Empty capability sets preserve existing fingerprints; spelling,
order, prefixes, and duplicates do not change identity. Grants and status
observations never enter the fingerprint. Feature settings, the lockfile and local
Feature contents also participate in the fingerprint. The runtime settings
Features request derive from these inputs and are not compared separately, so
an unchanged `up` performs no Feature build, and containers created before
Feature runtime settings were applied resume without a rebuild. A mismatch stops
`up` and preserves the current container. For standalone containers created with
drift details, the error lists the changed creation settings. It shows names
only for container environment and build arguments. Literal numeric runtime
options can include the old and new values. Session-only settings such as
`remoteEnv` stay outside the creation fingerprint.

Mounts are matched by their container target, which is unique within a
container, not by their position in `mounts`. Each mount that differs is
listed once, by what it is:

```text
Changed creation settings:
  mounts: + volume worktrees -> /workspaces/worktrees
  mounts: - bind /srv/cache -> /cache (readonly)
  mounts: /home/dev/.config: source dev-config -> shared-config
  runArgs[0]: --pids-limit=4096 -> --pids-limit=4097
```

`+` is an added mount, `-` a removed one, and a target followed by a colon is a
mount whose type, source, target spelling, or options changed. The same mounts
in another order are reported as `mounts: order changed`. Volume names, targets,
types, and bind-mount source paths are printed: a bind source is a path on the
provider that `podman inspect` and the project's own configuration already
show, and it is what tells two bind mounts apart. An option value is printed
only when it is one of the fixed words or numbers its key defines, such as
`readonly=true`, `bind-propagation=rslave`, or `tmpfs-size=64m`; any other value
shows as `<redacted>` after the option name, and a field whose name Podman does
not define shows as `<redacted>` alone, because the explanation is printed
before Podman validates the mount. A string mount that uses CSV quoting,
repeats a field, names an unknown type, or takes a comma or a field name from a
variable is not described and is reported by its position:
`mounts: + mounts[3] (not described: its fields are quoted, repeated, unknown
or supplied by a variable)`. Targets are compared as Podman cleans them,
so `/cache/` and `/x/../cache` are one target. Changes to `workspaceMount` and
`mounts` come first, followed by other settings in name order. Indexed
settings are ordered by number within a setting. The list shows at most twelve
lines after mounts are matched, followed by the number of remaining changes.
The number in `runArgs[N]` is the element's position in `runArgs`, as in the
other diagnostics. An option that is no longer configured is shown as
`runArgs: removed (option N of this container's record)`, because the record
numbers only the options it holds.

If a string mount uses a variable and the resolved mount has withheld
options or ambiguous fields, `up` and `rebuild` withhold raw `podman create`
diagnostics. A Podman refusal names `workspaceMount` or `mounts[N]` as the
reason for withholding. The failure may be unrelated to the mount. Write the
substituted option as a literal in `devcontainer.json` to see Podman's message.
Literal mounts keep their normal diagnostics.

Containers created by sshpod 0.8.2 recorded only the position and a digest of
each mount. They resume as before. An added mount is still described in
full. A different mount at the same position is reported by that position and
what it holds now, such as `mounts: mounts[1] changed; now volume other ->
/home/dev`, because the record cannot show what was there before. A removed one
is named by its earlier position, such as `mounts: - earlier mounts[3]`. A
rebuild records the full description.

The details are encrypted and authenticated with a key kept in the client's private
configuration directory. A container with only a fingerprint reports that it
has no record of the details. A client without the key, such as a second
client, reports that it cannot read the record. Restore the creation
settings to resume, or run `sshpod rebuild myproject --provider sandbox` to
apply the changes. Older managed containers can still be resumed with a
warning that their compatibility could not be verified.
Host mode appends canonical `network_mode: "host"` after capability additions;
absence omits the field and preserves existing v1 fingerprints. Both accepted
network spellings have the same identity. Adding or removing host mode requires
explicit rebuild. Legacy fingerprint-less containers are reused without drift
checks, so a newly configured host mode takes effect only after rebuild.
Raw options append an ordered `raw_run_args` list after `network_mode`, omitted
when empty to preserve existing fingerprints. Exact argument spelling, values,
and order affect identity; diagnostic indices and approvals do not. Changing
raw options requires rebuild. Legacy containers without fingerprints require
rebuild before newly requested raw options take effect.
`overrideCommand: false` appends `override_command: false` last; omission and
`true` omit the field and keep existing v1 fingerprints. Switching either way
requires rebuild, including for containers that match the pre-relabel
default-mount fingerprint. A legacy container without a fingerprint cannot
show which command it runs, so `up` refuses it when `overrideCommand` is
false, before `initializeCommand` runs; rebuild it.

New default image/Dockerfile mounts include shared relabeling in their fingerprint.
Existing containers with the exact pre-relabel default-mount fingerprint still
resume, with a warning before lifecycle hooks only when SELinux is enabled.
Hosts without SELinux receive no relabel migration warning. On SELinux-enforcing hosts,
`sshpod rebuild myproject --provider sandbox` is recommended to acquire the fix;
rebuild is not forced. Rebuilding once records the corrected mount and removes
the migration warning. Any other creation-setting change still reports drift.
Explicit `workspaceMount` configurations retain their fingerprints. Legacy
containers without fingerprints keep their compatibility warning; rebuild also
gives them the new default mount. A successful rebuild loses the old container's
writable layer; save anything needed there first.

The fingerprint tracks the configured image reference and Dockerfile itself.
Changes to a tag's registry contents or other files in the build context are
outside its coverage. Changes to per-session environment and user settings
take effect on the next session. An explicit rebuild always prepares the image
again, including when only Dockerfile build-context contents have changed.
Podman's normal image pull and build cache policies apply.

Rebuild keeps the original container until the replacement starts and its
creation and start hooks finish. A failed build leaves the old container in
place. A failed replacement restores the original container and its prior run
state. If rollback restarts the original container, restore its original Dev
Container configuration and run `sshpod up` to resume any unfinished hooks,
including its start hook. A successful replacement discards the old writable layer and retains the
checkout and named volumes. Hooks run against the shared checkout and volumes,
so any writes they make there persist across rollback. If a rebuild is
interrupted, run the same rebuild command from the same client configuration
to recover. It reports whether it restored the old container or finished
cleaning up an already committed replacement.

For image and Dockerfile workspaces, `runArgs` accepts one `--userns` option,
one bare `--init` flag, one `--network` option, and repeated `--security-opt` and
`--cap-add` options in any order, plus the vetted raw options described below.
The valued `--userns` option accepts
both `["--userns=keep-id"]` and `["--userns", "keep-id"]`. The value
may also be `keep-id:uid=N,gid=N`, with ASCII decimal IDs in the unsigned
32-bit range. Leading zeros are preserved, including IDs longer than 32 digits.
Omission and an empty array both allow automatic mapping. Equivalent joined and split
forms produce the same creation argument and container fingerprint.

Option names must be literal. Namespace values can use provider environment expressions,
such as `["--userns", "${localEnv:NAMESPACE:keep-id}"]`. The legacy singleton
`["${localEnv:PROVIDER_RUN_ARG}"]` remains supported only when it resolves to a
complete `--userns=keep-id` argument, optionally with the UID/GID mapping.
That slot must consist entirely of complete `${...}` expressions, with no literal
text outside them. Substituted text cannot introduce another option. Elements and
resolved values are limited to 4096 bytes. Duplicate single-valued options, missing or invalid
values, and unrecognized options fail with the original element's zero-based index.
Diagnostics redact environment
defaults in `localEnv`, `env`, and `containerEnv` expressions and never display
resolved values. A rejected `--env`, `-e`, or `--env-merge` argument is shown
with its variable name and `<redacted>` in place of the value; an assignment
written as the next element is not repeated at all. Set container variables
with `containerEnv`. Oversized elements are shown only as a bounded prefix. Variable
lookup failures retain their cause; SSH disconnects remain provider errors.

`sshpod check` aggregates these errors with other runtime exclusions and reports
when a valid argument structure still needs provider variable resolution.
`up` and `rebuild` reject invalid arguments before `initializeCommand` runs.
Unlisted raw arguments are never forwarded. Compose configurations with
`runArgs` fail validation at `/runArgs` before environment lookups or
`initializeCommand` runs. For library-built Compose values, the runtime reports
one unsupported `runArgs` setting without parsing or resolving its elements.

### Vetted raw runtime options

For trusted image and Dockerfile configurations, approve raw options with
`sshpod up myproject --provider sandbox --allow raw-run-args`, the equivalent
`rebuild` flag, or `allow: [raw-run-args]` in that provider's user configuration.
A provider grant covers **every workspace on that provider, including `--repo`
clones**. Neither repository content nor container labels can grant approval.
One-run grants are never persisted; there is no per-workspace approval.
Revocation leaves existing containers usable until rebuild. `ssh --start`
requires a provider grant when it needs to create a container.

Each option must be one `--name=value` array element. Names are literal and
case-sensitive: variables cannot select an option. Values may use project
variables, such as `--shm-size=${localEnv:SHM:1g}`. sshpod resolves them on
the provider before validating the result. Detached values, short forms,
positional arguments, and `--` are rejected. Values follow these grammars:

| Option | Value |
| --- | --- |
| `--shm-size` | Positive integer size, at most `64g` |
| `--memory`, `--memory-reservation` | Integer size from `6m` through `1024g` |
| `--cpus` | Decimal greater than zero and at most `1024`, with at most three fractional digits; digits required on both sides of a decimal point |
| `--pids-limit` | Integer from `1` through `4194304` |
| `--ulimit` | `nofile=soft:hard` or `nproc=soft:hard`, with `1 <= soft <= hard <= 1048576` |
| `--hostname` | RFC 1123 hostname: 1–63 ASCII letters, digits, or hyphens per dot-separated label; no leading/trailing hyphens or dots; at most 253 characters total |

Sizes use bytes by default or a case-insensitive `b`, `k`, `m`, or `g` suffix
with powers of 1024. Integers contain only ASCII decimal digits. Each option
may appear once, except `--ulimit` may appear twice with different limit types.
For example:

```json
{
  "image": "alpine",
  "runArgs": ["--shm-size=1g", "--cpus=2.5", "--ulimit=nofile=1024:65536"]
}
```

sshpod validates values and forwards each resolved element as one argv entry
after typed options and before `--entrypoint` in `podman create`. The existing
SSH transport quotes each argument. No file paths are eligible, no working
directory changes, and no relative-path resolution or file upload occurs.
Values are non-secret and visible in diagnostics and host/container inspection.

Every unlisted option stays rejected, including `--env-file`, `--add-host`,
`--sysctl`, `--dns*`, `--device*`, `--log*`, `--oom-*`, `--cgroup*`,
`--memory-swap`, and `--cpu-*`. Management overrides such as `--name`, `--rm`,
`--detach`, `--entrypoint`, labels, users, and mounts remain unavailable.
Typed options retain their own validation and independent approvals:
`raw-run-args` never grants host networking, capabilities, or security
relaxations, and never enables privileged execution, `ALL`, or `SYS_ADMIN`.
The allowlist is deliberately small; further options need their own issue.
Podman versions and host limits can still reject a validated request.

`check` reports advisory approval requirements and one
`Raw runtime option: runArgs[i] --name=value` line per element. `up` and
`rebuild` report approved options before hooks or creation. Creation and
replacement require approval before initialization, builds, or journaling.
`status` reports `recorded_raw_run_args` from the versioned
`sshpod.raw-run-args` creation label: ordered option names only, never values.
These are recorded requests; effects are not fully observed. Missing or
malformed metadata remains unavailable and never establishes approval.
Older binaries that reserve `raw-run-args` reject this grant; remove it before
downgrading.

Host networking accepts only `["--network=host"]` or `["--network", "host"]`.
Other modes, variables, case variants, whitespace, suffixes, comma lists, and
all repeated occurrences (including identical ones) are rejected. Values are
never resolved or opened as paths. The alias `--net` is always rejected with
guidance to use `--network=host`. Port-publishing flags `-p`, `--publish`, `-P`,
and `--publish-all`, including combined short forms, are always rejected.
Omission leaves Podman's default unchanged and emits no network argument.
Dockerfile `build.options` network handling is independent.

Approve host networking with `sshpod up myproject --provider sandbox --allow
host-network`, the equivalent rebuild flag, or the provider's `allow:
[host-network]`. Approval precedes initialization, image builds, container
creation, and rebuild journaling. `ssh --start` uses provider grants only.
Repository settings cannot approve themselves; revoking a grant does not block
reuse of an existing container.

Host mode removes network isolation by sharing the provider's network namespace,
including host-loopback services. Broad application binds can expose services
on host interfaces. Approval neither reserves ports nor changes host port
permissions. Coordinate ports with host services and other workspaces.
`status` reports the observed network mode alongside security options and
capability additions in one bounded inspection, including stopped containers.
Unknown names become `other network`; namespace paths and container joins use
fixed labels without revealing their values. Unavailable observations stay
unavailable and never use configuration as a substitute.

`capAdd` and `--cap-add` accept literal Linux capability names, for example
`"capAdd": ["NET_RAW"]`, `"runArgs": ["--cap-add=cap_net_raw"]`, or
`"runArgs": ["--cap-add", "Net_Raw"]`. ASCII case and one optional `CAP_`
prefix are normalized to uppercase without the prefix. Property and flag
entries form one sorted, deduplicated set, with one `--cap-add <NAME>` pair
per capability. Every entry is validated before merging.

Every explicit addition needs a `cap-add:<NAME>` grant, including default
capabilities such as `CHOWN`. Inherited defaults create no approval requirement.
Provider grants cover every workspace on that provider, including `--repo`
checkouts. `ALL`, `SYS_ADMIN`, and numeric `21` are always rejected, including
when hidden in whitespace or comma lists. Other comma lists, whitespace, numbers,
unknown names, repeated prefixes, empty values, and Unicode lookalikes are invalid.
Variables are rejected even when incomplete; capability values never undergo
substitution. The legacy whole-argument namespace slot cannot resolve to a
capability flag. Property errors identify `/capAdd/<index>` and show an escaped,
bounded, redacted value. Entries are limited to 4096 bytes.

Adding or removing a capability requires rebuild. `"capAdd": []` is identical
to omission. For rootless Podman, capabilities apply within the user namespace;
approval cannot guarantee that networking or other privileged operations will work.

`securityOpt` and `--security-opt` accept exactly these case-sensitive tokens:

| Token | Required approval |
| --- | --- |
| `label=disable` | `selinux-label-disable` |
| `seccomp=unconfined` | `seccomp-unconfined` |
| `apparmor=unconfined` | `apparmor-unconfined` |
| `no-new-privileges` | None |

For example, `"securityOpt": ["label=disable", "no-new-privileges"]` is
equivalent to `"runArgs": ["--security-opt=label=disable", "--security-opt",
"no-new-privileges"]`. Both sources are combined, sorted, and deduplicated;
all four tokens can coexist. Empty arrays request nothing. Every occurrence
is validated, so a valid property cannot override an invalid argument.
Variables, `seccomp=<path>`, `unmask=...`, and `no-new-privileges=true` or
`false` are rejected without accessing host files. Property diagnostics use
`/securityOpt/<index>` and show the rejected value, with environment defaults
redacted and long values truncated.
Changing the effective set changes the container fingerprint and requires
`rebuild`; order, duplicates, and equivalent spellings do not. Failed creation
is never retried with weaker options. Compose `securityOpt` remains unsupported.

For image and Dockerfile workspaces, `"init": true` or `runArgs: ["--init"]`
requests an init process to reap child processes and forward signals. sshpod
passes exactly one `--init` to `podman create`, then starts the container.
No additional approval is required.

| `init` property | Without `--init` | With one `--init` |
| --- | --- | --- |
| Omitted | No init request | Enabled |
| `false` | No init request | Conflict |
| `true` | Enabled | Enabled, emitted once |

`--init` takes no value: `--init=true`, `--init=false`, and `--init=` are rejected.
A following element is parsed independently, so `["--init", "false"]` fails on
the positional argument. Repeated `--init` flags fail, even when the property is
true. Option names cannot come from variables, and `--init-path` is unsupported.
Conflicts keep the `Unsupported:` diagnostic prefix in `sshpod check` and stop
`up` and `rebuild` before initialization hooks or container creation. Top-level
`"init": true` remains unsupported with Compose; configure its service instead.

Enabling or disabling init changes the creation fingerprint and requires
`sshpod rebuild`. Property true, the bare flag, and their combination produce
the same fingerprint and reuse the existing container. Omission and explicit
false keep existing fingerprints and argv unchanged: they make no init request
and preserve Podman's host defaults, rather than forcing `--init=false`.

If creation with init enabled fails, sshpod preserves the original command,
exit status, and diagnostic and adds a conditional hint: if Podman reports a
missing init binary, install catatonit on the Podman host or fix `init_path` in
`containers.conf`. It never retries without init. Mounting over `/run` can hide
Podman's injected `/run/podman-init` binary and cause startup to fail; avoid
shadowing that path. The creation hint does not apply to start failures.

### Host requirements

`hostRequirements` is advisory. sshpod runs on existing machines, so it
compares `cpus`, `memory`, and `storage` with the provider and warns when the
host falls short; it never fails, applies limits, or changes the container,
its approvals, or its fingerprint. Equal values count as met. A fact sshpod
cannot read is reported as unknown, never as a pass.

- Sizes follow the schema spelling `^[0-9]+(tb|gb|mb|kb)?$`; no suffix means
  bytes. The schema does not define a base, so sshpod deliberately uses powers
  of 1024 (`4gb` is 4294967296 bytes), matching `MemTotal` and `df -k`.
  Explicit `null`, wrong types, overflow, and unknown fields are rejected with
  the property path.
- The facts are logical CPUs (`nproc`, honoring the host rather than OpenMP
  variables, or `getconf _NPROCESSORS_ONLN`), `MemTotal` from `/proc/meminfo`,
  and the available space reported by `df -P -k` where the checkout lives.
  They are read on Linux hosts only and are unknown elsewhere. With a Podman
  machine they describe the host, not the virtual machine. Each command is
  bounded by `timeout 5` when available.
- Storage is measured only at a path sshpod computed: the local checkout or
  the SSH checkout. The nearest existing directory is measured without
  creating anything; if it resolves through a symlink outside the requested
  path, storage is unknown.
- `up` reads the facts in its existing Podman version check after preparing
  the source, so a first `--repo` clone is measured after it was written. It
  warns and proceeds. `rebuild` does not compare capacity yet.
- `check` lists the comparison as a provider check; `check --provider` prints
  each unmet or unknown requirement as a warning and still exits successfully
  when nothing else is wrong. Without a workspace, SSH storage is an estimate
  for the default checkout directory under the login directory.
- `doctor --provider` reports the facts as inventory without comparing them.
- A GPU request (`true`, `"optional"`, or an object) warns once that sshpod
  does not configure GPU access. `false` is quiet. sshpod never adds GPU or
  device options.

Current runtime exclusions include Feature mounts, entrypoints, lifecycle hooks
and other Feature runtime properties beyond `init`, `capAdd` and
`securityOpt`, unpinned transitive OCI Features, other `runArgs`,
and user UID updates. Secrets metadata and unknown extensions remain inert.

## Direction and scope

Remote hosts must already exist, be reachable through OpenSSH, and have Podman and
Git installed as needed. sshpod manages workspace/container lifecycle; it does not
provision machines, implement SSH, replace Podman, manage IDEs, or orchestrate AI
agents. Kubernetes, Docker as a runtime, cloud providers, generic plugins, and the
broader DevPod provider ecosystem are deliberately outside its scope.

The long-term use case is persistent remote compute for humans and coding agents
such as Codex, Claude Code, and OpenCode, so the user's laptop need not remain
online. External tools such as Herdr, Moch, and tmux remain responsible for agent
and session management.

## Roadmap

- Evaluate `containerUser`, `remoteEnv`, and `containerEnv` image defaults separately.

See [runtime support](#runtime-support) for current capabilities and the
[runtime compatibility matrix](#runtime-compatibility-matrix) for tested
workflows.

## Feature guides

- [Provider readiness and compatibility](docs/preflight.md) for checking a host and checkout before startup.
- [Git URLs and refs](docs/git-ref.md) for managed checkouts.
- [Compose workspaces](docs/compose.md) for development services.
- [JSON output](docs/json-output.md) for scripts and automation.
- [Personal dotfiles](docs/dotfiles.md) for shell and editor setup.
- [OpenSSH and editor access](docs/openssh.md) for a workspace SSH server.
- [SSH agent forwarding](docs/agent-forwarding.md) for Git and signing in OpenSSH sessions.
- [Session secrets](docs/session-secrets.md) for private files on container tmpfs.
- [Session environment overrides](docs/session-environment.md) for local env files and per-command values.
- [Workspace identity](docs/workspace-identity.md) for scripts running inside a workspace.
- [Lifecycle progress](docs/progress.md) for timestamps, colors, and verbosity.
- [Workspace provisioning logs](docs/workspace-logs.md) for the latest startup or rebuild attempt.

## Development

See the [architecture guide](docs/architecture.md) for module responsibilities,
workspace lifecycle, and where to put tests.

Run `just test` for formatting, tests, strict Clippy, and Rust API documentation.
Ordinary tests need neither Podman nor SSH. `just ci` adds dependency checks.
Run `just coverage` with `cargo-llvm-cov` and the Rust `llvm-tools` component to
measure the default Rust test suite. Hosted CI also requires the Linux live
workflows and a generated coverage artifact.
The parser conformance suite uses a pinned, offline copy of the official base
schema; `just devcontainer-schema-check` is the opt-in network check for upstream
schema drift.

```sh
cargo fmt --check
cargo check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo doc --locked --no-deps
```

Run `just test-integration` for the Ubuntu, Rust, Dockerfile and lifecycle tests.
This opt-in suite starts with an empty, private Podman store. It needs Linux,
registry access, disk space for the images, util-linux `script`, and GNU
`timeout`. It removes its containers, images and temporary projects on success
or failure. An unavailable local Podman runtime prints a skip reason. The
Feature cases additionally require `devcontainer` on PATH and access to GHCR
and Docker Hub. The suite reports their skip when the CLI is unavailable.

The additional opt-in Alpine runtime tests use the normal rootless Podman store. The OpenSSH test
also requires Python 3, Git, OpenSSH client/server tools and available loopback
ports. It starts disposable SSH and Git servers and uses a generated identity.

```sh
cargo test --test live_podman -- --ignored
cargo build --locked
python3 tests/live/openssh.py target/debug/sshpod
python3 -B tests/live/openssh.py target/debug/sshpod --forward
python3 -B tests/live/openssh.py target/debug/sshpod --rust --forward
SSHPOD_TEST_SIGNING=1 python3 tests/live/openssh.py target/debug/sshpod --rust
```

On an SELinux-enforcing host, run the focused default-mount regression with:

```sh
cargo test --test live_podman selinux_default_mount_runs_hooks -- --ignored --nocapture
```

It creates disposable checkouts under `HOME`, runs `postCreateCommand` through
the default mount, and verifies that two containers can read the same checkout.
It prints a skip reason when SELinux is not enforcing, `HOME` is unsuitable, or
Podman is absent. It uses the normal rootless Podman store and needs Alpine or
registry access. The existing live smoke tests remain useful on hosts without
SELinux; live tests are never required by the default test suite.

On native Linux Arm64, add `--require-arm64` to the loopback OpenSSH test.
It checks the runner and workspace architecture as well as the full session
workflow.

To exercise the combined Dockerfile, Feature and TCP workflow on a
separate host that you authorize for testing, run the command below. The host
needs rootless Podman, tar and the Dev Container CLI described above. The test
creates a unique checkout and container, removes them after the run and leaves
Podman's image cache available for subsequent builds.

```sh
python3 -B tests/live/remote_features.py target/debug/sshpod --host sandbox
```

The `--rust` run uses the pinned Rust project and its preinstalled Git and
OpenSSH tools. `SSHPOD_TEST_SIGNING=1` exercises literal and file-based public
signing keys with and without a temporary in-container agent. The Alpine
variant installs the signing tools when this option is enabled.

`sshpod -V` prints the package version. `sshpod --version` also includes the source
commit in parentheses when available. Git checkouts show the first nine hex
digits and the commit date. Cargo packages show the nine digits alone.

See [Releasing](RELEASING.md) for signed bumps, publication, and recovery.

This project uses the BSD-3-Clause license and adapts engineering conventions from
[cron-when](https://github.com/nbari/cron-when).
