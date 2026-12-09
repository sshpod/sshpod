# OpenSSH and editor access

Use `sshpod ssh` for a shell in any running workspace. For an OpenSSH client
or an editor with Remote SSH support, the workspace must also have a running
SSH server. Configure the server's login user, authorized keys, and persistent
host keys in your image or project setup. It can listen on container loopback.
The container also needs `socat` or BusyBox `nc` for the stdio relay.

```sh
sshpod up demo --provider vm
sshpod ssh-config demo --provider vm --port 2222 --user developer
```

Place the printed `Host` entry in the OpenSSH configuration used by your client.
Keep `sshpod` on the client's PATH. Then connect using the host entry:

```sh
ssh demo.vm.sshpod
```

Use the alias exactly as printed in the `Host` line. Regenerate entries for
targets with dots or underscores in their names. Use the same alias in your editor. OpenSSH performs authentication and host-key
verification with your regular client settings. The container daemon stays
responsible for those checks, and the project should retain its keys across a
rebuild. This connection requires a running workspace.

Run `cargo test --locked --test workspace_session ssh_config::` to verify entry
generation and the transport's loopback destination with local fixtures.
