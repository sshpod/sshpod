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

sshpod checks `.devcontainer/devcontainer.json`, then `.devcontainer.json`, then
`.devcontainer/<folder>/devcontainer.json`. If several nested configurations are
available, an interactive terminal prompts for one. In scripts, select it with
`--config .devcontainer/rust/devcontainer.json`. sshpod saves the selection for the
workspace and provider. If no configuration is found, `up` reports the checked
locations and stops.

[D2 source for the local workflow](docs/local-workflow.d2)

## Quick start with an SSH provider

Use an OpenSSH host, address, or alias for a Linux VM with Podman and Git. If the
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
or `--ref` to select a branch, tag, or commit. For private repositories, use an
SSH URL or set up a Git credential helper on the provider. From a local clone,
`sshpod up myproject --provider sandbox` can infer the URL from `remote.origin.url`.
Later starts reuse the remote checkout and its local edits. Run
`sshpod pull myproject --provider sandbox` to
[fast-forward a clean checkout](docs/git-ref.md#refresh-an-existing-checkout).

### Keep remote agents running

A running workspace stays up when a client disconnects. You can set
`"shutdownAction": "none"` explicitly in `devcontainer.json`. Run
`sshpod down` when you want to stop the workspace and its processes.

For persistent agent sessions inside the container, configure its SSH server
and add the alias printed by [`sshpod ssh-config`](docs/openssh.md) to Herdr:

```sh
herdr machine add myproject.sandbox.sshpod
```

Herdr reconnects to the remote server and running panes after client loss.
Use the provider's SSH alias when the agents should run on the Podman host
itself. See [Herdr machine setup](https://herdr.dev/tui/docs/connecting-machines/#add-a-machine)
for remote setup and authentication.

On systemd providers, `sshpod doctor --provider sandbox` can flag disabled
[login lingering](docs/preflight.md). Host logout policy can affect rootless
Podman. A workspace can keep doing work with no attached clients, so sshpod
leaves it running until explicitly stopped or the provider stops it.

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

## Check, diagnose, and troubleshoot

Use these read-only commands to check a host and checkout before the first
start or inspect a failed provisioning attempt.

```sh
sshpod doctor --provider sandbox            # Podman, SSH authentication, Git and checkout tools
sshpod check --provider sandbox             # Dev Container compatibility plus provider readiness
sshpod status myproject --provider sandbox  # state, checkout, Git ref and pending setup
sshpod logs myproject --provider sandbox    # timeline of the latest up or rebuild
```

For more detail during a startup attempt, run `up` with debug logging. This
can build and start the workspace.

```sh
SSHPOD_LOG_LEVEL=debug sshpod up myproject --provider sandbox
```

| Symptom | What to do |
| --- | --- |
| A lifecycle hook or dotfiles installer failed | Fix the cause, then run `up` again (or `ssh --start`) to resume at the pending step. |
| `up` reports changed creation settings | Restore the previous settings or apply the changes with `rebuild` for a standalone container. For Compose, follow the [replacement workflow](docs/compose.md). |
| A rebuild was interrupted | Run the same `rebuild` command again to restore the original container or finish the replacement. |
| The SSH host is unreachable | Run `doctor --provider <name>`. `status` and `logs` still show the saved details offline. |
| A project uses unsupported settings | Run `check` to see which settings fail static compatibility checks before starting. |

See [provider readiness](docs/preflight.md), [provisioning logs](docs/workspace-logs.md),
and [lifecycle progress](docs/progress.md) for details.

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

For a rootless SSH host where the login UID and GID are both 1000, the verified
Rust example adds these two properties to its `devcontainer.json` before
committing it to the project origin:

```json
{
    "runArgs": ["--userns=keep-id"],
    "remoteUser": "vscode"
}
```

The pinned image's `vscode` user then runs Cargo and can write to the remote
checkout. For different host IDs, set `--userns=keep-id:uid=1000,gid=1000` to map
the host account to the image user's IDs. The live Rust permissions test
runs PID 1 and Cargo as separate non-root users and checks host file ownership
before and after a restart.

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
`--env-file PATH`. For an OpenSSH client or an editor with Remote SSH support,
run an SSH server in the container and print a host entry with
`sshpod ssh-config demo --provider vm --check`; see
[OpenSSH and editor access](docs/openssh.md) and
[agent forwarding](docs/agent-forwarding.md).

`status` shows the provider, container, Podman state, checkout path, saved
configuration and any incomplete setup. For a running container, it also
shows the start time, approximate uptime, and Podman's health status when
available. `down` stops the same container ID, and
the writable layer, source and volumes survive the next start. Repeated
`up` reuses a running container. sshpod verifies all three ownership labels
before entering, starting or stopping an existing container.

`sshpod delete myproject --provider sandbox` removes that provider's container
and its local target binding. Its writable container layer is discarded.
Bind-mounted files, the provider checkout, named volumes and other targets are
preserved. If the managed container is already missing, delete clears the
remaining target binding.

### Git and SSH signing

sshpod leaves host and container Git configuration under your control. It
does not write signing settings, install a signing helper, copy private keys,
or mount an agent socket. A literal public `user.signingkey` continues to use
the signer Git selects, including native `ssh-keygen -Y sign -U` when a
matching agent is available. An agent explicitly forwarded to an SSH host
requires separate configuration to be available inside a container.

Review a project's Dev Container configuration before starting it. Its
`initializeCommand` runs as your user on the selected host, its mounts grant
the declared host access, and its lifecycle commands run inside the container.

## Providers and configuration

Run `sshpod <command> --help` for command options. Running `sshpod` without
arguments lists workspaces in text format.

```text
# Workspaces
sshpod
sshpod list [--output text|json]
sshpod up <workspace> [--provider <name>] [--config <path>] [--repo <url>] [--ref <ref>]
sshpod up <git-url> [--provider <name>] [--config <path>] [--name <workspace>] [--ref <ref>]
sshpod down <workspace> [--provider <name>]
sshpod rebuild <workspace> [--provider <name>]
sshpod delete <workspace> [--provider <name>]
sshpod status <workspace> [--provider <name>] [--output text|json]
sshpod logs <workspace> [--provider <name>]
sshpod pull <workspace> [--provider <name>]

# Sessions
sshpod ssh <workspace> [--provider <name>] [--start] [--env <NAME[=VALUE]>]... [--env-file <path>]...
sshpod exec <workspace> [--provider <name>] [--env <NAME[=VALUE]>]... [--env-file <path>]... -- <command> [args...]
sshpod forward <workspace> [--provider <name>] [--close-wait <seconds>] [[LOCAL:]REMOTE]
sshpod ssh-config <workspace> [--provider <name>] [--port <port>] [--user <user>] [--check] [--forward-agent]
sshpod customizations <workspace> [--provider <name>] [--tool <name>]

# Providers and diagnostics
sshpod provider list [--output text|json]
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
when needed. Use `--output json` with `list`, `status`, `provider list`, and
`doctor` for [scripts](docs/json-output.md).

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
and selected connection-related `-o` options. For example, use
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

### Runtime support

- Use [Compose workspaces](docs/compose.md) with a selected service and one
  Compose file on a local or SSH Podman provider.
- Use an image with `/bin/sh` and `sleep`, or build a Dockerfile with a
  configuration-relative path and context. Dockerfile builds support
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
- The Feature builder stages its configuration in a private directory on the
  provider. It removes this directory on completion and traps HUP, INT and
  TERM during the build. A disconnected build can finish on the provider.
  After a hard kill or host crash, check for leftovers with
  `find /tmp -maxdepth 1 -type d -user "$(id -un)" -name 'sshpod-feature.??????????'`.
  Once your builds have stopped, set `dir` to the exact leftover directory,
  verify its owner and permissions using `stat -- "$dir"` and remove that directory with
  `rm -rI -- "$dir"`. Feature options can appear in generated image layers
  and build caches. Keep credentials out of Feature options.
- Feature installers run as root during the image build. Review the Feature
  and its dependencies before starting the project. Image-baked tools and
  environment variables work. If Feature metadata requests additional
  runtime behavior such as a mount, capability or lifecycle hook, sshpod
  reports the unsupported property before creating the workspace container.
- The default source bind mount targets `/workspaces/<workspace>` or the
  configured `workspaceFolder`. String-form `workspaceMount` and string or object entries in `mounts`
  can override or extend it. Rootless Linux users can specify
  `"runArgs": ["--userns=keep-id"]`.
- `containerEnv` and `containerUser` apply at creation. `remoteEnv` and
  `remoteUser` apply to sessions and container hooks. Workspace path variables
  resolve on the selected provider, `${localEnv:NAME}` reads its environment,
  and `${containerEnv:NAME}` in `remoteEnv` reads the container configuration.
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
  shell. `sshpod exec` runs the requested command directly.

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

These runs used Linux amd64 and rootless Podman. The separate host ran Debian
13 and Podman 5.4.2. A dash indicates that the scenario was not exercised on
that target. A separate [Linux Arm64 CI job](.github/workflows/test.yml) runs
the loopback OpenSSH workflow for workspace creation, lifecycle hooks, sessions,
forwarding, and cleanup.

For base images with preinstalled development tools, sshpod warns
when a container carries a `devcontainer.metadata` image label. It does not merge
the label's defaults, hooks or security options. For example, the Rust image
advertises `remoteUser: vscode` this way, while its OCI user is root. Specify
`remoteUser` in the project config when the session needs a particular user, and
ensure that user can write the bind mount. [Fixture sources and exact digests](tests/fixtures/workflows/README.md)

### Variables and tool settings

The planner resolves `${localWorkspaceFolder}`, `${containerWorkspaceFolder}`,
their `Basename` variants, `${localEnv:NAME}` and `${devcontainerId}`.
The ID identifies a workspace, provider and checkout and survives rebuilds.
Session environment values can also use `${containerEnv:NAME}`. An unset
environment variable expands to an empty string or to the fallback after a
second colon. Substitution preserves argument boundaries in array-form hooks.
Use that form when a value can contain whitespace or shell syntax. Shell-form
hooks accept simple substituted words and preserve native shell expressions.

Tool settings belong to the client that consumes them. For example, run
`sshpod customizations myproject --tool vscode` to print that project's
resolved VS Code settings as JSON. Omit `--tool` to print all project tool
namespaces. This command also works when the container is stopped.

### Configuration changes

New containers carry a SHA-256 fingerprint of creation settings, including
the image reference or Dockerfile path, contents, context path, arguments and
stage, resolved mounts, workspace folder, container environment and user,
user namespace mode and creation hooks. Feature settings, the lockfile and local
Feature contents also participate in the fingerprint. A mismatch stops `up` and preserves
the current container. Restore the creation settings to resume, or run
`sshpod rebuild myproject --provider sandbox` to apply the changes. Older
managed containers can still be resumed with a warning that their compatibility could not be verified.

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

Current runtime exclusions include Feature-defined runtime properties, generic `runArgs`,
`waitFor`, user UID updates, and environment
probing. Secrets metadata and unknown extensions remain inert.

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

- Evaluate support for session defaults from image metadata, starting with
  `remoteUser`.

See [runtime support](#runtime-support) for current capabilities and the
[runtime compatibility matrix](#runtime-compatibility-matrix) for tested
workflows.

## Feature guides

- [Provider readiness and compatibility](docs/preflight.md) for checking a host and checkout before startup.
- [Git URLs and refs](docs/git-ref.md) for SSH checkouts.
- [Compose workspaces](docs/compose.md) for development services.
- [JSON output](docs/json-output.md) for scripts and automation.
- [Personal dotfiles](docs/dotfiles.md) for shell and editor setup.
- [OpenSSH and editor access](docs/openssh.md) for a workspace SSH server.
- [SSH agent forwarding](docs/agent-forwarding.md) for Git and signing in OpenSSH sessions.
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
