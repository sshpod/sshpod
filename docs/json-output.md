# JSON output

Use `--output json` with `list`, `status`, `provider list`, or `doctor`.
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
  `devcontainer`, `git_ref`, `pending_hook`, `setup`, `started_at`,
  `uptime_seconds`, and `health`. For running containers, `started_at` is an
  RFC 3339 timestamp and uptime is an estimate based on the client's clock.
  `health` is Podman's health-check status. The three fields use null for
  stopped or unavailable observations. Setup is `complete`, `pending-hooks`,
  or `interrupted-rebuild`. The Dev Container path, ref, and
  hook can be null. When the SSH host is unreachable, the report still
  includes the saved target details.
- Both workspace commands use `running`, `stopped`, `not-created`,
  `unreachable`, or `error` for state.
- `provider list` returns provider objects with `name`, `type`, `host`,
  `podman`, and `default`. Local providers have a null host.
- `doctor` returns the local executable's `podman_version`. With `--provider`,
  it returns `provider` and `checks`. Each check has `check`, `status`, and
  `detail`. Status is `pass`, `warn`, `skip`, or `fail`. Failed required checks
  produce JSON and a nonzero exit status. Warnings are advisory.

Git URL user information, query strings, and fragments are omitted from
reported sources. Run `cargo test --locked --test workspace_session json::`
to exercise the JSON contract with disposable fixtures.
