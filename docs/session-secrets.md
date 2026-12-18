# Session secrets

Use session secrets to make a small set of client files available to a running
workspace until you replace them, remove them, or stop the container. This
works with local and SSH providers running native Linux Podman. Podman remote
mode, including a provider configured with `CONTAINER_HOST`, is unsupported.

## Automatic mappings

On a trusted workspace, save client paths in your own sshpod config. Only
this config can request files. Repository `secrets` metadata remains inert.

```sh
sshpod secret map demo ~/.kube/config --to /run/sshpod-secrets/files/kubeconfig --provider vm
sshpod secret maps demo --provider vm
sshpod rebuild demo --provider vm
sshpod status demo --secrets --provider vm
sshpod secret unmap demo --to /run/sshpod-secrets/files/kubeconfig --provider vm
sshpod up demo --provider vm
```

`maps` and `unmap` operate offline on an existing workspace binding. `map`
also operates offline for standalone workspaces. For Compose, it verifies the
tmpfs on the running workspace service. These commands leave containers
stopped or running as they found them and transfer no file contents. `map` checks the
client files and saves absolute paths. Repeating an identical mapping or
removing an absent one is safe. Unmap before changing a destination's source.
Alternatively, edit `targetOptions` in `config.yaml` under the workspace and
provider names. Use absolute client paths, without shell expansion:

```yaml
targetOptions:
  demo:
    vm:
      secretMappings:
        - client: /home/me/.kube/config
          to: /run/sshpod-secrets/files/kubeconfig
```

Use a unique filename directly under `/run/sshpod-secrets/files/`. The
`put` limits and naming rules below apply, except that destination names
replace client basenames. At standalone creation sshpod reserves `/run/sshpod-secrets`
and adds a mode 0700 tmpfs owned by the session user when mappings exist.
For an explicit session user, sshpod runs `chmod` and `chown` as container
root on the verified mount root only. This step receives no file data.
The session user performs all staging, publication and removal.
Keep workspace folders and mounts clear of it and its `/var/run` alias.
Rebuild once if the container lacks the mount or its session user changed.
Preserve work in the writable layer before rebuilding.

For Compose mappings, declare the tmpfs example below at
`/run/sshpod-secrets` and configure its ownership for the session user.
Register the mapping against the running service. sshpod verifies the
dedicated mount and session access before reading file contents for
delivery. A different container or session user requires registration again.
Compose manages the mount's ownership and permissions.

Every `up` (even when running), `ssh --start` and `rebuild` stages all files
and swaps one `files` link before container lifecycle commands or dotfiles.
Failure blocks hooks. The provider's `initializeCommand` and the container
entrypoint run earlier and cannot rely on the files. A removed mapping
disappears at the next successful reconciliation; removing the last mapping
removes the managed link then. Use `down` to clear tmpfs immediately.
If you edit mappings in `config.yaml` during startup or rebuild, delivery
may use the earlier snapshot, but the next start applies your edits.
After a restart outside sshpod the files are missing until the next sshpod
startup. Plain `ssh` and `exec` do not refresh files.

Published files are mode 0400 and their containing directory is mode 0500.
These permissions restrict access, **not immutability**: the mount remains
writable and the session user can change permissions or copy the data.
The security limits below apply to every delivery.

## Prepare the workspace

For manual `put`, give the session user a private, writable tmpfs. For image and Dockerfile
workspaces, include this mount in `devcontainer.json` before creation.

```json
{
  "mounts": ["type=tmpfs,destination=/run/secrets,tmpfs-mode=0700,U=true"]
}
```

On rootless Podman, the default tmpfs is owned by root with mode 0700.
`U=true` assigns it to the container user. Make sure the session uses that
user or otherwise has access to the mount. A different `remoteUser` may
lack access.

For Compose workspaces, sshpod rejects `mounts` in `devcontainer.json`.
Declare the tmpfs on the workspace service in the Compose file. For example,
for a session running as UID and GID 1000, add the following to the service.

```yaml
services:
  app:
    tmpfs:
      - /run/secrets:mode=0700,uid=1000,gid=1000
```

Adjust the IDs for your session user. The Compose backend must pass the
mount to Podman so container inspection records the tmpfs destination.
Preserve any changes in the writable layer and explicitly replace an existing
Compose workspace to apply mount changes.

The container needs Linux procfs with `mountinfo` and `fdinfo`, and
`/bin/sh` with physical `cd -P` and `pwd -P`, `read`, `printf`, `test`,
`trap`, `umask`, noclobber and descriptor redirection. Install `cat`,
`mkdir`, `ln`, `mv` with `-T`, `rm`, `rmdir`, `chmod` and `wc`.
The publisher checks that it can replace a symlink to a nonempty directory.

## CLI reference

```text
sshpod secret put <workspace> <client-path>... --to <container-dir> [--provider <name>]
sshpod secret rm <workspace> --to <container-dir> [--provider <name>]
sshpod status <workspace> --secrets [--provider <name>] [--output text|json]
```

For example, publish two files under a single link and inspect the metadata.

```sh
sshpod secret put demo ./config ./token --to /run/secrets/app
sshpod status demo --secrets
sshpod status demo --secrets --output json
sshpod secret rm demo --to /run/secrets/app
```

Both commands confirm what they did on standard output, without file names or
contents: `Published 2 files to "/run/secrets/app" on workspace "demo"` and
`Removed the managed files at "/run/secrets/app" on workspace "demo"`.

- **Put** publishes `config` and `token` as files in `/run/secrets/app`.
  Supply 1–64 regular files, up to 1 MiB combined. Empty and binary files are
  valid. Use relative or absolute client paths without parent traversal or
  symlinks in any component. Basenames must be unique and 1–100 bytes long.
  The client opens and checks every file before sending any bytes. Changes in
  length during reading abort the operation. The snapshot is best effort
  because in-place edits of the same length may escape detection.
- **Destination** names a managed link. Choose an absent path or a link
  previously published by sshpod for that target. Its parent must already
  exist on a Podman-managed tmpfs and match its physical, absolute spelling.
  Specify the child path, leaving the mount root itself intact. Existing
  directories, files and foreign or dangling links are refused.
  Use ASCII letters, digits, dots, underscores and hyphens for target
  components and client basenames. Ordinary dotfiles are fine. Empty
  components, `.`, `..`, the prefix `.sshpod-` and the substring
  `.sshpod-next-` are reserved. Leave room for the temporary link suffix.
- **Status** adds one bounded container execution to inspect generation
  metadata. It reports the target, entry names, whether the public link
  currently resolves to that generation, client publication time in Unix
  seconds and approximate age. It never reads file contents. Inactive
  generations may be staging or awaiting cleanup. The publishing client
  records its time at staging, so transfer duration and clock skew between
  clients affect age. Future times display an age of zero. Plain `status`
  skips this probe and omits the JSON field. If some tmpfs mounts are
  inaccessible, status retains observations from accessible mounts and
  warns that inspection is incomplete (`secrets_incomplete` in JSON).
  With no verified observations in a partial scan, JSON reports
  `secrets: null`. If no eligible mount is accessible or a marker identifies
  a different session user, inspection fails with recovery instructions.
  During concurrent replacement, status retries within the same execution
  and reports unavailable if the observations keep changing.
  See [JSON output](json-output.md).
- **Remove** unlinks only a verified managed link and retires marked
  generations for the same target. An absent target is safe to remove again.
  Cleanup deletes only manifest entries and removes empty directories.
  Unexpected entries can prevent cleanup. Remove unexpected entries only
  after identifying their origin, then retry removal.

These operations use the loaded project's session user and never start the
workspace or run lifecycle hooks. Restore the original project and user if
configuration changes prevent inspection or removal. Running `sshpod down`
clears the entire tmpfs, including other targets. Publish again after `up`.

## Replacement, interruption and recovery

Each put replaces the entire set. The public path switches atomically between
complete generations by renaming a fresh symlink in the same directory.
Separate opens can straddle a switch. The old generation is removed immediately,
so a reader traversing it can encounter missing entries. Open descriptors keep
their old contents. There is no multi-file snapshot guarantee.

A lock at the tmpfs root serializes cooperating writers and removals across
clients. Retry a busy operation after the other command finishes. The last
successful publication wins. Each file needs one separate SSH invocation on an
SSH provider. The transfer deadline is 30 seconds plus one second per file,
including coordination. Closing the connection before publication triggers
best-effort staging cleanup. A later put or removal reclaims marked leftovers
under the lock. If a hard interruption leaves a stale lock, use `sshpod down`
and `sshpod up` to clear it. sshpod never breaks a lock automatically.

Initialization uses a private `.init` directory until the marker and file
directory are ready. A hard interruption can leave an incomplete entry.
Put, removal and explicit status skip these entries and report a warning.
They leave unverified entries untouched. Stopping the workspace clears them
along with everything else on the tmpfs.

If confirmation is lost after requesting publication or removal, inspect
the current generation before retrying. For example, run
`sshpod status demo --secrets --provider local` for the local target of
`demo`. Removal is safe to retry even if the link is already gone. If
publication succeeded but retirement failed, the new generation is already
visible. The next successful put or removal reclaims the old generation.

## Security limits

Use only a trusted provider and trusted workspace. sshpod checks both the
Podman tmpfs record and the container's covering mount, then verifies each
open destination's mount ID before sending bytes. There is no disk fallback.
For manual puts the session user creates private directories with mode 0700
and files with mode 0600. File bytes travel through non-terminal stdin pipes directly into
tmpfs. sshpod keeps them out of arguments, environment variables, provider
temporary files, workspace records and diagnostics. Treat paths, filenames,
sizes and timing as visible metadata.

Plaintext passes through client and provider memory. **tmpfs can swap.**
Host swap, crash dumps, recording and external wrappers are outside sshpod's
control. Privileged processes on the provider or inside the container, and
other processes running as the session user, can read or persist the data.
A malicious workspace can falsify checks or interfere with publication,
mounts and cleanup. Replacement, removal and shutdown cannot revoke copies
or access through already-open file descriptors.
