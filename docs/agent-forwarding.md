# SSH agent forwarding

Use the [OpenSSH workspace connection](openssh.md) when Git or another tool
inside the workspace needs your SSH agent. Start the local agent and load a
key, then print an entry with forwarding enabled:

```sh
ssh-add ~/.ssh/id_ed25519
sshpod ssh-config demo --provider vm --port 2222 --user developer --forward-agent
ssh demo.vm.sshpod ssh-add -l
```

Put the generated entry before broader matching OpenSSH entries, since OpenSSH
uses the first value it reads for a setting. The generated default is
`ForwardAgent no`. With forwarding enabled, the OpenSSH client and the
container SSH server carry the agent connection for that session. Use it
with workspaces you trust to request agent signatures.

Run `cargo test --locked --test workspace_session ssh_config::` to verify that
the generated entry turns forwarding on only when requested.
