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
