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

Locally, run `sshpod up demo --provider local` from the checkout you want to
mount. Run `cargo test --locked --test workspace_session source::` to verify
remote ref selection and checkout reuse with isolated Git repositories.
