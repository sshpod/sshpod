# Releasing sshpod

A release travels from `sandbox` through `develop` to `main` as one signed
commit. It publishes Linux and macOS archives for x86-64 and Arm64, Linux DEB
and RPM packages for both architectures, and the sshpod crate.

## Prepare the candidate

Install Bash, Git, Just, jq, Cargo Edit, and the GitHub CLI. Configure a Git
signing key recognized by GitHub and authenticate `gh` for the repository.
The fetch and push URLs for `origin` must both identify the same GitHub.com
repository.

1. Bring `sandbox` up to date with `develop` and `main`. When keeping a
   `CHANGELOG.md`, add release notes under its first `## Unreleased` heading
   (without brackets). Commit the changes, push them to `sandbox`, and wait
   for **CI OK**.
2. From the clean `sandbox` checkout, run the appropriate bump and push its
   full SHA. Use `just bump-minor` or `just bump-major` for those releases.

   ```sh
   just bump && candidate=$(git rev-parse HEAD) && git push origin "$candidate:refs/heads/sandbox"
   ```

   The recipe runs `just test`, updates the version, lockfile and any tracked
   changelog in a temporary worktree, and runs `just ci` on the result. It dates
   the pending changelog section in UTC. It signs the bump and fast-forwards
   the local branch only after those checks pass. Each release must be the
   next patch, minor, or major above the highest stable tag. An empty changelog
   section receives a dependency-update entry.
3. Wait for **CI OK** on the new `sandbox` SHA. Fast-forward `develop` using
   that same SHA.

   ```sh
   git push origin "$candidate:refs/heads/develop"
   ```

   Use the same full SHA when resuming in another shell. A rebase or squash
   creates a new SHA that needs its own CI.

4. Wait for **CI OK** on the `develop` push and run `just release`. The recipe
   captures the remote `develop` SHA, verifies its gate, and checks for a
   Release run for that SHA. It reuses a successful run, follows an active
   run, or retries the failed jobs of an existing run once. It dispatches a
   new run when there is no applicable run or version tag. After success it
   verifies CI again and fast-forwards `main` to that SHA. Coverage runs
   independently.

## Publication and recovery

The workflow resolves one Rust toolchain for the run, builds the four
archives, checks the Linux packages, and packages the crate. It checks the
complete asset list, produces `SHA256SUMS`, and attests the artifacts. It uses
the dated changelog entry for the release notes when `CHANGELOG.md` exists,
and stops if that entry is missing. Without the file, it uses commit subjects
since the previous version, excluding version bump commits. Before publishing
the draft, it verifies the uploaded digests, version sequence and any existing
registry checksum. Publication creates the tag. The workflow then verifies the
public tag and downloads, and publishes or verifies the crate on crates.io.

- If the gate refuses a candidate, inspect the CI run for its exact SHA and
  branch. Push any source fix through `sandbox` and qualify the new SHA on
  both branches. An untagged version can be reused if still eligible.
- For a transient publication failure or a publishing settings fix, resolve
  the cause and run `just release` again. It retries the original run's failed
  jobs once and waits for the new attempt. A retry can rebuild its own draft
  or finish a partially published version. For a tagged version, it uses the
  publishing run recorded in the release notes. If that run cannot be matched
  to the same commit, inspect the original run in GitHub. Before removing an
  abandoned draft, verify that it is unpublished and its owning run has
  stopped. A tagged version needs a fresh bump for any source fix.
- If the local watcher or the push to `main` was interrupted, rerun
  `just release` with the same remote `develop` tip. It follows an active
  run, reuses a successful run, or retries failed jobs once. Listing and
  dispatch are separate requests, so overlapping calls can dispatch two runs
  before GitHub lists the first. The workflow runs them in sequence, and the
  guard refuses a version an earlier run already tagged. To finish by hand,
  verify that the Release run succeeded, its SHA matches the published tag,
  and `develop`'s **CI OK** passed for that SHA. Then run
  `git push origin <released-sha>:refs/heads/main`.
- If CI fails after `main` advances, the GitHub release and crates.io package
  remain published. Rerun failed jobs for a transient failure; ship source
  fixes in the next version.

The changelog is optional. The bump includes `CHANGELOG.md` only when it is
tracked in the commit being bumped; without it, only the manifest and lockfile
are committed. To start keeping one, track the file with `## Unreleased` as
its first section when there are pending changes. The existing bump hook and
release workflow then date and extract the same entries. Release tests reject
a bracketed `## [Unreleased]` heading because the helper would leave those
entries out of the new version's notes.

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
