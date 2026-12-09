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
For SSH providers it also checks authentication, Git, and utilities used for
remote checkouts. It uses an existing trusted host key and non-interactive
authentication. The report includes each check and returns a nonzero exit
status if a required check fails. Unavailable prerequisites and optional tools
such as the Dev Container CLI appear as skipped. Plain `doctor` retains the
local Podman version check.

On an SSH provider, when `loginctl` reports the non-root account's lingering
setting, the report includes **Login lingering**. A disabled setting produces
an advisory because host logout policy can stop rootless Podman.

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

Run `cargo test --locked --test workspace_session preflight::` to test both
reports and offline workspace status.
