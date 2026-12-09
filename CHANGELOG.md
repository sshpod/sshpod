# Changelog

sshpod is experimental. APIs, configuration, and behavior may change without
compatibility guarantees before 1.0. Entries under `Unreleased` are curated and
may be combined or rewritten as the prototype evolves.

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
