# Compose workspaces

Use a Compose file when your project needs a development container and companion
services. On the provider, install Podman and a `podman compose` backend that
accepts a second Compose file on stdin and supports `config --format json`. The live workflow was verified with
Docker Compose 2.26 running against Podman.

Put this in `.devcontainer/devcontainer.json`.

```json
{
  "dockerComposeFile": "../compose.yaml",
  "service": "app",
  "runServices": ["app", "db"],
  "workspaceFolder": "/workspaces/compose-demo"
}
```

Put this in `compose.yaml` at the checkout root. The app keeps running so sshpod
can open a shell. The example database is available to the app as `db`.

```yaml
services:
  app:
    image: docker.io/library/alpine:3.22
    command: ["sleep", "infinity"]
  db:
    image: docker.io/library/postgres:18-alpine
    environment:
      POSTGRES_HOST_AUTH_METHOD: trust
```

From the checkout, run the following with a registered local provider.

```sh
sshpod up compose-demo --provider local
sshpod exec compose-demo --provider local -- pwd
sshpod ssh compose-demo --provider local
sshpod down compose-demo --provider local
sshpod up compose-demo --provider local
sshpod delete compose-demo --provider local
```

The same configuration works on an SSH provider. Commit the example to a Git
repository accessible to the provider and run
`sshpod up git@github.com:example/compose-demo.git --provider vm`.

sshpod adds a checkout bind mount at `workspaceFolder` on the selected service.
Shells, commands, and Dev Container lifecycle hooks run in that service.
`runServices` limits the launch to the listed services plus the workspace service
and their Compose dependencies. Omit it to start the default services and the
workspace service, including when that service declares a profile.
`down` stops the project. `delete` removes its containers and project networks.
Both use the saved project identity, so they work after deleting the Compose
file or checkout. sshpod retains named volumes and reuses them when the same
workspace, provider, and source are brought up again.

The current runtime accepts one Compose file inside the checkout. Use Compose
`volumes` for additional mounts. Custom `container_name`, `include`, `extends`,
Dev Container Features, and `overrideCommand: true` are outside this initial
support. sshpod checks the resolved Compose model for drift, including values
read from `.env` or service environment files. To apply changes, run `delete`
followed by `up`. Use the same workspace name, provider, and source to retain
the previous project volumes. Workspaces created by development builds that
used the earlier Compose fingerprint can be updated this way as well.

Run `cargo test --locked --test workspace_session compose::` for the isolated
local and SSH lifecycle tests.
