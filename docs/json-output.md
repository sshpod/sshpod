# JSON output

`sshpod provider list --output json` includes `ssh_args` for each provider.
Use `sshpod provider show NAME --output json` for one provider's settings,
the non-TTY SSH command prefix, selected `ssh -G` fields, and its bound
workspace targets. The command prefix excludes the operation's remote command
and can differ for interactive terminals and noninteractive probes.
For local providers, the SSH command and effective settings are null.
With `--check`, the `doctor` field includes the readiness report in the same
JSON document, and failed readiness checks still return a failure exit status.

Use `--output json` with `list`, `status`, `monitor`, `provider list`,
`provider show`, or `doctor`.

The Git fields in `status` distinguish the saved binding (`git_ref`) from
the recorded checkout ref (`git_checkout_ref`) and the current checkout
branch (`git_branch`). A detached checkout reports `detached HEAD`. The
`git_remote_ref` field is `present`, `missing`, or `unavailable`, and is null
when there is no named ref to check. `git_warnings` contains advisory messages.
Each successful command prints one JSON value to stdout. Progress and errors go
to stderr. The default output remains the terminal table or redirected text.

```sh
sshpod list --output json | jq '.[] | .workspace'
sshpod status demo --provider vm --output json | jq '{state, setup}'
sshpod provider list --output json | jq '.[] | select(.type == "ssh")'
sshpod doctor --output json | jq -r '.podman_version'
```

- `list` returns an array of workspaces with `workspace` and `targets`. Each
  target includes `provider`, `state`, `source`, and `setup_pending`.
- `status` returns `workspace`, `provider`, `container`, `state`, `source`,
  `devcontainer`, `git_ref`, `git_checkout_ref`, `git_branch`,
  `git_remote_ref`, `git_warnings`, `subdir`, `subdir_error`, `pending_hook`, `setup`,
  `recovery`, `security_options`, and
  `observed_capability_additions`, `network_mode`, `recorded_raw_run_args`,
  `requested_ports`, `published_ports`, `remote_user`, `remote_user_source`,
  `image_metadata`, `user_mapping`, `started_at`, `uptime_seconds`, `health`, and
  `agent_mount`.
  For running containers, `started_at` is an RFC 3339 timestamp, uptime is an
  estimate based on the client clock, and `health` is Podman’s health-check
  status. These three fields are null for stopped or unavailable observations.
- `status --health` adds `workspace_health`: the workspace agent's health
  snapshot with `schema_version`, `captured_at`, `workspace`, `memory`, `cpu`,
  `disk`, and `issues`. A metric that could not be read is null, and the whole
  field is null unless the container is running.
- `monitor` prints one JSON object per sample, each on its own line: the same
  snapshot as the agent reported it, with fields the client adds.
  Sampling defaults to every five seconds, with a 90% alert threshold for
  memory, CPU, disk, and inode pressure.
  `pressure_percent.memory` and `pressure_percent.cpu` compare the working set
  and the CPU rate with the workspace's limit or quota, or with provider
  capacity when it has none, and are null when that cannot be computed.
  `host_capacity` holds the provider's `cpus` and `memory_bytes`.
  `cpu_usage_hundredths_of_a_core` is the CPU rate since the previous sample,
  or null without one. For a workspace without a memory limit or CPU quota,
  `alerts` gains an entry with `metric`, `percent`, and `threshold_percent`
  when the metric is at or above its threshold against provider capacity in
  two consecutive samples, or in the single sample of `--once`, and at most
  once in five minutes per metric. An empty `alerts` array therefore does not
  mean the metric is below its threshold.
- When configured, `secret_mappings` lists the target's `client` and `to`
  paths. This is configuration, not confirmation of delivery.
- Only `status --secrets` includes `secrets`. Each [session secret generation](session-secrets.md)
  has a `path`, an `entries` array of basenames, a `current` boolean,
  `published_at` in Unix seconds and `age_seconds` estimated from client clocks.
  An empty array means no verified generations. When inspection skips incomplete
  or unrecognized generation entries, the response also includes
  `"secrets_skipped": true`. When only some eligible tmpfs mounts are
  accessible, `"secrets_incomplete": true` accompanies the observations
  from accessible mounts. In this case `secrets` is null if no generations
  could be verified. Null also indicates unavailable metadata, including
  scans that keep changing during replacement. Invalid project configuration,
  a confirmed session-user mismatch or loss of access to all eligible mounts
  can cause the command to fail. No file contents are included.
- `subdir_error` describes a saved subdirectory that cannot be verified, or,
  when the container exists, a configuration that no longer resolves inside it,
  while `state` still reports the container observation. It is `null` when
  verification succeeds or the target has no subdirectory. An SSH transport
  failure while inspecting the container or resolving its workspace root reports
  `unreachable`. A later configuration read or load failure preserves the known
  container state and leaves `requested_ports` null.
- `user_mapping.recorded` is an object with `state`: `auto`, `explicit`,
  `disabled`, `root`, or `rootful`. `auto` includes `session` and `process`
  objects with numeric `uid` and `gid`, plus the creation-time `selector` and
  its `origin` (`remoteUser`, `imageMetadata`, `containerUser`, or `imageUser`).
  Absent, malformed, or fingerprint-mismatched records are `null`.
  The bounded `sshpod.user-mapping` label embeds the creation fingerprint.
  For automatic mapping it records both ID pairs and the selector with its
  source, so resume can check identity without inspecting the image again.
  `user_mapping.observed` reports `keep-id:uid=X,gid=Y` when Podman reports
  both IDs as keep-id options or when `HostConfig.IDMappings` contains exactly
  one `X:0:1` UID entry and one `Y:0:1` GID entry. A `private` mode without
  a derivable pair is `unknown`. With no mappings, an empty mode is `default`;
  unrecognized mode names are `other`. `mismatch` is true if the observation
  contradicts the record, false if consistent, or null when not comparable
  (including `unknown` or `keep-id` without IDs for an automatic record).
  All three fields are null
  for Compose, unreachable providers, and missing containers.
- `remote_user` is the effective session user, or `null` when using the
  container default or when unavailable. `remote_user_source` distinguishes
  `project`, `image metadata`, `default`, and `automatic mapping` (recorded
  numeric IDs; `null` when the identity is unavailable).
  `image_metadata` is `recorded` even for an explicitly empty record, `legacy`
  for standalone containers without a valid record (rebuild to capture image
  defaults), or `unavailable` for missing, unreachable, or Compose containers.
  Setup is `complete`,
  `pending-hooks`, `interrupted-rebuild`, or `pending-purge`. `recovery` is the
  command that finishes it, naming the workspace and provider: `sshpod up`,
  `sshpod rebuild`, or `sshpod delete ... --purge` respectively, and `null`
  when setup is `complete`. A pending purge keeps its `recovery` even when
  another container now holds the recorded name; `state` is then `error`.
  The Dev Container path, ref, and
  hook can be null. When the SSH host is unreachable, the report still
  includes the saved target details.
- `security_options` and `observed_capability_additions` are arrays of observed
  identifiers, `[]` for successfully observed empty sets, or `null` when
  inspection is unavailable, malformed, truncated, or the container is missing.
  They come from one bounded inspection of the verified container, including
  stopped containers, and never from current configuration or grants. An SSH
  disconnect reports `state: "unreachable"` with all runtime observations null.
  Security options use canonical tokens or `unexpected security option`;
  capabilities use uppercase names without `CAP_` or `unexpected capability`.
  Known forbidden capabilities remain visible as observations.
  Podman compares capabilities against defaults to reconstruct additions, so
  an explicit default addition such as `CHOWN` may be absent. Observed
  capability additions cannot reconstruct every request or establish approval.
- `agent_mount` reports whether the container binds the agent directory sshpod
  recorded for it at the managed agent target (`true` or `false`), or `null`
  when unavailable. Any other bind there, such as a repository mount, is
  `false`. It does not identify a socket, a key, or a live
  session. It shares the bounded inspection with the other runtime fields.
- `network_mode` is an observed string or `null` when unavailable. Canonical
  labels are `host`, `pasta`, `slirp4netns`, `bridge`, `private`, `none`, `pod`,
  and `default`. Both `pod` and `pod:<id>` become `pod`.
  Host is recognized regardless of case. Namespace-path joins
  become `namespace path`, container joins become `another container`, and
  other network names become `other network`. Raw paths, IDs, and network
  names are never exposed. Missing, null, empty, or malformed values remain
  unavailable. Observed runtime fields share one inspection with a 64 KiB
  output bound; a malformed field leaves the other valid fields available.
  Failed or truncated inspection leaves all fields null. Neither grants nor
  current configuration supply observations or change creation fingerprints.
- `recorded_raw_run_args` contains ordered option names recorded at creation,
  such as `["--shm-size", "--ulimit"]`. Effects are not fully observed.
  It comes from the versioned `sshpod.raw-run-args` label on the verified
  container, including stopped containers, and never from current repository
  configuration. New containers without raw options record `[]`; absent legacy
  labels, malformed labels, unavailable inspection, and missing containers
  produce `null`. Invalid raw metadata leaves valid sibling fields available.
  Labels use `v1:<fingerprint>:<names>`. The fingerprint must match the
  container's `sshpod.fingerprint` label in the same inspection; a missing or
  mismatched fingerprint produces `null`. The names are comma-separated:
  `--shm-size`, `--memory`,
  `--memory-reservation`, `--cpus`, `--pids-limit`, `--ulimit`, or `--hostname`.
  Names are case-sensitive, contain no values, and may occur once except
  `--ulimit` may occur twice. The label is bounded to 256 bytes and eight
  names; unknown names, versions, controls, or other malformed content make
  this field `null`. Recorded metadata never authorizes creation or rebuild.
- `requested_ports` lists the canonical `appPort` mappings of the loaded Dev
  Container configuration, such as `["127.0.0.1:8080:8080/tcp"]`, `[]` when it
  requests none, or `null` when the checkout or configuration cannot be loaded
  or resolved, for Compose, and for unreachable providers. It is reported for
  a target without a container when its checkout is readable. Status never
  prompts to select a configuration; an ambiguous selection produces `null`.
- `published_ports` is an array of the running container's effective host
  bindings, each with `host_ip` (a canonical address, or `null` when Podman
  binds every address), `host_port`, `container_port`, `protocol` (`tcp`,
  `udp`, or `sctp`), and `scope` (`loopback`, `wildcard`, or `other`). It is
  `[]` for an observed container without bindings and `null` when the
  workspace uses Compose, the container is stopped, missing, or unreachable,
  or when the observation fails,
  times out, exceeds 64 KiB, or contains any malformed or duplicate key, a
  root or binding that is not an object, or a malformed address or port.
  Compose scope is not observed because stored loopback bindings can represent
  wildcard listeners inside a Podman machine guest. It comes
  from its own bounded inspection of the verified container ID, which also
  reports whether the container is running, so a failure never affects the
  other fields.
- Both workspace commands use `running`, `stopped`, `not-created`,
  `unreachable`, or `error` for state.
- `provider list` returns provider objects with `name`, `type`, `host`,
  `podman`, `allow`, `restart`, `default`, and `ssh_args`. Local providers
  have a null host and an empty `ssh_args` array. `restart` is `no` or
  `unless-stopped`, as in the provider configuration; `provider show` reports
  it as well.
  `allow` lists canonical provider-wide runtime approval identifiers.
- `doctor` returns the local executable's `podman_version`. With `--provider`,
  it returns `provider`, `checks`, `facts`, and `runtime`. Each check has
  `check`, `status` (`pass`, `warn`, `fail`, or `skip`), and `detail`. Failed
  required checks produce JSON and a nonzero exit status; `warn` never does.
  The optional `Python 3` check reports `pass` if `python3` is on the
  provider's PATH or `skip` if it is missing.
  `facts` holds `cpus`, `memory_bytes`, and `available_storage_bytes`, each an
  integer or `null` when unknown. Facts are inventory only and never affect
  the exit status.
- `runtime` holds `rootless` and `selinux_enabled` (booleans), `uid_mappings`
  and `gid_mappings` (arrays of objects with integer `container_id`,
  `host_id`, and `size`), and `selinux_mode` (`enforcing`, `permissive`, or
  `disabled`). Each is `null` when unknown; mappings are also `null` when the
  engine reports none, as rootful engines do, while `[]` means an observed
  empty list. `selinux_mode` is `disabled` whenever the engine reports SELinux
  disabled, local or remote. The provider's `/sys/fs/selinux/enforce` is read
  whenever the engine's projection is captured, but its value is used only for
  a local engine with SELinux enabled, so an enabled remote Podman engine
  reports `null`. Values are
  validated before they are reported; raw engine output is never copied.

Git URL user information, query strings, and fragments are omitted from
reported sources. Run `cargo test --locked --test workspace_session json::`
to exercise the JSON contract with disposable fixtures.
