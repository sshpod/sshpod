# Lifecycle progress

`up`, `rebuild`, `down`, and `delete` report lifecycle stages and elapsed time
on stderr. Each sshpod progress line starts with an ISO 8601 UTC timestamp.
Interactive terminals color the level label. Set `NO_COLOR=1` for plain labels.

```sh
SSHPOD_LOG_LEVEL=debug sshpod up demo --provider local
SSHPOD_LOG_LEVEL=warn sshpod down demo --provider local
sshpod up demo --provider local >result.txt 2>progress.log
```

The threshold shows messages at or above the chosen severity. sshpod defaults
to `info`. Git, Podman, and lifecycle command output streams to stderr during
the operation. If a string mount uses a variable and resolves to withheld
options or ambiguous fields, `up` and `rebuild` withhold raw Podman create
diagnostics. See
[creation errors](preflight.md#mount-errors-during-creation).

| Setting | Number |
| --- | --- |
| `emerg` | 0 |
| `alert` | 1 |
| `crit` | 2 |
| `error` | 3 |
| `warn` | 4 |
| `notice` | 5 |
| `info` | 6 |
| `debug` | 7 |

The green `done` label marks successful completion at notice severity.
Run `cargo test --locked --test workspace_session filters_progress` to verify
the threshold and captured output.
