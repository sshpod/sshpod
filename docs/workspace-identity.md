# Workspace identity

New workspace containers expose identity through environment variables. Use
these in shell profiles, lifecycle hooks, and scripts.

| Variable | Value |
| --- | --- |
| `SSHPOD` | `true` inside an sshpod workspace |
| `SSHPOD_WORKSPACE_ID` | The workspace name from `sshpod up` |
| `SSHPOD_WORKSPACE_UID` | The stable identifier for the workspace target, also available as `${devcontainerId}` |
| `REMOTE_CONTAINERS` | `true` for tools that recognize this Dev Container marker |

Check the values after starting a workspace.

```sh
sshpod exec demo --provider local -- printenv SSHPOD SSHPOD_WORKSPACE_ID SSHPOD_WORKSPACE_UID
```

Use the provider-specific UID when a script needs to distinguish targets with
the same workspace name. Existing standalone containers pick up these values
when recreated with `sshpod rebuild demo --provider local`.

Verify marker values on both provider paths with
`cargo test --locked --test workspace_session sets_workspace_identity`.

## Sibling worktrees

New standalone containers with a checkout mounted directly at
`/workspaces/<name>` get a root-owned, mode-1777 tmpfs at `/workspaces`
with a 1 GiB size limit.
The checkout keeps its own mount. The sticky bit protects entries owned by
other users, and Podman disables setuid and device files on the tmpfs. The
tmpfs is internal to the container, so sshpod never changes ownership or
permissions on a host directory. The tmpfs covers image content under
`/workspaces`; an additional configured mount at, below, or above that
path disables the automatic mount. An existing container gets the tmpfs on
its next rebuild when its configuration meets these conditions.

Worktrees created directly in the tmpfs are temporary. They disappear when
the container stops, including during a rebuild. Commit or copy changes you
want to keep before stopping the container. Git keeps linked-worktree
registrations in the main checkout, so a missing temporary worktree can still
reserve its branch. Inside the workspace, use `git worktree list` to inspect
the registrations and `git worktree prune --dry-run --expire now` to preview
which entries Git will remove. Reattach any persistent volume before pruning.
Run `git worktree prune --expire now` only after confirming that each listed
entry is obsolete. From the host, even persistent container paths can
appear missing.

For persistent worktrees, mount a dedicated named volume under `/workspaces`
and create worktrees inside the volume. That mount disables the automatic tmpfs.
For example, when the container and session run as the same non-root user:

```json
{
  "mounts": [
    "type=volume,source=demo-worktrees,target=/workspaces/branches,U=true"
  ]
}
```

Podman assigns ownership of that volume to the container user. Choose a
volume name unique to this checkout. From the checkout, use
`git worktree add /workspaces/branches/topic`.

## Checkout ownership and recovery

A fresh standalone managed Git clone can be removed with `delete --purge` when the
client binding matches a private provider receipt for that directory instance.
A reused clone never grants a new binding ownership, even at the expected
hashed name with the expected origin. Reuse by a second client that lacks
the receipt disqualifies the checkout. That client registers its use only
after its origin, ref and checkout root are checked again under the provider
lock, and only once the marker is synced to disk; a rejected client leaves the
owner's authority intact. Plain deletion forfeits the receipt.
Legacy checkouts, explicit paths, user-supplied local directories, Compose checkouts and all
volumes are retained. Purge uses the saved target and runs no repository hooks.

The client keeps receipts in `checkout-receipts.yaml`, a `0600` file beside
`config.yaml`. The configuration file itself gains no fields from a clone, so
an earlier release still reads an ordinary configuration. A receipt is saved
before the binding that names it and dropped only after the binding is gone.
A fresh clone's receipt is saved as soon as the clone is published. If `up`
fails before the first binding save starts, the next `up` of the same target
can present that receipt. If sshpod records the receipt against the binding
but fails to replace `config.yaml`, it cannot distinguish the interrupted
save from a deleted binding. Retrying `up` reuses the checkout without the
receipt. That checkout loses purge eligibility: even `delete --purge --force`
keeps it and reports `no matching creation receipt`.

A missing or damaged receipts file never stops other commands. A purge that
needs the receipt names the problem, and saves leave a damaged file for you
to restore.
Receipts travel to the provider on standard input, never in process arguments.
Private ownership state lives in `.sshpod-owners` in the checkout parent, and
its file names carry only a SHA-256 digest of the receipt. A quarantine is a
private directory ending in `.tree`. A clone earns a receipt only if the
checkout parent is not writable by group or others and the published
directory is the private staging directory it created, pinned by an open
descriptor from creation onwards. sshpod creates the parent with mode `0700`;
for an older group-writable one, run `chmod go-w
~/.local/share/sshpod/workspaces` on the provider so later clones qualify.
Reuse is registered against the receipt's directory only when the directory
at the checkout path is that same instance.

The checkout parent and its ancestors back to the physical login directory
must belong to the provider user. Group write is allowed for the user's
primary group. World write, symlinks and mount crossings disqualify the
checkout. If sshpod cannot verify the checkout path itself, for example
because it is a symlink, the purge stops before teardown. Fix the cause and
retry, or keep the checkout with a plain `delete`.

Even with `--force`, sshpod keeps the checkout and reports why in these cases:

- The scan finds a mount, another device, a special file, inaccessible
  directories or metadata, or cannot inspect the whole tree. Only regular
  files, directories and symlinks qualify. The scan includes Git objects.
  Removal unlinks symlinks without following them.
- The top-level `.git` is not a directory, `.git/worktrees` is nonempty,
  or there is another `.git` directory. A bare or separate Git directory
  anywhere, even in `.git/hooks`, also prevents removal, except for stores
  under `.git/modules`. A submodule's `.git` file must name a directory
  inside that store without traversing symlinks.
- Another binding on the same SSH destination or local account uses the checkout, or another
  running or stopped Podman container mounts it, an ancestor or a descendant.
  sshpod compares recorded paths both lexically and by their final real path
  on the provider. It also checks external container root filesystems and
  named volume storage, including bind devices. Explicit paths are compared
  only for bindings on the same SSH destination or for local bindings.

**Purge deletes the checkout directory like `rm -r`; do not point other tools
into it.** sshpod cannot discover hand-made host bind mounts or symlinks from
outside the checkout into it. It does not trace intermediate symlink hops.

The Linux provider needs procfs mount IDs, inode birth times reported by
`stat`, Python 3 (`python3`), `timeout`, and the configured Podman executable.
Without `--force`, it also needs Git and the POSIX tools of the Git check.
Every tool is found on the login `PATH`, so GNU and BusyBox userlands both work.
`doctor --provider` reports Python 3 availability. If a tool is missing, the
purge names it before stopping or removing anything. Install it and retry.
Each inventory check uses one bounded Podman call per kind.
If the initial inventory fails, is malformed, or exceeds a limit, such as
4096 containers, the purge stops before teardown and names the cause.

The Git check considers staged, unstaged, untracked and ignored files,
stashes, detached HEAD and local branches. Publication is assessed against
cached remote refs. No fetch occurs, so a branch deleted upstream may still
appear published. Commits reachable only from reflogs, `ORIG_HEAD` or
`FETCH_HEAD` count as unpublished. Tags cannot be traced to a remote offline,
so any tag added, moved or deleted since the clone requires consent.
Git uses no system or global configuration, hooks, fsmonitor or optional
locks. Submodules, executable Git settings, a non-empty `.git/info/attributes`
and unknown entries in the Git directory make publication unverifiable.
Type `yes` on the controlling terminal
to authorize possible data loss. EOF or refusal aborts before container
removal. `--purge --force` skips this check only.

After removing the container, sshpod journals the purge in the strict target
binding and checks the checkout again under its provider lock. Older clients
reject the unknown `purgePending` field when loading this configuration.
Finish the purge before downgrading. The authorized checkout moves into
a fresh private quarantine directory in the checkout parent before recursive
removal, so the rename can never replace an existing entry. Under the same
lock, sshpod verifies the directory identity and repeats the tree, Git layout
and dependency checks inside quarantine before deleting any entries.
The provider retains small receipt and lock files for retry identification.
If a retry finds the checkout still at its original path, never quarantined,
and now kept for any reason, such as sharing, a container or an unsupported
layout, it finishes with the checkout kept and reports why. A quarantined
checkout must be finished; the error then names what blocks it.
If removal fails, for example because of files owned by a container user,
restore access in the quarantine and repeat the `delete --purge` command the
error shows, which names the workspace and provider. `sshpod status` reports
the pending purge with the same command. Until then startup, sessions, rebuild
and ordinary deletion refuse the target. If the binding was removed but the
receipts file could not be trimmed afterwards, the command succeeds with a
warning and the next configuration change trims it. Likewise, if the
configuration was replaced but its directory could not be synced, the command
succeeds with a warning that names the target. A retry
continues inside the verified quarantine without rerunning Git status on a
partially removed repository. Submodule gitfiles that name the original path are read
relative to the quarantine. A new entry at the original checkout path survives. The final
configuration commit forgets the binding. If shutdown introduces a new Git
risk or changes the observable dirty tree after confirmation, the checkout
stays at its original path and the retry requests consent. Consent includes a
bounded fingerprint of file and directory metadata.

If the client receipt is missing, restore `checkout-receipts.yaml` from backup.
To preserve the checkout instead, first save everything in its quarantine,
move `checkout` back without overwriting a replacement, then use `rmdir` on
the verified-empty `.tree` directory. Even an empty quarantine blocks `up`.
Only then clear the affected receipt entry and `purgePending` field.

These checks assume a trusted provider account. Another process with the
same account can change its files or container mounts outside sshpod's lock.
Checkout deletion is irreversible.

Known limits, where the Git check is the protection for unsaved work:

- A concurrent `up` of another target whose configuration mounts this
  checkout can create its container after the final mount check.
- A second client running an older sshpod, or using an existing session on
  the same target name, reaches the checkout without registering reuse.
- Two SSH provider names for the same machine with different `host` values
  are not recognized as one destination.
- A crash between saving a configuration and trimming the receipt file can
  leave a receipt for a deleted binding. The next save drops it, unless a
  binding of the same name is created first.
