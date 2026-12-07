# Releasing sshpod

A release travels from `sandbox` through `develop` to `main` as one signed
commit. It publishes Linux and macOS archives for x86-64 and Arm64, Linux DEB
and RPM packages for both architectures, and the sshpod crate.

## Prepare the candidate

Install Bash, Git, Just, jq, Cargo Edit, and the GitHub CLI. Configure a Git
signing key recognized by GitHub and authenticate `gh` for the repository.
The fetch and push URLs for `origin` must both identify the same GitHub.com
repository.

1. Bring `sandbox` up to date with `develop` and `main`. Add release notes
   under the first `## Unreleased` heading in `CHANGELOG.md`. Commit the
   changes, push them to `sandbox`, and wait for **CI OK**.
2. From the clean `sandbox` checkout, run the appropriate bump and push its
   full SHA. Use `just bump-minor` or `just bump-major` for those releases.

   ```sh
   just bump && candidate=$(git rev-parse HEAD) && git push origin "$candidate:refs/heads/sandbox"
   ```

   The recipe runs `just test`, updates the version, lockfile and dated
   changelog in a temporary worktree, and tests the result. It signs the bump
   and fast-forwards the local branch only after those checks pass. Each
   release must be the next patch, minor, or major above the highest stable
   tag. An empty changelog section receives a dependency-update entry.
3. Wait for **CI OK** on the new `sandbox` SHA. Fast-forward `develop` using
   that same SHA.

   ```sh
   git push origin "$candidate:refs/heads/develop"
   ```

4. Wait for **CI OK** on the `develop` push and run `just release`. The recipe
   captures the remote `develop` SHA, verifies its gate, dispatches the
   Release workflow for that SHA, and follows its run. After success it
   verifies CI again and fast-forwards `main`. Coverage runs independently.

## Publication and recovery

The workflow resolves one Rust toolchain for the run, builds the four
archives, checks the Linux packages, and packages the crate. It checks the
complete asset list, produces `SHA256SUMS`, and attests the artifacts. It uses
the dated changelog entry for the release notes. Before publishing the draft,
it verifies the uploaded digests, version sequence and any existing registry
checksum. Publication creates the tag. The workflow then verifies the public
tag and downloads, and publishes or verifies the crate on crates.io.

- If the gate refuses a candidate, inspect the CI run for its exact SHA and
  branch. Push any source fix through `sandbox` and qualify the new SHA on
  both branches. An untagged version can be reused if still eligible.
- For a transient publication failure, rerun the failed jobs of the original
  Release run. A retry can rebuild its own draft or finish a partially
  published version. Inspect an abandoned draft and its owning run before
  removing it. A tagged version needs a fresh bump for any source fix.
- If the local watcher or the push to `main` was interrupted, rerun
  `just release` with the same remote `develop` tip. It follows an active
  run, reuses a successful run, or identifies the failed run for a version
  already tagged.

To verify a downloaded asset, put it beside the release's `SHA256SUMS` and run

```sh
asset=path/to/downloaded-file
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify "$asset" --repo sshpod/sshpod \
  --signer-workflow sshpod/sshpod/.github/workflows/release.yml
```


## First-time setup

- Use `main` as the default branch. Bootstrap this workflow by fast-forwarding
  `main` to the first green `develop` commit containing it before dispatching
  the first release.
- Require signed commits and linear history on `develop` and `main`. Protect
  both against deletion and force pushes, require **CI OK** on `main`, and
  allow the release operator to fast-forward both branches.
- Protect stable tags against changes and deletion, permit the workflow to
  create them, and enable immutable releases where available. Use read-only
  Actions defaults and allow release jobs to attest and publish from `develop`.
- Configure crates.io Trusted Publishing for `sshpod/sshpod` and
  `release.yml`. The publish job exchanges its GitHub identity for a
  short-lived registry token. For a new crate, complete the registry's first
  publication setup before relying on this job.
