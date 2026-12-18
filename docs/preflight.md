# Provider readiness and project compatibility

Use `doctor` to check a registered provider and `check` to inspect the current
checkout before starting a workspace.

```sh
sshpod doctor --provider vm
sshpod doctor --provider vm --output json
sshpod check
sshpod check --provider vm
sshpod check --config .devcontainer/rust/devcontainer.json
```

`doctor --provider` checks the configured Podman executable and runtime.
It checks Git and utilities for managed checkouts on both provider types.
Missing checkout tools are optional on a local provider, which can bind a
directory directly. The SSH connection check uses an existing trusted host key
and non-interactive authentication. The report includes each check and returns a nonzero exit
status if a required check fails. A `warn` result is advisory and never
changes the exit status. Unavailable prerequisites appear as skipped. The
optional `Dev Container CLI` (for Feature builds) and `Python 3` (for
`delete --purge`) checks pass when the tool is on the provider's PATH and
show `skip` when it is missing. Plain `doctor` retains the local Podman version
check.

## Runtime checks

The Podman runtime check reads the engine's rootless mode, effective user
namespace mappings, and SELinux status from the same `podman info` call, in
the same SSH connection as every other check. When the runtime is unavailable
these rows are skipped.

| Check | pass | warn | fail or skip |
| --- | --- | --- | --- |
| `Rootless` | rootless Podman | rootful Podman, or unknown | none |
| `Subordinate UIDs`, `Subordinate GIDs` | a mapped range larger than one ID | the mappings could not be read | fail: rootless with no range larger than one ID; skip: rootful |
| `SELinux` | enforcing, or disabled | permissive, or enabled with an unknown mode | none |

- Rootful Podman warns because containers then run with the provider user's
  root authority; sshpod is designed for rootless Podman.
- Subordinate UIDs and GIDs are graded separately. A rootless engine whose
  mappings contain only the caller's own ID cannot give a container more than
  one ID, which usually breaks image extraction and `keep-id`. Ask the
  provider administrator to add ranges for the user to `/etc/subuid` and
  `/etc/subgid` (or the configured identity service), install `newuidmap`
  and `newgidmap`, then run `podman system migrate`. The check reads the
  engine's effective mappings, not those files, and a mapped range does not
  prove that every `keep-id` mapping a project requests fits.
- The provider's `/sys/fs/selinux/enforce` is read directly, rather than
  through the configured Podman executable, whenever the engine's projection
  is captured. Its value is used only when the engine runs on the provider
  and reports SELinux enabled. A remote engine (for example a Podman machine)
  reports only whether SELinux is enabled: disabled is reported as disabled,
  and an enabled remote engine's mode is unknown. With SELinux
  enforcing, the default workspace mount already relabels the checkout with
  `relabel=shared`, so `devcontainer.json` needs no SELinux options for it;
  see [troubleshooting](../README.md#troubleshooting-commands).
- If the engine rejects the projection, for example an older Podman without
  one of its fields, sshpod checks readiness with a plain `podman info` and
  reports these facts as unknown. Engine output is validated and never echoed;
  output over 2 KiB, malformed values, and a timed-out or oversized probe also
  leave them unknown.

The same probe reports host facts as inventory: logical CPUs, total memory,
and available storage in the current directory locally or, over SSH, an
estimate for the default checkout directory under the login directory. Facts
are never compared or failed here, and each is `unknown` when it cannot be
read, when its command fails, or when the provider is not Linux. Each fact
command, including the whole storage lookup, is limited to 5 seconds when the
provider has `timeout(1)`; without it a hung mount can block the probe. A
timeout or oversized output while reading facts leaves them unknown without
failing the readiness checks.

On an SSH provider, when `loginctl` reports the non-root account's lingering
setting, the report includes **Login lingering**. A disabled setting produces
an advisory because host logout policy can stop rootless Podman. On a
systemd provider that should keep workspaces running after the last login
ends, have an administrator run `sudo loginctl enable-linger USER` on the
provider. This keeps the systemd user manager running after logout and starts
it at boot. [loginctl manual](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html)

With `restart: unless-stopped` configured on a provider, doctor reports
boot-service enablement and policy support as separate advisory checks.
It reads the installed `podman-restart.service` and its drop-ins using the
systemd user manager for rootless Podman or the system manager for rootful
Podman. Recognized commands show whether the unit selects eligible
`unless-stopped` containers at boot and preserves their eligibility at
shutdown. Incomplete reads or unfamiliar commands or settings yield `unknown`.
Units that select `unless-stopped` also require a verifiable executable path
that matches the provider's Podman path or its successfully resolved symbolic
link destination. If either reported path is malformed, the executable remains
unverified. An older or unparseable release
leaves support `unknown` because the binary may lack the unit's options.
Distribution builds can backport those options without changing the reported
release. When the unit cannot be read, the version gives an upstream baseline
and the installed behavior remains `unknown`.

The policy result covers the commands in the unit. The systemd manager's
environment, container storage configuration, and login lingering can also
affect whether workspaces start at boot. The checks are read-only and do
not change the exit status. Run `doctor` when changing a provider's restart
setup. `up` and `rebuild` avoid repeating this provider-level advisory.

Upstream Podman 5.8.0 introduced the startup filter for `unless-stopped`.
Earlier releases' units select only `always`, so workspaces using
`unless-stopped` stay stopped after reboot. Podman 5.8.2 fixed the shutdown
command that could prevent these containers from starting on the next boot
in 5.8.0 and 5.8.1. Distribution patches can change this behavior.
[Podman v5.7.1 unit](https://raw.githubusercontent.com/containers/podman/v5.7.1/contrib/systemd/system/podman-restart.service.in),
[v5.8.0 unit](https://raw.githubusercontent.com/containers/podman/v5.8.0/contrib/systemd/system/podman-restart.service.in),
[v5.8.1 unit](https://raw.githubusercontent.com/containers/podman/v5.8.1/contrib/systemd/system/podman-restart.service.in),
[v5.8.2 unit](https://raw.githubusercontent.com/containers/podman/v5.8.2/contrib/systemd/system/podman-restart.service.in),
[v6.0.0 unit](https://raw.githubusercontent.com/containers/podman/v6.0.0/contrib/systemd/system/podman-restart.service.in).

When the installed unit starts only `always` containers, enabling the service
cannot restart `unless-stopped` workspaces. Doctor then reports a disabled
service as `skip` and gives no enablement advice, so the unit limitation is
the only warning. Upgrade to a Podman release whose unit supports the policy,
or recover with `sshpod up`.

Run `sshpod up` to recover stopped workspaces. For rootless boot
enablement, where the unit supports the policy, run
`systemctl --user enable podman-restart.service` as the
provider login user. See [recovery after a provider reboot](../README.md#recover-after-a-provider-reboot)
for workspace and session secret recovery.

If the probe times out during a Podman runtime or Compose check, that check
appears as skipped with an incomplete inspection. The report still records
the probe failure and preserves any completed checks.

`check` discovers or selects a Dev Container in the current checkout. It
uses the same static runtime checks as `up`, reports unsupported properties
together, and lists checks that require the provider, such as image metadata,
Compose service resolution, Feature installation, or variable substitution in
runtime settings. With `--provider`, it also runs the provider readiness checks
and exits unsuccessfully if either report identifies a blocker. It also checks
for the Compose backend or Dev Container CLI when the project needs them. It performs no
clone, container build, or lifecycle hook.

For each local Feature, `check` applies the reference rules `up` uses, then
reads its `devcontainer-feature.json` as JSONC from a regular file beneath
`.devcontainer`, opening each path component without following a symlink. It
refuses symlinked Feature roots, a Feature containing a symlink or special
file, and repeated keys, and reports the runtime settings it requests;
settings that need approval also appear as `Requires approval` lines.
Build-only properties such as `options` and `containerEnv` are accepted,
unknown keys such as `$schema` are ignored, and unsupported runtime properties, such as
`waitFor` or `initializeCommand`, are reported together with the project's,
as is a `dependsOn` entry absent from the project and the verified OCI
lockfile inventory. When a lockfile exists, every directly declared OCI
Feature needs an entry, even when other entries pin its dependencies.
`up` reads the staged manifest with the same rules before the build, then
verifies the resolved inventory through the CLI's frozen mode. The report
marks OCI Features as unresolved until the build produces their metadata:

```text
Feature "./.devcontainer/tool" requests runtime settings: init, capAdd NET_RAW
Feature "ghcr.io/example/features/tool:1": runtime metadata unresolved
Requires approval: cap-add:NET_RAW
```

For standalone workspaces, `check` validates local Feature `remoteEnv` names
and string or null values without printing them. Provider environment
references are rejected. `up` also validates attributed Feature entries
in the built image and verifies the inherited metadata when it creates the
container. See [Feature runtime settings](../README.md#runtime-support) for
precedence and the OCI builder limitation.

An explicit `waitFor` is accepted and reported with its value, because sshpod
always completes startup hooks through `postStartCommand` before it returns:

```text
Accepted: waitFor=updateContentCommand; sshpod waits through postStartCommand
```

The report always names the effective
[`userEnvProbe`](session-environment.md#user-environment-probe) and whether
the project set it or it is the default. `check` never runs the probe:

```text
userEnvProbe: loginInteractiveShell (default)
```

`hostRequirements` are [advisory](../README.md#host-requirements). With
`--provider`, `check` prints a warning for each unmet or unknown CPU, memory,
or storage requirement and still exits successfully when they are the only
problems. A GPU request always warns that GPU access is not configured.

Run `cargo test --locked --test workspace_session preflight::` to test both
reports and offline workspace status.

## Mount errors during creation

Podman can quote values supplied through mount variables. If a string mount
uses a variable and the resolved mount has withheld options or ambiguous
fields, `up` and `rebuild` withhold Podman's raw creation diagnostics. A
Podman refusal reports the provider, exit status, and the position of the
setting that triggered withholding (`workspaceMount` or `mounts[N]`). The
failure may be unrelated to that setting. To see Podman's message, replace
the affected substitutions with literal mount options in `devcontainer.json`.
Literal mounts keep normal diagnostics. SSH failures and private environment
delivery failures report the stage that failed.

If `up` detects creation drift in an existing standalone container, it lists
mount changes first, followed by other settings by name and then by numeric
index. It shows up to twelve changes after matching mounts by target, and
counts the remaining changes on a separate line. See
[configuration drift](../README.md#configuration-changes).
