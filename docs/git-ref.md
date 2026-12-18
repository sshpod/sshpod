# Git URLs and refs

Pass a Git URL directly to `sshpod up` to clone on a local or SSH provider. The
repository basename supplies the workspace name. The older `up NAME --repo URL`
form uses the same clone path. Use `--name` when the same repository needs
multiple targets on one provider.

```sh
sshpod up git@github.com:example/infra.git --provider vm
sshpod up git@github.com:example/infra.git --provider vm --name infra-review --ref feature/vault
sshpod up infra-release --provider vm --repo git@github.com:example/infra.git --ref v1.2.0
```

Use `--ref` with a branch, tag, or full commit ID that the clone contains, or
with any other fully qualified ref the remote publishes. Use
`refs/heads/<branch>` or `refs/tags/<tag>` to disambiguate matching names.
sshpod selects the ref before looking for a Dev Container. Branches start on a
local tracking branch. Tags and full commit IDs start at a detached HEAD.
Without a ref, the remote's default branch is used.

To review a pull or merge request in a fresh workspace, pass its ref:

```sh
sshpod up git@github.com:example/infra.git --provider vm --name infra-pr-123 --ref refs/pull/123/head
sshpod up git@gitlab.com:example/infra.git --provider vm --name infra-mr-7 --ref refs/merge-requests/7/head
```

For a `refs/` name other than `refs/heads/` and `refs/tags/`, sshpod clones
the full history without a checkout, fetches only that ref, and checks it out
at a detached HEAD. The remote must publish the ref to the provider's
credentials. Some forges publish only `head` refs for requests from forks, or
hide merge refs.

sshpod checks refs with Git's ref name rules before running anything on the
provider, and the provider repeats the check with `git check-ref-format`.
Short names are checked as `refs/heads/<name>`. Empty refs, `@`, refs starting
with `-` or ending with `.`, ASCII control bytes below 0x20 and DEL (0x7f),
spaces, `..`, `@{`, `~ ^ : ? * [ \`, empty or `.`-prefixed components, and
components ending in `.lock` are rejected. Saved refs in the configuration
file are checked the same way when it is loaded. A saved ref that fails the
check stops every command from loading the configuration, `sshpod delete`
included, so edit the configuration file to fix or remove that target's
`gitRef`.

The target records the repository and requested ref. Reopening a workspace
preserves its checkout. An omitted `--ref` reuses the saved ref, and sshpod
never fetches, resets, or checks out again, so local edits and the reviewed
commit stay in place even after the pull request is updated. To review an
updated request, use Git in the workspace or start a new workspace name. Use a
new workspace name to select a different ref without disturbing local edits,
or adopt a checked-out branch with `pull --ref`.
A failed first clone or fetch, for example of a ref the remote does not
publish yet, leaves neither a checkout nor a saved ref, so the next attempt
may choose any ref. Once a checkout has completed or the target has saved its
ref, retry a failed setup with that same ref.

The provider account's Git configuration and credentials apply to the initial
clone and ref fetch. `sshpod up --forward-agent` enables agent access inside
the workspace after checkout. If Git reports that the SSH host rejected the
account's public key authentication, sshpod adds a hint to configure an SSH
key on the provider for that host or use an HTTPS URL with a credential helper.

Managed checkouts use `flock`, `mktemp`, and `mv -nT` on the provider to serialize
clones, publish completed checkouts, and clean up interrupted staging on retry.

## Refresh an existing checkout

Use `sshpod pull` from the client when the managed Git target is running:

```sh
sshpod pull demo --provider vm
```

To adopt a different branch, switch to it inside the workspace and configure
its same-named upstream on `origin`. Then run the following from the client.

```sh
sshpod pull demo --provider vm --ref main
```

The command updates the current branch and records it in the checkout and the
client binding. If saving the binding fails, or a second client still has the
old ref, run `sshpod up demo --provider vm --ref main`. This adopts the
checkout's verified record without switching Git branches or cloning, even
when the workspace container is stopped or absent.

`sshpod status` reports the recorded ref and the current branch separately.
A workspace cloned from a URL without `--ref` records no ref: it follows
whatever branch is checked out, and a later clone would use the origin's
default branch again. Status then shows `Git ref: none recorded` beside the
current branch, with no `Origin ref` line, and the ref warnings do not apply.
sshpod does not record the default branch on its own, because that would turn
"follow the default" into a pin the user never asked for and warn whenever
they switch branches. Run `sshpod pull demo --provider vm --ref main` to
record the checked-out branch when you want it compared with the origin. In
JSON, `git_ref` and `git_checkout_ref` are null for such a workspace.

For a recorded ref, status uses the provider's credentials for a bounded, noninteractive lookup of
named refs on the configured origin. New checkouts and `pull --ref` record the
selected ref namespace, so a tag cannot mask a deleted branch. Older
checkouts infer the branch from a surviving local or tracking ref when
available. A failed lookup reports the origin ref as unavailable. Full commit
IDs do not have a named ref to look up.

Git runs inside the container as the workspace user and uses the Git
configuration and credentials available there. For an origin reached over
SSH, such as `git@github.com:example/infra.git`, forward your SSH agent for
the pull with `sshpod pull demo --provider vm --forward-agent`, unless the
provider or workspace already forwards it. When the fetch fails for an SSH
remote and no agent was forwarded, the error says so and suggests the flag;
other failures keep the general hint to check the remote and credentials. The
remote's URL is never printed. The command requires the
provider-managed checkout to be mounted read-write without overlapping mounts
inside it. It checks the stored origin URL and fetches the current branch's
configured upstream. It fast-forwards when the checkout is clean and no local
commits would be lost. Existing ignored files are protected from replacement.
If the branch is detached or has diverged, use Git in the workspace to choose
how to proceed. If another process is writing to the checkout, wait for it to
finish before pulling. The command checks for changes again after fetching,
and Git checks for paths it would overwrite during the update. If a forced
termination leaves `.git/sshpod-pull.lock` behind, the next pull says so:
confirm that no pull is active before removing the empty lock directory.
If Git metadata permissions prevent creating the lock directory, the error
points to `.git`. If the workspace container is missing or stopped, the
error gives the `sshpod up` command for the selected workspace and provider.

Pull uses the same bounded, verified configuration reader and recorded session
identity as attachment. It checks runtime settings and recorded Feature requests
against provider grants and any `--allow SETTING` approvals supplied for the
current pull. For example, use
`sshpod pull demo --provider vm --allow selinux-label-disable` for a one-time
approval. Additional elevated settings still require approval. Pull verifies the provider engine and
container network when `appPort` is requested, before running Git. Invalid or
unreadable configuration stops pull; use `ssh --recover` to repair an invalid
configuration when the container has a recorded recovery identity.

For a `--subdir` target, pull still updates the whole repository. Mount the
whole checkout read-write: the default subdirectory-only mount does not expose
its Git metadata. Configuration is still read and verified inside the selected
subdirectory.

After a successful update that changes container creation settings, run
`sshpod up` to check for drift before choosing to rebuild.

## Workspace subdirectories

In a monorepo whose Dev Container lives below the repository root, pass
`--subdir` with a directory relative to the checkout:

```sh
sshpod up git@github.com:example/platform.git --provider vm --subdir services/api
sshpod up api --provider vm --repo git@github.com:example/platform.git --subdir services/api
```

sshpod clones the whole repository, then uses the subdirectory as the
workspace root: it discovers `devcontainer.json` there, `--config` paths are
relative to it, `${localWorkspaceFolder}` and
`${localWorkspaceFolderBasename}` name it, `initializeCommand` runs in it, and
the default workspace mount binds it. Every later command, including `ssh`,
`exec`, `forward`, `rebuild`, `status`, and `customizations`, reads the
project from the same directory. Run `sshpod check --provider <name>` from
the subdirectory of an existing clone to see the `--subdir` value for a
managed checkout. For an SSH provider, `check` reports a directory that no
value can name, such as one more than 1024 bytes below the checkout root, as
unsupported.

`--subdir` applies only to targets that sshpod clones from a Git URL.
Directory-bound targets already use the directory you name. The selector is
literal and must be relative,
non-empty, and free of control characters, and no component may be empty,
`.`, `..`, or `.git`. One trailing slash is dropped, so `services/api/` and
`services/api` are the same subdirectory. Compose configurations are not
supported in a subdirectory yet; sshpod refuses them before running
`initializeCommand`.

Symbolic links inside the checkout may lead to the subdirectory. On every
command, sshpod refuses a checkout that has been replaced by a link. Restore
that checkout directory on the provider after preserving any work. Ancestors
such as `.local/share` or the workspaces directory may be links. sshpod resolves
the subdirectory on the provider one component at a time, and requires every
directory it reaches to stay strictly inside the physical checkout and
outside its `.git` directory. The physical directory is recorded when the
target is created. Each command resolves it with one provider call when it
reads the project, and again after `initializeCommand` and before a container
is created. If a link later leads somewhere else, including when
`initializeCommand` changes it, execution fails until the recorded destination
is restored on the provider. `status` keeps reporting the container alongside
any subdirectory verification error. Podman receives the physical
path, so the mount checks for commas, double quotes, and control characters
apply to the directory the link reaches.

The selected configuration file must lie inside the subdirectory. sshpod
opens it on the provider, checks that the open file is a regular file inside
the physical subdirectory, and reads that same file in one call. A
configuration link that leads to a sibling directory or outside the checkout
is refused by design, because the container can rewrite links in its mounted
directory at any time; copy the file into the subdirectory instead. Links
that stay inside the subdirectory are read. This check names the open file
through `/proc`, so subdirectory targets need a Linux provider.

For selectors starting with `-`, use the `--subdir=<value>` form, for example
`--subdir=-lead`. Shell-quote values containing spaces or metacharacters, for
example `--subdir='services/api app'`.

The subdirectory is fixed when the target is created. Omitting `--subdir` or
repeating the same value reuses it; a different value fails, so use `--name`
to create another workspace for another subdirectory. A first start that
cannot find, validate, or approve the subdirectory's configuration saves
nothing, so the next attempt may choose any subdirectory. That includes
creation inputs the configuration alone decides, such as an invalid image
reference or Dockerfile path; a Dockerfile itself is read after
`initializeCommand`, which may generate it. If a container that sshpod manages
already holds the new target's name, for example after the target's settings
were lost, the target adopts it only when the container was created for the
same subdirectory and configuration; otherwise nothing is saved. The target is saved
with the selected configuration path immediately before `initializeCommand`
first runs. `sshpod delete` forgets the
target even when the subdirectory no longer exists. Ordinary deletion keeps
the checkout. Explicit `delete --purge` considers the entire original checkout,
including sibling directories outside the selected subdirectory.

The default mount contains only the subdirectory, so the checkout's `.git`
directory is not in the container and Git there sees no repository. Run Git
on the provider in the checkout, or set `workspaceMount` and `workspaceFolder`
to mount the whole checkout. Links in the subdirectory that point to its
siblings dangle inside the container.

The target records `subdir` and `physicalSubdir` under `targetOptions`.
sshpod 0.3.0 rejects the file. sshpod 0.2.0 ignores `targetOptions` and drops
it on its next save. Delete subdirectory targets with this version before
downgrading.

## Submodules

A new managed checkout initializes its Git submodules, recursively, before it is
published, so code, Dockerfiles, and Dev Container configuration kept in a
submodule are available, and `devcontainer.json` is discovered inside one.
Each submodule is checked out at the commit the repository records, for every
kind of `--ref`. sshpod prints `Initializing Git submodules` while this runs.
A repository without submodules is published exactly as before.

Submodule URLs come from the repository, so sshpod restricts them:

- Only `http`, `https`, `ssh`, and `git` transports are allowed. Local paths,
  `file://`, and `ext::` URLs fail, so provider-local mirrors configured with
  `insteadOf` apply to the main clone but not to submodules.
- No hook runs while sshpod prepares the checkout, including hooks configured
  with the provider's `core.hooksPath`, at any submodule depth.
- Every submodule is checked out at every depth, whatever its `update`
  setting or the provider's `submodule.active`, `submodule.<name>.active`, and
  `submodule.recurse` settings. Git rejects
  `update = !command` in `.gitmodules`, and sshpod never runs such a command.
  A submodule marked `update = none` is still initialized, because sshpod
  creates a complete checkout.
- Git LFS content is not downloaded, in the main checkout or in submodules;
  run `git lfs pull` in the workspace when you need it.
- Git never prompts. Credentials, SSH keys, and `known_hosts` entries for each
  submodule host must already work on the provider, as for the main clone.
- At most 256 submodules are initialized, counted across every depth. Each
  repository level is counted before it is fetched, and a repository that
  records more is refused without fetching that level.
- A `.gitmodules` file that does not describe every submodule its repository
  records is refused before that level is fetched. For a nested repository,
  the error names it.
- The stage stops after 30 minutes when the provider has `timeout`.
- Initialization uses `xargs -0`, `sed`, and `cut` on the provider, besides
  Git.

sshpod relies on the provider's Git to enforce the transport allowlist. Keep
Git on the provider security-maintained. Before fetching any submodule, sshpod
checks that Git reads a local repository through `file://` without the
allowlist and refuses it, as `file://` and as a plain path, with the
allowlist. If the first check fails, sshpod stops because it cannot verify
protocol restrictions; if Git accepts the repository under the allowlist,
sshpod stops with
`Provider Git does not enforce protocol restrictions; update Git`.

If a submodule cannot be fetched or checked out, nothing is published and
`sshpod up` fails. Before publishing, sshpod also checks that every submodule
at every depth is checked out at its recorded commit, so a checkout Git leaves
incomplete is never published. This check reads each repository's index, so
submodule paths may contain any character, including newlines. The error
lists up to 10 submodule paths that were not initialized, with control and
Unicode bidirectional formatting characters removed. Submodule URLs, tags,
and Git output are not shown, because they may contain credentials or
repository-controlled text. Check that the provider can
reach each submodule host and that each recorded commit is published, then
retry.

Reopening a workspace never initializes or updates submodules, so nested edits
stay in place. A checkout created by an earlier sshpod stays without
submodules; run `git submodule update --init --recursive` in the workspace or
recreate the workspace. A directory-bound local target uses your own checkout
as it is. To bind the current directory, run `sshpod up demo --provider local`
without a Git URL.

To verify ref selection, submodule initialization, and checkout reuse with
isolated Git repositories, run:

```sh
cargo test --locked --test workspace_session local_git::
cargo test --locked --test workspace_session source::
cargo test --locked --test workspace_session submodules::
cargo test --locked --test workspace_session subdir::
```
