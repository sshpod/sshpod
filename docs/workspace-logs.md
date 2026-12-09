# Workspace provisioning logs

View the latest startup or rebuild attempt for a workspace and provider.

```sh
sshpod up demo --provider vm
sshpod logs demo --provider vm
sshpod ssh demo --provider vm --start
```

The log contains timestamped stages, hook outcomes, and failure summaries for
operations such as checkout, configuration loading, image builds, container
creation, and Compose startup. It includes failed attempts even when the target
was never saved. You can read it while the SSH host is offline or after deleting
the workspace. Specify `--provider` when you need a particular target's log.

sshpod keeps up to 16 KiB of recent entries per target under
`logs/<workspace>/<provider>.log` alongside its configuration. The latest
attempt replaces the previous one. sshpod saves the log when the command returns,
including on failure. Raw subprocess output stays in the live terminal stream.

Run `cargo test --locked --test workspace_session attach_start::` to verify
failed startup logging, offline reads, and setup resumption.
