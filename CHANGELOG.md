# Changelog

sshpod is experimental. APIs, configuration, and behavior may change without
compatibility guarantees before 1.0. Entries under `Unreleased` are curated and
may be combined or rewritten as the prototype evolves.

## [0.9.2] - 2026-12-20

### Fixed

- Keep agent bind directories available across provider reboots for standalone
  workspaces created or rebuilt with `restart: unless-stopped`.
- Run `postStartCommand` on the next `up` after Podman starts a standalone
  workspace, and remember which start completed the hook. After sshpod writes
  this record, reading that client configuration requires 0.9.2 or later.
- Preserve the container's umask in OpenSSH stdio sessions while keeping the
  generated host key and private configuration at mode 0600.
- Explain the SELinux socket permission provider agent forwarding requires in
  `doctor` and the README.

## [0.9.1] - 2026-12-20

### Changed

- Document how to stop a command left running after interrupting `sshpod exec`
  without a terminal on Podman versions older than 6.2.

## [0.9.0] - 2026-12-18

### Changed
- Report Python 3 availability in provider readiness checks, with a skip
  pointing to `delete --purge` when `python3` is missing.
- Break the Rust library API for pull and OpenSSH actions. Pull retains
  `execute` and `execute_with_allow`. This removes `execute_with_agent` and
  `execute_with_options`. OpenSSH removes `execute_managed` and
  `EntryDestination`, drops the destination argument from `execute_companion`,
  and removes `stdout` and `file` from `Invocation::SshConfigAgent`. Use
  `execute_managed_update` for managed files.
- Include the provider's `restart` policy in `provider show` text and in the
  JSON of `provider show` and `provider list`.
- Label the workspace and pressure rows in `monitor` text as
  `Workspace folder:`, `Disk pressure:`, and `Inode pressure:`.
- Clarify CLI help for repeatable options, `monitor` ranges, its sampling and
  pressure threshold defaults, provider-capacity comparisons, and the
  arguments to `provider show` and `secret map`. Include examples for
  `pull --ref`, `pull --allow`, and `provider show`.
- Send skipped incomplete secret-file warnings from `secret put` and
  `secret rm` through the timestamped warning channel. They follow
  `SSHPOD_LOG_LEVEL`, while `status --secrets` still reports skipped entries.
- Send failed managed OpenSSH entry cleanup warnings from `delete` through
  the same filterable warning channel.

### Fixed
- Fill in a missing OpenSSH login user when `ssh-config` authorizes client
  keys and can resolve the workspace session user.
- Explain which Git credentials to configure when the provider's initial
  SSH clone or ref fetch fails public-key authentication.
- Print disk and inode availability in `monitor` text without quotes, as in
  `status --health`.
- Explain standalone mount drift by container target, with a single line for
  each added, removed, or changed mount and a separate line for reordered
  mounts. Mount changes come first in the twelve-line list. Ambiguous mounts
  and mounts from 0.8.2 records without descriptions can be reported by
  position. Containers recorded by 0.8.2 still resume.
- Show the current `runArgs` array position in drift diagnostics and order
  indexed settings numerically. Identify a removed option by its position
  in the old record.
- Explain when a drifted container has no creation details or when the client
  cannot read its record, for example if another client created it.
- Withhold raw `podman create` diagnostics in `up` and `rebuild` when a
  string mount uses a variable and resolves to withheld options or ambiguous
  fields. A Podman refusal names the setting that triggered withholding.
  Literal mounts keep normal diagnostics, and SSH and private environment
  delivery failures report their own cause.
- Withhold values in rejected `--env`, `-e`, and `--env-merge` `runArgs`
  diagnostics, including nested environment defaults. Show only a bounded
  prefix of oversized elements.
- Report the type and location of strings supplied where another type is
  expected, and the accepted keywords for invalid enum values. Both
  configuration diagnostics withhold the supplied string.
- Include the diagnostic code in the multiline `remoteEnv` warning from `up`.
- Let OpenSSH stdio stage the session environment under `/tmp` when
  `/dev/shm` cannot hold it. Warn when the fallback stores values on disk.
- Clean up OpenSSH stdio staging and temporary host-key files when the client
  disconnects before launch, including under `dash`.
- Report a failing `sshd -T` when checking escaped `remoteEnv` values.
  Reserve the OpenSSH 8.7 guidance for a successful check with a value mismatch.
- Skip unused image environment and `remoteEnv` lookups during read-only
  native OpenSSH verification.
- Confirm how many distinct public keys `ssh-config --authorize-agent` and
  `--authorize-key` authorized and where they came from, even when the
  managed entry is unchanged. Report unchanged entries as `Kept … in FILE`.
- Give the full `sshpod up WORKSPACE --provider NAME` command when `pull` or
  `forward` needs a running container.
- Suggest `--forward-agent` when `pull` cannot fetch from an SSH remote and
  no agent was forwarded.
- Release the checkout lock when a `pull` diagnostic meets a closed pipe.
  Name the stale lock directory when it exists and give permissions advice
  when the directory cannot be created.
- Show `Git ref: none recorded` in `status` for a clone created without
  `--ref`. `pull --ref BRANCH` can record the checked-out branch.
- Accept an installed boot unit that names Podman by its resolved symlink
  path. Malformed executable reports leave the boot policy unverified.
- Align and clarify the `doctor` restart rows. Include the relevant
  `systemctl` enable command where applicable, and skip enablement advice
  if the installed unit starts only `always` containers.

## [0.8.2] - 2026-12-18

### Fixed
- Check the provider's Podman boot service for `unless-stopped` support in
  `doctor`, alongside its enablement status. The JSON report from
  `provider show --check` now includes the same restart checks as the text report.
- Use cgroup v2 working-set memory in `status --health`, `monitor`, and
  pressure alerts. JSON retains the total memory charge and inactive file cache.
  This needs sshpod-agent 0.1.3, which sshpod now pins: mirrors set with
  `sshpodAgent.releaseDir` or `sshpodAgent.releaseBaseUrl` must provide it.
- Explain standalone container configuration drift in `up`, with changed
  creation settings and redacted environment and build argument values.

## [0.8.1] - 2026-12-18

### Fixed
- Preserve stable ProxyCommand executable paths across upgrades. Use
  `ssh-config --refresh` to repair existing managed files.
- Preserve saved OpenSSH connection options and file destinations on reruns.
  Use `--no-forward-agent` to disable forwarding and `--verify` for a read-only check.
- Keep native OpenSSH sessions available when `remoteEnv` contains a multiline
  value. Report the skipped variable names in SSH, `check`, and `up`.
- Move routine user environment probe diagnostics to debug logging and name
  skipped variables without logging their values. Clarify `secret put` help
  and confirm successful secret publications and removals.

### Added
- Accept one-time runtime grants on `pull --allow SETTING --provider NAME`.
  Pull still refuses any requested setting without a current grant.
- Show monitor CPU usage as a rate and use provider capacity for comparisons
  when workspace limits are absent and host facts are available.
- Support opt-in `restart: unless-stopped` for standalone workspaces and report
  boot-service enablement in `doctor`. Document lingering and reboot recovery.

## [0.8.0] - 2026-12-18

- Deliver resolved single-line `remoteEnv` values to native OpenSSH stdio shells
  and commands through a private configuration file. Preserve the configured
  host-key location and reject multiline values before starting the server.
- Warn when a new container lacks keys for a managed SSH entry and preserve
  its login and forwarding options in the recovery command. Check for
  missing keys when `ssh-config --check` selects the session user.
- Show the saved Git ref, checkout ref, current branch, and origin ref
  availability in `status`. Distinguish a deleted branch from a same-named
  tag. Adopt the current branch with `pull --ref BRANCH` or reconcile a stale
  binding with `up --ref REF` when the checkout already records that ref.
- Allow sibling worktrees under `/workspaces` for standalone containers
  with one checkout mounted directly there. Direct siblings are temporary.
  Use a dedicated named volume for worktrees that need to survive a rebuild.
- Add `provider show` with SSH settings, workspace state, JSON, and optional
  readiness checks. Probe Podman availability once per provider when listing
  workspace state, and report the cause when the SSH settings probe fails to
  start. Include `ssh_args` in the provider list JSON.

## [0.7.0] - 2026-12-16

- Add optional, strictly opt-in integration with the companion static Linux musl
  binary [`sshpod-agent`](https://github.com/sshpod/agent) (`0.1.2`, `x86_64`
  and `aarch64`), while keeping native OpenSSH (`sshd -i` / `--stdio`) as the
  default, zero-agent path. `sshpod` pins the release version, `SHA256SUMS`,
  tarball digests, and extracted ELF binary digests, verifies downloads in pure
  Rust (`sha2` + `flate2` + `tar`), caches verified binaries on the client and
  SSH provider host, detects container architecture (`uname -m` with
  `podman image inspect` fallback), and stages on demand into a session-user
  `0700` directory (`XDG_STATE_HOME` / `~/.local/state`, private
  `XDG_RUNTIME_DIR`, or an unpredictable ephemeral tmpfs cleaned up on exit and
  signals). Optional `sshpodAgent.releaseDir` and `sshpodAgent.releaseBaseUrl`
  settings in `config.yaml` support offline directories and HTTPS mirrors while
  enforcing the same pinned SHA-256 verification.

- Add opt-in `--sshpod-agent` to `sshpod ssh-config` and `sshpod ssh-proxy` as
  an embedded SSH fallback for minimal images without `openssh-server` (supports
  exec, PTY shells starting natively in `workspaceFolder`, SFTP, agent
  forwarding, and `-L` port forwarding, including on `--network=host`
  containers). Reuses the exact same managed Host alias
  (`<workspace>.<provider>.sshpod`), `~/.local/state/sshpod-sshd/ssh_host_ed25519_key`,
  and `~/.ssh/authorized_keys` contract so switching between native `--stdio`
  and `--sshpod-agent` preserves `known_hosts` and Herdr reconnects. Validates
  keys for companion compatibility (Ed25519, RSA, and NIST ECDSA within
  `sshpod-agent`'s 8 KiB line limit; rejects `sk-*` security keys and oversized
  lines before writing) and installs keys before checking the banner.

- Remove the `awk` dependency from workspace SSH key authorization
  (`--authorize-key` and `--authorize-agent`) so key installation and merges
  work on minimal images such as `ubi9/ubi-micro` that ship POSIX `sh` and
  coreutils without `awk`, and report missing container utilities clearly on
  exit status `127`.

- Add independently selectable workspace health and monitoring commands that
  work alongside native OpenSSH, `--sshpod-agent`, or plain `sshpod ssh`:
  - `sshpod status <workspace> --health [--output text|json]` collects and
    validates a v1 cgroup v2 memory/CPU and workspace disk/inode snapshot (plain
    `status` remains zero-agent).
  - `sshpod monitor <workspace>` streams health samples (`--once`,
    `--output text|json`, `--interval`, `--memory-threshold`, `--cpu-threshold`,
    `--disk-threshold`, `--inode-threshold`, `--herdr-machine`, and
    `--herdr-workspace`).

## [0.6.0] - 2026-12-15

- Default `sshpod ssh-config` and `sshpod ssh-proxy` to native OpenSSH `--stdio`
  (`sshd -i`) when `--port` is omitted (pre-1.0 CLI default change; pass
  `--port <PORT>` explicitly to use the legacy loopback relay). `--sshd-config`
  now works without passing `--stdio` explicitly, and generated stdio
  `ProxyCommand` entries continue to emit `--stdio` explicitly.

- Auto-detect the workspace session login user (`id -un`) in
  `sshpod ssh-config --check` when `--user` is omitted, validating container
  output before emitting `User <name>` while keeping unchecked `ssh-config`
  offline.

- Add opt-in `--authorize-agent` and repeatable `--authorize-key <PATH>` flags
  to `sshpod ssh-config` to strictly validate client OpenSSH public keys and
  atomically merge them into the workspace session user's
  `~/.ssh/authorized_keys` (`0700`/`0600`), preserving existing entries and
  restrictions, refusing symlinks, and keeping stdout restricted to the
  generated `Host` block.

- Manage workspace OpenSSH entries in a dedicated file (`~/.ssh/sshpod` by
  default, configurable via `sshConfigPath` in `config.yaml` or `--file <PATH>`,
  e.g. `~/.ssh/config.d/sshpod`) using `# sshpod Start <alias>` /
  `# sshpod End <alias>` blocks with directory-inode `flock`, symlink refusal,
  atomic `0600` writes, and real OpenSSH host-key verification preserved.
  Added `--stdout` (print raw `Host` entry without writing) and `--remove`
  (delete one managed block), automatic best-effort block cleanup on
  `sshpod delete` / `delete --purge`, and an advisory `Include` hint without
  modifying `~/.ssh/config`.

- Forward the workspace identity variables (`SSHPOD`, `SSHPOD_WORKSPACE_ID`,
  `SSHPOD_WORKSPACE_UID`, `REMOTE_CONTAINERS`, and `SSHPOD_WORKSPACE_FOLDER`)
  through native OpenSSH `--stdio` (`sshd -i`) via `-o SetEnv=...` so shells,
  prompt tools, `direnv`, and Herdr sessions see the same workspace identity
  and folder path as `sshpod ssh`.

- Support `--forward-agent` and `--no-forward-agent` (plus the provider's
  `forwardAgent: true` default) on `sshpod pull` so private SSH Git checkouts
  can fast-forward inside the workspace container using the filtered agent
  relay.

## [0.5.0] - 2026-12-15

- Support native OpenSSH inetd (`sshd -i`) sessions via `--stdio` (and optional
  `--sshd-config <path>`) on `sshpod ssh-config` and `sshpod ssh-proxy`,
  carrying OpenSSH directly over container stdin/stdout with no background
  daemon, no `socat` or BusyBox `nc`, and no listening TCP port, including in
  `--network=host` workspaces on both local and SSH providers. By default
  `--stdio` enforces public-key authentication, enables `internal-sftp` and
  `AllowAgentForwarding`, refuses symlinks in its state directory, and
  atomically generates an Ed25519 host key in
  `${XDG_STATE_HOME:-$HOME/.local/state}/sshpod-sshd` that can be persisted
  across `rebuild` with a named volume.

## [0.4.2] - 2026-12-15

- Support managed Git checkouts on `local` providers (`sshpod up <git-url> --provider local`,
  `--repo`, `--name`, `--ref`, `--subdir`, `sshpod pull`, and receipt-verified
  `sshpod delete --purge`), cloning into the physical `$HOME/.local/share/sshpod/workspaces/`
  directory independent of the caller's working directory while keeping
  directory-bound local workspaces unchanged (`up <name> --provider local`
  still binds the current directory and `delete --purge` retains it).

- Allow Podman's `{"Type": "bind", "Source": "devpts", "Destination": "/dev/pts"}`
  container inspect entries (such as those created by `toolbox` and `distrobox`)
  during `sshpod delete --purge` runtime observation instead of failing with
  `podman returned unexpected container data`.

- Rename internal secret-session generation identifiers and read `/dev/urandom`
  without a zero-initialized array literal so CodeQL does not raise
  false-positive hard-coded nonce findings.

## [0.4.1] - 2026-12-14

- Report a safe diagnostic summary in command errors and `sshpod logs` when a
  standalone Dev Container Feature build fails, identifying a uniquely matched
  declared Feature when possible while keeping raw builder output private at
  every log level.

- Allow standalone projects to redeclare Features whose IDs also appear in the
  base image's verified `devcontainer.metadata` prefix, attributing only the
  newly installed entries after that prefix.

- Support transitive OCI `dependsOn` Features in standalone workspaces when
  pinned by a complete frozen `devcontainer-lock.json` (or
  `.devcontainer-lock.json`), requiring every directly declared OCI Feature in
  an existing lockfile during both `check` and `up` and gating indirect
  Features under the same runtime approval policy.

- Apply verified standalone Feature `remoteEnv` defaults in installation order
  (above base-image `remoteEnv` and below project `remoteEnv` and session
  overrides), rejecting provider environment lookups and keeping `SSHPOD*`,
  `REMOTE_CONTAINERS`, and `SSH_AUTH_SOCK` protected. Local Feature `remoteEnv`
  values are carried safely across `@devcontainers/cli` builds and verified
  against a digest of the built image's `devcontainer.metadata` label.

- Apply standalone `containerUser`, `containerEnv`, `remoteEnv`, and
  `userEnvProbe` defaults from the base image's `devcontainer.metadata` label
  at creation, hooks, sessions, and `pull` while keeping base Feature entries,
  hooks, and security options inert.

- Extend Compose workspace support:
  - Apply shared SELinux relabeling (`z`) to generated checkout bind mounts on
    new SELinux-enabled bindings.
  - Support `up --forward-agent` on trusted Compose services with private
    generation binding, overlap validation, and cleanup on failed creation.
  - Support automatic `secret map` delivery against a verified, dedicated
    `/run/sshpod-secrets` tmpfs on the selected Compose service, clearing empty
    registrations on warm attach and startup.
  - Support `ssh --recover` and `exec --recover` for running Compose services
    created with an explicit non-root numeric `remoteUser` or `containerUser`.
  - Document manual `userns_mode` UID mapping in
    [Compose workspace access and permissions](docs/compose.md#workspace-access-and-permissions).

- Keep recorded raw `runArgs` option names visible in narrow `status` tables by
  right-truncating list fields while keeping end-truncation for paths.

- Report elevated runtime settings and raw `runArgs` once (instead of twice)
  when resuming containers with published `appPort` bindings.

- Document workarounds for rootless Podman 5.8 `/tmp` permissions after
  multi-Feature builds (`tmpfs-mode=1777`) and rootless named-volume ownership
  under non-root home directories (`install -d` / `U=true`), and update
  compatible Cargo dependencies.

## [0.4.0] - 2026-12-13

- Ctrl-C/SIGTERM/SIGHUP during provider checks now stop and reap the checks
  before sshpod exits. If a signal arrives while sshpod registers its first
  handler at startup, it may be missed; send it again. If the kernel stalls
  while loading an executable, interruption must wait for the load to return.
  SIGKILL still works.
- Add `secret map`, `secret unmap` and `secret maps` for automatic client file
  delivery before container hooks. Image and Dockerfile targets use a dedicated
  tmpfs. [Automatic mappings](docs/session-secrets.md#automatic-mappings)
  explains the one-time rebuild and how to refresh files after a restart.

- Add `secret put`, `secret rm` and opt-in `status --secrets` for running
  local and SSH workspaces. Publish up to 64 files totaling 1 MiB through
  a managed link on verified Podman tmpfs. [Session secrets](docs/session-secrets.md)
  covers provisioning, replacement, recovery and security limits.

- Show usage examples in each command's `--help`.

- Add `delete --purge` for irreversible removal of exclusively owned, newly
  cloned standalone SSH checkouts. A creation receipt and directory identity
  protect pre-existing and legacy sources. Local paths, Compose checkouts and
  all volumes survive. Even `--force` keeps unreadable or unusual trees,
  nested repositories and checkouts shared through client bindings or
  Podman. Hand-made host bind mounts and outside symlinks are out of scope:
  purge deletes the checkout directory like `rm -r`; do not point other tools
  into it. Risky Git state, including local tag changes and
  commits reachable only from reflogs, needs terminal confirmation or
  `--force`. Retry an interrupted purge with `delete --purge` before starting
  the workspace or downgrading the client; `status` names the command.
  Receipts live in a private `checkout-receipts.yaml`, so ordinary
  configurations stay readable by the previous release. If the first binding
  save fails after recording the receipt but before replacing `config.yaml`,
  purge keeps the checkout even after a successful retry of `up`.
  A damaged receipts file affects only purge. New clones
  earn a receipt only under a workspaces directory that group and others
  cannot write, which sshpod now creates private. The provider needs Python 3,
  POSIX tools on `PATH` (GNU or BusyBox) and a `stat` that reports birth time;
  an unavailable or malformed initial Podman inventory stops teardown.
  sshpod repeats the safety checks in quarantine before deleting any files.
  Compose deletion with `--purge` reports resources found before teardown and
  the removed Feature image tag.

- Add per-session `--git-identity` to `ssh`, `ssh --start`, and `exec`.
  Client global identity fills fields missing in the workspace folder at
  session start. Injected fields override later edits and identities in
  other repositories. Injection refuses conflicting Git configuration
  environment variables. The provider receives the values, which are visible
  in process arguments over SSH. Hooks, builds, editor and sshd sessions are
  excluded. sshpod never writes identity or signing settings to Git configuration.

- Add `up --subdir <path>` to use a subdirectory of a new SSH Git checkout
  as the workspace root for discovery, `${localWorkspaceFolder}`,
  `initializeCommand`, and the default mount. The value must be a literal
  relative path without empty, `.`, `..`, or `.git` components, and is
  validated again when the configuration loads, together with a network Git
  source. Each resolution is one provider call, made when a command reads the
  project and again after `initializeCommand` and before a container is
  created; it refuses a checkout replaced by a link, requires each directory
  reached to stay strictly inside the physical checkout and outside `.git`,
  and refuses a subdirectory whose internal links now lead somewhere other
  than the directory recorded at creation. The selected configuration must
  resolve inside the subdirectory: sshpod verifies and reads the open file in
  one call on a Linux provider, so links to siblings are refused by design.
  The subdirectory is fixed per target; a new target is saved only after its
  configuration, image inputs, and runtime settings were checked, and adopts
  an existing managed container only when it was created for the same
  subdirectory and configuration. Compose under a subdirectory, local
  providers, and absolute remote sources are rejected. `status` shows the
  subdirectory and `check` with an SSH provider shows the `--subdir` value.
  sshpod 0.3.0 rejects the file; sshpod 0.2.0 ignores `targetOptions` and
  drops it on its next save.

- Apply Feature `init`, `capAdd` and `securityOpt` requests in image and
  Dockerfile workspaces on local and SSH providers. Settings are attributed
  from the built image's `devcontainer.metadata` label, which must begin with
  the base image's own entries followed by one entry per declared Feature;
  any other layout, repeated keys, or labels over 64 KiB or 128 entries fail
  closed. Requests merge with the project's by the specification's rules:
  `init` is a logical OR, so a project `"init": false` no longer cancels a
  Feature's `true`, and capabilities and security options are canonical
  unions. After the Feature build and before any user-mapping probe,
  checkpoint, rebuild journal or container change, the merged request is
  authorized against the command's original grants; a Feature never grants
  approval or selects raw `runArgs`. Feature installers have run by then.
  `up` and `rebuild` name each requesting Feature. `privileged: true`,
  `mounts`, `entrypoint`, lifecycle hooks and other runtime properties fail
  with `Feature "<id>": unsupported property "<name>"`, and Features added
  through `dependsOn` are refused. A local Feature's staged
  `devcontainer-feature.json` is read as JSONC before the build and its
  unsupported runtime properties, including `waitFor` and `initializeCommand`
  that the builder omits from the label, fail the same way, as do undeclared
  `dependsOn` entries, before the builder runs; unknown keys such as
  `$schema` are ignored. Properties the builder omits from an OCI Feature's
  label are not applied. Fingerprints keep using inputs only, so existing
  Feature containers resume without a rebuild; the Feature settings applied
  at creation are recorded in a container label and reported as in effect on
  resume.
  `check` applies the same classification and reference rules to local
  Feature manifests, reports the settings they request, refuses dependencies
  the project does not declare, and names OCI Features as unresolved.

- Breaking library API: `Action::Exec` and `Action::Shell` now carry
  `SessionEntry`; library callers constructing or matching these variants must
  update their code.

- Add `--recover` to `sshpod exec` and `sshpod ssh` for entering a running
  container whose Dev Container configuration no longer parses or validates.
  The session runs in the recorded workspace folder as the session user that
  automatic user mapping recorded. It skips `remoteUser`, `remoteEnv`,
  `userEnvProbe`, and `postAttachCommand`, and keeps `--env` and `--env-file`
  overrides. sshpod prints one escaped notice, shown at every log level, that
  names the configuration path, the kind of failure, and the parse position
  or the first rejected schema property, never parser text, values, or
  repository-chosen keys. Recovery is refused when no session user or valid
  workspace folder is recorded, and always for Compose workspaces. Missing,
  unreadable, oversized, or ambiguous configurations, provider variable
  failures, and transport failures stay errors, and without the flag nothing
  changes. A failed load is kept in `sshpod logs`. `--recover` cannot be
  combined with `ssh --start`. Both providers now read the configuration's
  exact bytes, at most 1 MiB, so a file that is not UTF-8 or is too large
  fails the same way on both. SSH providers now require `timeout` and `head`
  (coreutils) for every configuration load, including ordinary sessions without
  `--recover`, in the trusted system path `/usr/bin:/bin:/usr/sbin:/sbin`.
  Configuration files and directories may still be symlinks on both providers;
  SSH subdirectory configurations must remain inside the verified workspace root.
  SSH discovery rejects folder names that are not UTF-8 as local discovery does,
  and a provider directory that cannot be entered is an error instead of a
  missing configuration. A
  recorded workspace folder that is not absolute or contains control
  characters is ignored.

- Support `appPort` for image and Dockerfile workspaces on local and SSH
  providers. Entries publish TCP on the provider's IPv4 loopback only and are
  never tunneled to the client. Accepted forms are numbers, `host:container`,
  and equal-length ascending ranges, with an optional `127.0.0.1:` prefix and
  `/tcp` suffix; bare strings, other addresses, `/udp`, variables, invalid
  ports, overlapping host ports, more than 128 entries, and more than 256
  ports in total are reported as unsupported with `/appPort` or
  `/appPort/<index>` paths. `null` and fractional numbers now fail schema
  validation, judged on the literal so a fraction below float precision is
  caught; huge integers report the port range. Publishing requires a Podman
  engine that reports itself local to the provider and a provider that is not
  a Podman machine guest (detected by `/etc/containers/podman-machine`),
  checked before `initializeCommand` (including running reuse) and again
  immediately before create or a retained start. Indeterminate guest-marker
  lookups refuse publishing.
  sshpod acts on a created container only after its name and labels confirm
  Podman's printed ID; host networking is rejected statically, after
  resolution, and by a bounded inspection of the created container's network
  by ID before it starts, which accepts only modes that publish (a mismatch
  removes the container while it is stopped, with separate cleanup bounds).
  Rollback preserves unjournaled candidates started by another client, and
  recovery checks a publishing original before restarting it. Stopped containers repeat the
  locality and network checks after the drift/legacy decision and before
  `initializeCommand`, then recheck locality before start. Legacy containers
  without a fingerprint require rebuild for publishing. Mappings
  append a canonical
  `published_ports` field to the creation fingerprint, leaving existing
  digests unchanged. `check`, `up`, and `status` report requested mappings;
  `up` and `status` report observed bindings from a separate bounded query,
  with new `requested_ports` and `published_ports` JSON fields; the bindings
  query requires an object, includes the running state, and rejects duplicate
  keys. Status never prompts for a configuration; Compose ports remain null,
  including before first startup. Compose still rejects `appPort`. Library:
  `PortsConfig::app` is now `OneOrMany<AppPort>` to keep the single-value or
  array spelling, and `PortNumber` preserves the literal and its integral flag
  in one parse; fractional numbers are rejected by validation.

- Support Features on image-backed Compose workspace services. Validate the
  merged service before image operations, honor base pull policies, reject
  workspace builds and platforms, and leave companion services unchanged.
  Build with the shared Feature path and use a private local tag with
  `pull_policy: never`. Validate the built image's installed Feature metadata,
  allow image-baked `containerEnv`, and reject runtime properties regardless of
  approvals. Validate verified staged local manifests before building. Require
  a frozen lockfile: every OCI Feature, direct or transitive, needs a
  digest-pinned entry, or `up` fails before any pull, fetch, build, or Compose
  start. Each locked OCI Feature must be published with the
  `dev.containers.metadata` manifest annotation; a Feature without it fails
  before any pull or build with an error naming it and suggesting an annotated
  version or an image or Dockerfile configuration. Locked manifests are
  fetched by digest only, the build runs with
  `--frozen-lockfile`, and every installed Feature needs its own metadata
  record. Tarball and shorthand Features, the legacy `buildArg` field,
  builder-reserved `containerEnv` names, a changed image process user, and
  bare hexadecimal image names of any length are rejected. The staging owner
  keeps all private I/O, preserves hard links, bounds payload delivery by the
  staging deadline, and terminates the builder's whole process group on
  timeout or cancellation. Feature inputs and the lockfile digest extend the
  fingerprint; no-Feature v2/v3 bytes remain unchanged.
  Verify the container image before all container hooks, reuse it on restart,
  restore missing tags, and clean tags on pre-start failures, replacement and
  delete. Saved Feature bindings require a valid image ID even if a branch drops
  Features. `initializeCommand` keeps its normal host-side position before
  model resolution and building. Recheck the model digest
  immediately before starting services; see the documented remaining Compose
  reread window. Add isolated regression coverage and a gated OCI Feature test.

- Support `overrideCommand: false` for image and Dockerfile workspaces on
  local and SSH providers. The container keeps the prepared image's
  ENTRYPOINT and CMD instead of sshpod's waiting shell. After each start,
  sshpod confirms that the same start instance runs for at least one second
  within a 10-second deadline before any hook, rechecks before `up` succeeds,
  and checks a rebuild's replacement again at its commit point. An
  entrypoint that exits reports the container ID and exit code; restarts,
  paused or missing containers, failed starts, and unreachable providers have
  their own messages, and an unknown outcome, including a `podman start` that
  is killed, times out, or fails without an OCI launch error followed by an
  inspection showing a never-started container, never starts the container
  again. `podman start` and the ownership inspection are bounded. Errors never
  include container output or Podman diagnostics: they name the
  `podman logs --tail 20` command to run instead. Rollback confirms the
  restored original through the workspace name and its ID and reports it as
  not running, restarted, unknown, or no longer holding the name. Recovery
  confirms a committed `overrideCommand: false` replacement the same way, then
  removes the stopped original without force; an original started meanwhile
  is kept with the journal. `false` adds
  `override_command` to the creation fingerprint; omission and `true` keep
  existing fingerprints. Switching requires rebuild, and a container without
  a fingerprint is refused for `false` before `initializeCommand`.

- Accept several `dockerComposeFile` entries. Each entry resolves relative to
  the configuration directory on the provider and must be a regular file in
  the checkout. Files go to Compose in the listed order, followed by sshpod's
  override, and Compose runs in the first file's directory, so paths inside
  every file follow that directory. Lists are limited to 16 entries, 1 MiB
  per file, and 4 MiB in total. Repeated entries are kept and count toward
  those limits. On SSH providers, entries resolve in one call without opening
  any file, and each call has a 60-second limit. Partial overrides and the
  `!reset` and `!override` tags are accepted. `include`, `extends`,
  multi-document files, and `container_name` (in any form, including one
  added through a merge key or by a later file) are rejected
  before any service starts, and errors name the entry, as in
  `dockerComposeFile[1] "compose.dev.yml": file does not exist`. Services and
  profiles are now selected from the merged model that Compose reports for
  the repository files, with a bounded size and a five-minute limit, and
  malformed backend output fails without echoing its values. An empty list
  now fails validation at `/dockerComposeFile`. Single-file workspaces keep
  their fingerprint. Multiple files use a new `compose-v3` fingerprint that
  covers each entry's position, path, and contents, so reordering or
  repeating a file is drift. Earlier releases reject the whole configuration
  file once a `compose-v3` workspace exists; delete those workspaces before
  downgrading.

- Report rootless mode, subordinate ID ranges, and SELinux in
  `doctor --provider` and `check --provider`, read from the same `podman info`
  call and SSH connection as the runtime check. Rootless Podman without a
  subordinate UID or GID range larger than the caller's own ID fails with
  remediation for `/etc/subuid`, `/etc/subgid`, `newuidmap`/`newgidmap`, and
  `podman system migrate`. Rootful Podman, permissive SELinux, and facts that
  cannot be read appear with the new `warn` status, which never changes the
  exit status. Enforcing SELinux passes, noting that the default workspace
  mount already relabels. `doctor --output json` adds a `runtime` object with
  `rootless`, `uid_mappings`, `gid_mappings`, `selinux_enabled`, and
  `selinux_mode`; each is `null` when unknown. An engine that rejects the
  projection still passes the runtime check through a plain `podman info`.

- Initialize Git submodules, recursively and at their recorded commits, in new
  SSH checkouts before publishing them, so a `devcontainer.json`, Dockerfile,
  or code inside a submodule is available. Submodules may use only `http`,
  `https`, `ssh`, and `git` URLs; local paths, `file://`, and `ext::` fail,
  and provider-local `insteadOf` mirrors do not apply to them. No hooks run
  while the checkout is prepared, Git never prompts, `update` commands never
  run, and `update = none` submodules are initialized too, as are submodules
  that the provider's `submodule.active` settings exclude; a checkout is
  published only when every submodule at every depth is at its recorded
  commit. Git LFS content is
  no longer downloaded during SSH checkouts, including the main repository.
  A failure publishes nothing and names up to 10 uninitialized submodule
  paths without URLs or Git output, and names a nested repository whose
  `.gitmodules` is invalid. Repositories with more than 256 submodules
  across all depths are refused before the excess is fetched, and so is
  provider Git whose protocol allowlist cannot be verified. Reopening never touches submodules, and checkouts created
  earlier stay without them until the workspace is recreated.
  `--ref refs/heads/<default branch>` now works instead of failing because
  the branch already existed.

- Support `userEnvProbe` instead of rejecting an explicit value. By default
  (`loginInteractiveShell`), sshpod runs the session user's login shell in
  the container once per operation and applies the captured environment to
  container hooks, `postAttachCommand`, and local `ssh` and `exec` sessions,
  beneath `remoteEnv` and session `--env`. The probe runs before the first
  hook that launches a command and again after the dotfiles installer. `none`
  turns it off. On SSH providers, the interactive `ssh` shell starts in the
  probed mode instead of receiving probe values as process arguments, so
  profile assignments there take precedence over `remoteEnv` and `--env`;
  after a failed default-mode probe it starts as before. `exec` on SSH
  providers neither probes nor applies probe values, and an explicitly set
  mode warns about it. An explicitly set mode fails the operation when the
  probe fails; the default mode warns and continues as before. Output is
  limited to 1 MiB and 30 seconds, never appears in errors or logs, and is
  never cached beyond the command; values travel through the same private
  environment file as `remoteEnv`. Each operation probes again instead of
  caching per container start. `check` reports the effective mode and its
  source. An explicit `null`, which was accepted before, is now rejected.
  `remoteEnv` and session `--env` can no longer override `SSHPOD`,
  `SSHPOD_WORKSPACE_ID`, `SSHPOD_WORKSPACE_UID`, or `REMOTE_CONTAINERS`;
  sshpod warns and keeps the container's values. `userEnvProbe` in image
  metadata is still not applied. For library callers,
  `devcontainer::UserEnvProbe` gains `as_str`, and deserializing
  `RawDevContainer` rejects `"userEnvProbe": null`.

- Check out pull and merge request refs such as `refs/pull/123/head` and
  `refs/merge-requests/7/head` with `sshpod up <git-url> --ref`. Fully
  qualified refs outside `refs/heads/` and `refs/tags/` are fetched after a
  full clone without a checkout and start at a detached HEAD. Reopening the
  workspace keeps that commit and any edits, even after the ref moves
  upstream. `--ref` and saved `gitRef` values now follow Git's ref name rules,
  so refs such as `refs/../x`, `-bad`, `topic.`, names with ASCII control
  bytes below 0x20 and DEL (0x7f), spaces, or refspec syntax fail before any
  provider command runs. A saved ref these rules reject makes the
  configuration file fail to load for every command, `sshpod delete`
  included; edit the configuration file to fix or remove that target's
  `gitRef`.

- Accept every valid `waitFor` value instead of treating the property as
  unsupported. `up`, `rebuild`, and `ssh --start` still complete every
  scheduled hook through `postStartCommand` before returning, and `check`
  reports the value, for example
  `Accepted: waitFor=updateContentCommand; sshpod waits through postStartCommand`.
  Invalid values still fail validation, and `waitFor` in image metadata is
  still not applied.

- Accept `hostRequirements` as advisory checks instead of rejecting the
  configuration. `up` and `check --provider` warn when the provider has fewer
  logical CPUs, less total memory, or less available storage where the
  checkout lives than requested, or when a fact is unknown; neither fails
  because of it. `doctor --provider` reports the facts, and its JSON adds a
  `facts` object. Facts ride on existing provider invocations, so no round
  trip is added. GPU requests warn that GPU access is not configured. Sizes
  use powers of 1024, and explicit `null`, overflow, and wrong types are
  rejected with the property path.
  Library API break: `NormalizedDevContainer::host_requirements` is now the
  typed `HostRequirements` (`NonZeroU32` counts, `ByteSize` sizes, and a
  normalized `GpuRequirement`), and the schema-shaped input moved to
  `RawHostRequirements`, `RawGpuRequirement`, and `RawGpuDetails`.

- Read `${localEnv:NAME}` and `${env:NAME}` on SSH providers in one batched
  round trip per operation for names that are shell identifiers, plus one call
  per distinct name that starts with a digit, instead of one SSH connection per
  lookup. sshpod collects the names from the properties it resolves (never
  from `secrets` or unknown properties), reads the batch with a fixed `sh` and
  `printenv` script and each digit-leading name, which some shells drop, with
  a direct `printenv`, and keeps
  the values in memory for the rest of the operation, so they are frozen at
  the first read. `ssh --start` reuses the values for its session while the
  provider's configuration is unchanged, and a name only the reloaded
  configuration references is read then. Unset and empty values stay
  distinct. A disconnect, a missing `printenv`, malformed output, or a value
  over the limits (256 names, 16 KiB of names, 64 KiB per value, 1 MiB in
  total) fails the operation instead of reading as unset. Failures never
  include the remote output, and a rejected value names the first property
  that references it. On SSH,
  Feature options and users are no longer expanded twice: a provider value
  that contains `${...}` is rejected for Feature installation. The local
  provider is unchanged. `sshpod check` notes that these variables read the
  selected provider's environment.

- Keep `containerEnv`, `remoteEnv`, and session environment values out of
  Podman's process arguments for container creation, lifecycle hooks,
  `postAttachCommand`, and local sessions. Values travel in a private
  `--env-file`: an already unlinked descriptor locally, and stdin to a fixed
  `sh` wrapper over SSH. Without a controlling terminal, those SSH calls use
  `BatchMode=yes` so that no prompt can read the values.
  `containerEnv` and `remoteEnv` now reject names that are empty or contain
  `=`, `*`, whitespace, NUL, or control characters, or start with `#`, and
  values containing NUL. Multi-line values, values over 32 KiB, and lines
  over Podman's 64 KiB limit remain arguments with a warning naming the
  variable. Interactive
  sessions on SSH providers still pass values as arguments.

- Run `up`, `rebuild`, `down`, `delete`, and `ssh --start` for different
  workspace targets concurrently, including on the same provider. Each
  operation locks its own workspace and provider pair, and a second command for
  the same target fails at once with a message that names it. `provider delete`
  fails at once while one of the provider's targets is in use. Configuration
  writes take the existing `config.lock` only briefly, re-read the file, and
  change only the operation's own target, waiting up to 5 seconds for another
  write. A rebuild whose journal write times out after its containers changed
  preserves every container for the next `rebuild` to recover. Lock files live
  in a private `locks` directory and are never removed. Earlier releases still
  serialize with this one through `config.lock` but do not take the new locks.
  Real lock I/O errors are now reported as such instead of as contention.
  `delete --provider` succeeds without runtime commands when the target is
  already gone, so a retry after an interrupted delete finishes. `up` refuses
  before any runtime work when the configuration changed while it was starting
  so that its provider choice no longer holds; run it again. `up`, `rebuild`,
  `down`, and `ssh --start` refuse a target whose recorded container name or
  checkout another target also records, on any provider, before any Podman or
  Git command; delete one of the named targets. Such a `delete` keeps a
  container that belongs to the other target or to no target, says so, and
  removes only its own binding. `provider delete` holds the provider lock from
  its first read through its commit, so a concurrent delete and re-add of the
  same name cannot lose the new provider's targets.

- Give new targets unambiguous container and SSH checkout names,
  `sshpod-<workspace>-<provider>.<hash>` and `<workspace>-<provider>.<hash>`,
  so workspace and provider names that differ only in punctuation no longer
  collide. sshpod records each target's names in its configuration. Targets
  created by earlier releases keep their container when it is labeled for the
  same target, and keep their checkout directory. Legacy Compose workspaces keep
  their service name and stop before `compose up` if another container holds
  it. When earlier targets share a checkout, the one with a container keeps it;
  otherwise sshpod refuses and names the targets to delete. The upgrade is
  one-way: earlier releases refuse configurations with recorded names.

- Map non-root session users to the host account for new standalone rootless
  workspaces, preserving the image or configured process user. `status` shows
  the recorded mapping and observed namespace. Rebuild existing containers to
  opt in; set `updateRemoteUserUID` to `false` or supply an explicit `--userns`
  to override. Compose mapping is deferred.

- Use the image's recorded `remoteUser` for sessions and hooks when the project
  omits it. `status` reports its source. Existing containers retain their
  previous behavior until rebuilt; Compose and Feature metadata are excluded.

- Enable a vetted raw `runArgs` allowlist through provider or one-run
  `raw-run-args` approval before initialization, builds, creation, or rebuild
  journaling. Provider grants cover all workspaces, including `--repo` clones;
  repositories cannot grant approval, one-run grants are not persisted, and
  revocation affects existing containers only at rebuild.
- Accept single `--name=value` elements: positive `--shm-size` up to
  `64g`; `--memory` and `--memory-reservation` from `6m` to `1024g` (integer
  bytes or case-insensitive b/k/m/g suffixes, powers of 1024); `--cpus` greater
  than zero and at most 1024 with up to three fractional digits; `--pids-limit`
  from 1 to 4194304; `--ulimit=nofile=soft:hard` or `nproc=soft:hard` with
  1 <= soft <= hard <= 1048576; and RFC 1123 `--hostname` values up to 253
  characters, with 1–63 ASCII alphanumeric/hyphen characters per label and no
  leading/trailing hyphens or dots. Reject duplicates except distinct ulimit
  types, detached values, short forms, and every unlisted option. Variables
  are allowed in values, which are resolved and then validated, never in names.
  The list is deliberately small; further options need their own issue.
- Preserve exact raw argument boundaries and ordered spelling in creation and
  fingerprints, omitting empty raw lists from the fingerprint. Report indexed
  values in `check` and startup output, and recorded names in text/JSON status
  via a strictly validated creation label. Raw approval never enables other
  elevated settings or overrides management; Compose `runArgs` stay rejected.
- Forward a filtered client SSH agent into trusted standalone workspaces on
  local and SSH providers. `up`, `rebuild`, `ssh`, and `exec` accept
  `--forward-agent` and `--no-forward-agent`. Provider defaults enable session
  forwarding, but startup hooks and dotfiles require explicit opt-in.
  `--recover` sessions forward like ordinary sessions. Starting a stopped
  container, including a rebuild rollback, restores a generation directory that
  a logout or reboot removed, at the directory recorded when it was created,
  and repairs its mode. With forwarding, repository mounts cannot target
  `/run/sshpod-agent`, `/var/run/sshpod-agent`, or their ancestors.
- Sessions and lifecycle hooks without an agent relay now unset
  `SSH_AUTH_SOCK`, so an image `ENV` or `remoteEnv` value no longer reaches
  them. To supply your own socket to a session, use `--no-forward-agent` with
  `--env SSH_AUTH_SOCK=...`; an explicit socket conflicts with forwarding.
- SSH provider `sshArgs` accept `-o IdentityAgent` and `-o ControlPath`, which
  select the agent and multiplexing socket for the provider connection only.
  The agent lease pins `ControlPath=none` ahead of them and forwards the client
  relay, never the `IdentityAgent` socket.
- Support literal `--network=host` and `--network host` with `host-network`
  approval before creation or rebuild. Reject other values, variables,
  duplicates, the `--net` alias, and all port-publishing flags. Canonical host
  mode changes the fingerprint; absence preserves v1 baselines. Legacy
  fingerprint-less containers require rebuild to apply newly configured mode.
- Reject host mode with nonempty `forwardPorts` or `appPort`; empty arrays
  remain harmless. Host mode shares the Podman host's
  network and loopback; broad binds can expose services on host interfaces.
  Approval neither reserves ports nor changes host port permissions.
- Guard forwarding and SSH relays using the verified container's observed
  network. Refuse host mode, namespace/container joins, and unavailable
  observations before probes or listeners. Named networks, including Compose,
  remain usable. Ordinary exec sessions remain available. Remote host-network
  services need direct reachability or a separately configured SSH tunnel.
- Report observed `network_mode` with security options and capability additions
  in one bounded status inspection, with independent field availability and
  fixed labels for paths, container joins, and unknown names.
- Support literal `capAdd` and both `--cap-add` forms for image and Dockerfile
  workspaces. Normalize case and one `CAP_` prefix, merge and deduplicate, and
  require `cap-add:<NAME>` approval for every explicit request, including `CHOWN`.
  Reject variables, invalid names, and always reject `ALL`, `SYS_ADMIN`, and
  numeric `21`, including comma-list and whitespace aliases. Empty sets preserve
  fingerprints; capability set changes require rebuild.
- Report observed capability additions with security options in one bounded
  inspection. Missing observations remain distinct from empty sets; provider
  disconnects report unreachable. Explicit additions of default capabilities
  may be invisible in Podman's observation. Rootless capabilities operate within
  the user namespace; approval promises neither host-root authority nor workload
  success, and does not imply confinement on a rootful provider.
- Capability grants are provider-wide or one-run creation grants. Revocation
  does not change existing containers until rebuild. Compose and Feature
  metadata `capAdd` remain unsupported; capability keys inside Compose files
  are outside sshpod's inspection and approval policy.
- Support exact `securityOpt` values and both `--security-opt` argument forms
  for image and Dockerfile workspaces. Require user approval for `label=disable`,
  `seccomp=unconfined`, and `apparmor=unconfined`; `no-new-privileges` needs none
  but can break tools relying on setuid or file capabilities. Reject all other
  values, including host paths and variable expressions. Canonical sets preserve
  existing fingerprints when empty and require rebuild when changed.
- List security approval requirements in `check`, even with deferred namespace
  values. Report observed container security options in text and JSON `status`;
  unavailable inspection remains distinct from an empty set, and unexpected
  entries are redacted.
- `label=disable` is for extra mounts that cannot be relabeled and disables
  label separation for the entire container. It does not bypass default-mount
  shared relabeling or its source guard. Repository bind mounts remain outside
  approval policy; a provider-wide grant applies to every workspace there,
  including `--repo` checkouts.
- Add provider-scoped runtime approval lists and repeatable one-run `--allow`
  grants on `up` and `rebuild`, requiring explicit `--provider`. Grants are
  client-controlled, never saved with workspace state, and have no fingerprint
  effect. Check creation and replacement before host initialization; resume
  and interrupted-rebuild recovery need no new grant.
- Always reject privileged execution and capability additions `ALL` and
  `SYS_ADMIN`, with indexed/property diagnostics.
  Report provider grants in text/JSON
  listings and the Compose policy boundary in `check`.
- Library break (0.x): `Action::Up` and `Action::Rebuild` gain `allow: Vec<String>`.
  New `execute_with_allow` adapters validate grants; existing execution adapters
  use empty one-run grants. Older versions cannot load provider entries containing
  `allow`; remove that key before downgrading.
- Support `"init": true` and bare `--init` in image and Dockerfile `runArgs`.
  Merge agreement into one creation flag, reject explicit-false conflicts and
  repeated or valued flags, and require rebuild when effective init changes.
  Preserve existing fingerprints when init is not requested. Init-enabled
  creation failures retain their cause and add conditional catatonit and
  `init_path` guidance. Compose init remains unsupported.
- Parse `runArgs` into typed runtime options without changing the public schema
  API. Accept both `--userns=value` and `--userns`, `value` for keep-id namespaces,
  including provider-resolved values. Preserve existing namespace fingerprints
  and digit spelling. Report indexed, redacted errors for unsupported options,
  duplicates, and invalid values before initialization hooks. Other runtime
  flags outside the vetted allowlist and Compose `runArgs` remain unsupported.
- Report non-UTF-8 remote environment values and SSH disconnects (exit 255)
  as errors for every substituted field, matching local-provider lookup failures.
  Bound remote environment lookup output to 64 KiB.
- Accept lowercase boolean `readonly` on bind mount objects as an sshpod
  extension. `true` plans a read-only bind; `false` and omission remain writable.
  Reject malformed values, volume-object use, and other unknown object options
  with property-specific diagnostics. Changing access mode requires `rebuild`
  for fingerprinted containers; legacy containers resume without that check.
- Library break (0.x): add `read_only: bool` to the public `Mount::Object`.
  Constructors must set `read_only` (`false` preserves writable behavior), and
  code that renders mounts must bind and honor the field.
  `RawMountObject` gains `duplicate_readonly: bool`; struct literals must set it
  (`false` for a hand-built object).
- Add shared SELinux relabeling to the generated default image/Dockerfile
  workspace bind mount on local and SSH providers. Resolve source symlinks on
  the provider and, when SELinux is enabled, reject home roots, top-level
  directories, and system trees before relabeling. Resolve protected aliases
  through symlinked ancestors and allow project directories on removable media
  under `/run/media`. Explicit mounts and Compose mounts retain their behavior.
- Existing default-mount containers with the exact pre-relabel fingerprint resume
  with a warning only when SELinux is enabled; `sshpod rebuild` is recommended on SELinux-enforcing hosts to
  acquire the fix, not forced. Other creation-setting changes still report drift.
  Legacy containers without fingerprints also acquire the fix through rebuild.
  The relabel source guard runs only for creation and rebuild, using the same
  single resolution result that supplies the mount path.
  Rebuild discards the old writable layer. Relabeling can be slow on large
  checkouts and host labels are not restored on deletion or rollback.

## [0.3.0] - 2026-12-08

### Breaking change

- Remove `sshpod sync` while preserving existing 0.2.0 workspace bindings.
  Complete interrupted syncs with 0.2.0 before starting or rebuilding those targets.

### Other changes

- Add usage examples to top-level CLI help and clarify command arguments.
- Preserve Compose volume identity through symlinked checkout paths.
- Use portable subprocess diagnostics and test utilities on macOS.
- Distinguish interrupted provider checks from unavailable Podman or Compose.
- Start a configured workspace and resume pending hooks with `ssh --start`.
- Read the latest provisioning timeline and safe failure summaries with `logs`.
- Combine Dev Container compatibility and provider readiness with `check --provider`.
- Run the loopback OpenSSH integration workflow on native Linux Arm64 in CI.
- Check registered provider readiness and local Dev Container compatibility before workspace startup.
- Show pending hooks and Git refs in workspace status even when an SSH host is unreachable.
- Generate absolute OpenSSH proxy paths and optionally verify the workspace SSH relay.
- Recover Compose stacks without the checkout, preserve named volumes on
  replacement, and detect drift in the resolved Compose model.
- Preserve legacy workspace bindings while storing Git ref, dotfiles, and
  Compose metadata separately in the configuration.
- Use consistent JSON workspace states and distinct OpenSSH aliases for
  dotted workspace and provider names.
- Start and manage single-file Compose workspaces on local and SSH providers.
- Print workspace and provider inspection as JSON.
- Set one-time environment overrides for shell and exec sessions.
- Opt in to agent forwarding in generated OpenSSH entries.
- Generate an OpenSSH host entry and relay to a workspace SSH server.
- Run personal dotfiles installers as a resumable workspace setup step.
- Accept positional Git URLs and select refs for new SSH checkouts.
- Expose sshpod workspace identity in new containers on local and SSH providers.
- Label workspace progress with color-coded levels and ISO 8601 timestamps.
- Show UTC start and finish times, elapsed time, and live setup output for workspace operations.
- Use consistent interactive tables for workspace lists, workspace status, and provider lists.
- Show the provider-specific command for resuming pending hooks or recovering
  an interrupted rebuild in workspace status.
- Align the columns in `sshpod provider list` to the configured providers.
- Bootstrap SSH workspaces directly from a Git URL with `sshpod up --repo`.
- Reuse SSH Git checkouts when the provider session starts through a symlinked
  home directory.

## [0.2.0] - 2026-12-07

### Changed

- Source synchronization retries a reserved checkout after interrupted initialization,
  preserves ignored remote files during the first merge, and recovers its baseline
  after a disconnected update. It rejects configuration or temporary storage
  resolving inside the synchronized project and refuses to transfer gitlinks.

- `up` identifies the Dockerfile and build context when Podman rejects a
  build. It warns when an image carries Dev Container metadata that sshpod
  does not apply, including image-defined session users.

- Map rootless host ownership to explicit container UID and GID values with
  `--userns=keep-id:uid=…,gid=…`. Named lifecycle commands run concurrently.
  Interactive shell attachments run `postAttachCommand`.
- Workspace creation accepts object-form bind and volume mounts.
  Sessions and container hooks can unset an inherited environment variable.

- Repeated `up` reuses running containers, resumes incomplete hooks, and
  detects changes to a fingerprinted container's creation settings.
- Workspace operations honor `defaultProvider`, custom Podman executables,
  and explicit OpenSSH connection arguments. Container operations verify
  ownership labels and address the inspected container by ID.
- Updated the dependency lockfile for Rust 1.89.
- `sshpod --version` now shows the nine-character source commit and its date
  when built from Git. Packaged crates show the short commit when available.
- Swapped the YAML configuration backend from `serde_yaml_ng` to `serde-saphyr`
  to drop the unmaintained `unsafe-libyaml` C dependency (RUSTSEC-2024-0449);
  duplicate mapping keys are now rejected during the single typed parse, and
  YAML 1.1 boolean spellings such as `host: no` remain strings.
- Bumped `rust-version` to 1.89, `jsonc-parser` to 0.34, and `jsonschema` to
  0.60.

### Added

- `sshpod customizations` prints resolved project settings for a client tool.
  Supported Dev Container substitutions include a stable workspace ID.

- `sshpod forward` binds foreground, loopback-only TCP listeners for local and
  SSH workspaces. It accepts explicit mappings or declared `forwardPorts` and
  terminal port attributes. The live suite checks binary streams on both providers.
- `sshpod sync` sends local project snapshots over OpenSSH and checks for
  remote edits and independent commits before updating its dedicated checkout.

- `rebuild` stages a replacement and restores the old container if setup fails.
  Rerunning an interrupted rebuild recovers the recorded transaction.
- `delete` removes a managed container and its selected provider target while
  keeping the checkout and named volumes.

- Build-time OCI and local Dev Container Features with options, install order,
  frozen project lockfiles and local input drift detection. Projects using
  Features need the optional upstream Dev Container CLI on their provider.
- Dockerfile builds accept Podman layer cache repositories and validated build
  options for host entries, labels, platform, network, pulling and cache reuse.

- Reproducible Ubuntu, Rust and Dockerfile workflows in `just test-integration`
  with pinned images and disposable Podman storage. The loopback OpenSSH test
  can also clone, build, test and resume the Rust project with `--rust`.
- A live local Podman test verifies startup hook order across creation, reuse
  and restart, and reads a persistent named volume from a second container.

- `exec` and `ssh` for interactive and piped commands on local and SSH
  targets, and `status` for runtime state, source and selected configuration.
- Dockerfile targets and build arguments, rootless `--userns=keep-id`, and
  provider-aware environment substitution for workspace sessions and hooks.
- Regression coverage for untouched Git signing configuration across sessions
  and restarts, including a real loopback OpenSSH and Podman workflow.
- Signed version bumps and a manual release workflow that verifies the tested
  commit, archives, Linux packages, and crate before promoting it to `main`.
- Local and OpenSSH-backed Podman providers with persistent YAML/XDG
  configuration.
- Workspace `up`, `down`, and `list` commands with deterministic container names
  and labels.
- Specification-order Dev Container discovery with explicit selection when a
  workspace contains multiple configurations.
- JSONC parsing, validation, and normalization for image, Dockerfile, and Compose
  Dev Container configurations, with actionable diagnostics.
- Runtime support for image and simple Dockerfile sources, string-form mounts,
  environment variables, users, workspace paths, and basic lifecycle commands.
- Podman availability checks through `sshpod doctor`.

### Known limitations

- Compose execution, Feature-defined runtime metadata, unrestricted build options,
  automatic UID updates, environment probing and GUI port actions are outside
  the supported runtime subset.
