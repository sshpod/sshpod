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

The development branch supports persistent, interactive workspaces on a local
or SSH provider. The commands below describe this checkout. Install from source
to try them before the next release.

## Quick start

The project must contain a Dev Container configuration with either `image` or a
simple Dockerfile `build`. sshpod searches these specification-defined locations
in order:

1. `.devcontainer/devcontainer.json`
2. `.devcontainer.json`
3. `.devcontainer/<folder>/devcontainer.json`

If several nested configurations exist, an interactive terminal prompts for one.
Scripts and other non-interactive callers must select one explicitly:

```sh
sshpod up myproject --config .devcontainer/rust/devcontainer.json
```

The selection is saved for that workspace/provider target. If no configuration is
found, sshpod stops with an error listing the checked locations; it does not invent
a default environment or launch a container.

```sh
cargo install --path . --locked
sshpod provider add local --type local

cd /path/to/myproject
sshpod up myproject
sshpod status myproject
sshpod exec myproject -- pwd
sshpod ssh myproject
sshpod down myproject
```

The first `up` associates the logical workspace name with the current directory.
`sshpod` and `sshpod list` are equivalent. Containers are named deterministically
per workspace and provider and carry `sshpod.managed`, `sshpod.workspace`, and
`sshpod.provider` labels.

For a remote workspace, configure an OpenSSH host or alias:

```sh
sshpod provider add sandbox --type ssh --host sandbox

cd /path/to/a/git-checkout
sshpod up myproject --provider sandbox
sshpod status myproject --provider sandbox
sshpod exec myproject --provider sandbox -- sh
sshpod exec myproject --provider sandbox -- cargo test
sshpod down myproject --provider sandbox
sshpod up myproject --provider sandbox
```

sshpod asks the local Git checkout for its `remote.origin.url`, then runs `git
clone` on `sandbox` when the predictable remote workspace directory does not yet
exist. The remote host needs read access to the origin. Later starts reuse the checkout
and its local edits. SSH options, identities,
proxy jumps, and hostnames remain in `~/.ssh/config`; sshpod invokes the system
`ssh` command and does not implement or duplicate SSH configuration.

### Synchronize a local project

To start a project that exists only on your client, run the following from its
root. Both machines need Git. A local Git repository or origin is optional.

```sh
sshpod sync myproject --provider sandbox
sshpod up myproject --provider sandbox
# After editing files on the client
sshpod sync myproject --provider sandbox
```

Each explicit `sync` takes a snapshot, including uncommitted and untracked
files, using the project's `.gitignore` rules. Git also reads its standard
`$XDG_CONFIG_HOME/git/ignore` file (default `~/.config/git/ignore`). The
snapshot skips the original repository's `.git/info/exclude` and custom
`core.excludesFile` settings. Git metadata and the contents
of `.ssh` directories are excluded. Add local-only files to `.gitignore`
before the first sync. Git snapshots preserve symbolic links and omit empty
directories. Sync rejects Git submodules and nested repositories that produce
gitlinks. Exclude these directories with the project's `.gitignore` to sync the
remaining files. The checkout has its own private directory on the
provider. The client records the destination before creating it, so retrying
an interrupted first sync uses the same checkout. Keep sshpod's configuration
and temporary storage outside the project, including through symlinks.

Sync applies additions, edits and deletions. From the first sync, Git rejects incoming
changes when the remote checkout has conflicting ignored or untracked files, tracked
edits, or independent commits. Preserve any remote work you want to keep
and reconcile it before retrying. `up` and interactive sessions use the
remote checkout as it stands. An existing absolute directory on the remote
host can also be configured manually as described below.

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
active streams. Forwarding starts only on request.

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

To try this same example over SSH, leave the files in the disposable project,
register an SSH provider, and copy them to a new workspace:

```sh
sshpod provider add sandbox --type ssh --host sandbox
sshpod sync hello-remote --provider sandbox
sshpod up hello-remote --provider sandbox
sshpod exec hello-remote --provider sandbox -- cargo test --offline
```

For a project that the provider can clone from Git, use the remote quick start
above. Use the same provider on each command. The host needs Podman, Git and access to the image
registry. Edits made through the remote workspace persist in its remote checkout.

For a rootless SSH host where the login UID and GID are both 1000, the verified
Rust example adds these two properties to its `devcontainer.json` before
syncing it or committing it to the project origin:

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
carry binary data. When all three descriptors are terminals, sshpod requests a
PTY and the terminal handles signals and combines terminal output.
`sshpod ssh` tries the container's executable `$SHELL`, then Bash, then
`/bin/sh`. Both commands require an existing, running, sshpod-managed target.

`status` shows the provider, container, Podman state, checkout path, saved
configuration and any incomplete setup. `down` stops the same container ID;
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

The command surface is intentionally small:

```text
sshpod [list]
sshpod up <workspace> [--provider <name>] [--config <path>]
sshpod down <workspace> [--provider <name>]
sshpod rebuild <workspace> [--provider <name>]
sshpod delete <workspace> [--provider <name>]
sshpod status <workspace> [--provider <name>]
sshpod sync <workspace> [--provider <name>]
sshpod forward <workspace> [--provider <name>] [--close-wait <seconds>] [[LOCAL:]REMOTE]
sshpod exec <workspace> [--provider <name>] -- <command> [args...]
sshpod ssh <workspace> [--provider <name>]
sshpod provider list
sshpod provider add <name> --type local [--podman <command>]
sshpod provider add <name> --type ssh --host <ssh-config-host> [--podman <command>] [--ssh-arg <arg>]...
sshpod provider delete <name>
sshpod customizations <workspace> [--provider <name>] [--tool <tool-name>]
sshpod doctor
```

Configuration is YAML at `$XDG_CONFIG_HOME/sshpod/config.yaml`. If
`XDG_CONFIG_HOME` is unset, empty, or relative, sshpod falls back to
`$HOME/.config/sshpod/config.yaml`. Reading configuration does not create either
the file or its directory; commands that write configuration create the directory
when needed.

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

An explicit `--provider` selects the target. Otherwise sshpod uses
`defaultProvider` when it is among the eligible providers. A sole candidate
is selected automatically. Multiple remaining candidates prompt on a terminal
or require `--provider` in scripts. For a new workspace all providers are
eligible. For an existing workspace the candidates are its saved targets.

`podman` selects the executable on the provider. Each `sshArgs` entry is one
OpenSSH argument. Connection flags include `-i`, `-J`, `-F`, `-l`, `-p`
and selected connection-related `-o` options. For example, use
`--ssh-arg=-i --ssh-arg=/path/to/identity`. Use an OpenSSH host alias for
more complex settings. sshpod supplies the destination, command and terminal
mode. `doctor` checks the local `podman` on PATH.

Each target stores its source, selected configuration and, while setup is in
progress, the next lifecycle hook. An SSH source can be an existing absolute
directory on that host. Deleting a provider removes its local bindings and
leaves its containers and source directories intact.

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
| Rust Trixie, source bind mount, offline Cargo build/run/test | Passed | Passed from a remote clone | Passed from a clone and a synchronized project |
| Interactive terminal, exit status, stop/start | PTY and persistent container ID | PTY, Ctrl-C, remote edits and container state | PTY, Ctrl-C, edits and compiled binary survived restart |
| Dockerfile build | Tested relative paths, project-root context, reuse and invalid Dockerfile recovery | — | Built a Dockerfile and read a marker created by the build |
| Ordered OCI and local Features | Tested image and Dockerfile bases, options, frozen locks and drift | — | Tested frozen lock, build order, environment, restart and changed options on rebuild |
| Lifecycle hooks and named volumes | Checked ordering, concurrent hooks, attachment and volume persistence | — | Volume and source survived rollback, replacement and deletion |
| Explicit rebuild and delete | Recovered after failed hooks, competing creation and interrupted swaps | Tested replacement and removal | Restored original ID on failure and promoted a new ID on success |
| Foreground TCP forwarding | BusyBox and socat, binary streams, conflict handling and shutdown | Same checks through OpenSSH | Binary round trip over a loopback-only listener |
| Git signing across sessions | Compared host and container Git configuration bytes | Compared configuration and signed with a disposable container agent | Checked Git configuration with agent forwarding disabled |

These runs used Linux amd64 and rootless Podman. The separate host ran Debian
13 and Podman 5.4.2. A dash indicates that the scenario was not exercised on
that target. Arm64 runtime behavior remains unverified.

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

Current runtime exclusions include Compose, Feature-defined runtime properties, generic `runArgs`,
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

Checked items describe behavior verified on this branch. The runtime results
distinguish automated loopback SSH coverage from the separate-host Rust run.
[Runtime compatibility matrix](#runtime-compatibility-matrix)

### Core

- [x] Discover `.devcontainer/devcontainer.json`
- [x] Discover `.devcontainer.json`
- [x] Discover `.devcontainer/<folder>/devcontainer.json`
- [x] Parse JSONC and validate the Dev Container configuration
- [x] Resolve provider `${localEnv:NAME}` and use `${containerEnv:NAME}` in session environment values
- [x] Derive the container name from the workspace and provider on every invocation

### Dev Container compatibility

- [x] Start an `image` workspace from a pinned registry reference
- [x] Build a Dockerfile with a configuration-relative file and context, `build.args`, and `build.target`
- [x] Use Podman cache repositories and supported `build.options` for Dockerfile builds
- [x] Set `containerEnv` at creation and string-valued `remoteEnv` for sessions
- [x] Unset an inherited variable for sessions and container hooks with a null `remoteEnv` entry
- [x] Bind the project using a string-form `workspaceMount` and enter the configured `workspaceFolder`
- [x] Attach a named volume using a string-form `mounts` entry
- [x] Support object-form bind and volume `mounts` entries
- [x] Run a session as an explicitly configured numeric `remoteUser`
- [x] Use distinct non-root container and session users with a writable checkout across a restart
- [x] Forward `forwardPorts` over local and SSH transports on request
- [x] Apply terminal `portsAttributes` and `otherPortsAttributes` for declared ports
- [x] Install build-time OCI and local Features with options and explicit install order
- [x] Expose project `customizations` as JSON for the consuming tool
- [x] Resolve the seven Dev Container variables in supported runtime settings and tool customizations

### Lifecycle

- [x] Run `onCreateCommand` once, resume a failed `postCreateCommand`, and run `postStartCommand` after each start
- [x] Run `initializeCommand` on the provider for each `up` and `updateContentCommand` between the container's create and post-create hooks
- [x] Run `postAttachCommand` before each `sshpod ssh` session
- [x] Execute named lifecycle commands concurrently and wait before advancing
- [x] Start, report status, stop, and resume the same workspace container
- [x] Delete a managed workspace container while preserving its source and named volumes
- [x] Interactive exec/SSH into a workspace
- [x] Retain named-volume data across stop/start and read it from a second container

### Local Podman

- [x] Local Podman workspace creation

### SSH/Remote Podman

- [x] Remote Podman workspace creation over system SSH
- [x] Clone and reuse a remote Git workspace source
- [x] Explicit one-way synchronization of a local project to a dedicated SSH checkout

### Compatibility and testing

- [x] Unit coverage without requiring Podman or SSH
- [x] Live tests for generated official Ubuntu and Rust image configurations
- [x] Run the Rust workflow as a non-root user on a separate SSH host

## Development

CLI definitions live in `src/cli/commands/`, dispatch in `src/cli/dispatch/`, and
presentation in `src/cli/actions/`. The named binary is in `src/bin/`, with the
library boundary in `src/lib.rs`. Provider execution, Dev Container parsing,
configuration, workspace orchestration, and Podman commands remain in small,
separate modules. There is no async runtime or generic provider/plugin layer.

Run `just test` for formatting, checking, tests, and strict Clippy. Ordinary tests
need neither Podman nor SSH. `just ci` additionally runs dependency policy checks.
The parser conformance suite uses a pinned, offline copy of the official base
schema; `just devcontainer-schema-check` is the opt-in network check for upstream
schema drift.

```sh
cargo fmt --check
cargo check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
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
python3 tests/live/openssh.py target/debug/sshpod --sync
python3 -B tests/live/openssh.py target/debug/sshpod --forward
python3 -B tests/live/openssh.py target/debug/sshpod --rust --forward
SSHPOD_TEST_SIGNING=1 python3 tests/live/openssh.py target/debug/sshpod --rust
```

To exercise the combined Dockerfile, Feature, source-sync and TCP workflow on a
separate host that you authorize for testing, run the command below. The host
needs rootless Podman, Git and the Dev Container CLI described above. The test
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
