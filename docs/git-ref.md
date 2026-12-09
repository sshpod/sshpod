# Git URLs and refs

Pass a Git URL directly to `sshpod up` to clone on the SSH provider. The
repository basename supplies the workspace name. The older `up NAME --repo URL`
form uses the same clone path. Use `--name` when the same repository needs
multiple targets on one provider.

```sh
sshpod up git@github.com:example/infra.git --provider vm
sshpod up git@github.com:example/infra.git --provider vm --name infra-review --ref feature/vault
sshpod up infra-release --provider vm --repo git@github.com:example/infra.git --ref v1.2.0
```

Use `--ref` with a branch, tag, or full commit ID available in the clone.
Use `refs/heads/<branch>` or `refs/tags/<tag>` to disambiguate matching names. sshpod
selects the ref before looking for a Dev Container. Branches start on a local
tracking branch. Tags and full commit IDs start at a detached HEAD. Without a
ref, the remote's default branch is used.

The target records the repository and requested ref. Reopening a workspace
preserves its checkout. Use a new workspace name to select a different ref
without disturbing local edits. If setup fails after a ref is checked out,
retry with that same ref. Git credentials are resolved on the provider.
SSH checkouts use `flock`, `mktemp`, and `mv -nT` on the provider to serialize
clones, publish completed checkouts, and clean up interrupted staging on retry.

## Refresh an existing checkout

Use `sshpod pull` from the client when the SSH target is running:

```sh
sshpod pull demo --provider vm
```

Git runs inside the container as the workspace user and uses the Git
configuration and credentials available there. The command requires the
provider-managed checkout to be mounted read-write without overlapping mounts
inside it. It checks the stored origin URL and fetches the current branch's
configured upstream. It fast-forwards when the checkout is clean and no local
commits would be lost. Existing ignored files are protected from replacement.
If the branch is detached or has diverged, use Git in the workspace to choose
how to proceed. If another process is writing to the checkout, wait for it to
finish before pulling. The command checks for changes again after fetching,
and Git checks for paths it would overwrite during the update. If a forced
termination leaves `.git/sshpod-pull.lock` behind, confirm that no pull is
active before removing the empty lock directory.

After a successful update that changes container creation settings, run
`sshpod up` to check for drift before choosing to rebuild.

Locally, run `sshpod up demo --provider local` from the checkout you want to
mount. Run `cargo test --locked --test workspace_session source::` to verify
remote ref selection and checkout reuse with isolated Git repositories.
