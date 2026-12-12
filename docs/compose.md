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

sshpod names the workspace service container. New workspaces use
`sshpod-<workspace>-<provider>.<hash>`, as described in
[container and checkout names](../README.md#container-and-checkout-names). The
name is part of the Compose drift check, so a workspace created by an earlier
release keeps `sshpod-<workspace>-<provider>`, even when its container must be
created again. If a container that belongs to another workspace or provider
holds that name, `up` stops before running Compose and leaves that container in
place. Remove or rename it, then retry. Project names (`sshpod-` followed by 32
hexadecimal digits) are unchanged.

## Multiple Compose files

`dockerComposeFile` can list several files. A common layout keeps the
application's `compose.yaml` at the checkout root and a small development
override next to the configuration:

```json
{
  "dockerComposeFile": ["../compose.yaml", "compose.dev.yml"],
  "service": "app",
  "workspaceFolder": "/workspaces/compose-demo"
}
```

sshpod resolves each entry relative to the directory that holds
`devcontainer.json` on the selected provider, then passes the files to Compose
in the listed order, followed by its own override, so later files override
earlier ones under the usual Compose merge rules. Compose runs in the directory
of the first file, so relative paths inside every file, such as bind mounts,
`build` contexts, `env_file`, and `.env`, resolve from the first file's
directory, not from the directory of the file that names them.

Every entry must resolve, after following symbolic links, to a regular file
inside the checkout, at most 1 MiB each and 4 MiB in total, and a list may
have at most 16 entries; `sshpod check` reports a longer list, and `up` rejects
it before `initializeCommand` runs. Repeated entries are kept in place and
count toward both limits. An entry containing a control character is
rejected. An empty list is rejected when the configuration is validated,
even though the schema allows it. A later file may be a partial override that
omits `services` or the workspace service. Each file must hold one YAML
document, and Compose tags such as `!reset` and `!override` are accepted,
including a service set to `!reset null`; any other null or empty service
value is rejected. `container_name` is rejected wherever
it appears, even with a null or tagged value. On an SSH provider, sshpod
resolves every entry in one call without opening the files, then reads each
file once; each of these provider calls must finish within 60 seconds.
`service`, `runServices`, and the default services of a profiled workspace
service are selected from the merged model, so a service or profile added by a
later file counts. Errors name the entry, for example
`dockerComposeFile[1] "compose.dev.yml": file does not exist`, and are
reported before any service starts.

The drift check covers every entry. Adding, removing, reordering, repeating, or
editing any listed file blocks `up` for an existing stack, even if Compose
merges the files to the same model. A single file, written as a string or as a
one-entry list, keeps the fingerprint earlier releases recorded, including the
services those releases read from the file itself. A workspace
with several files records a new fingerprint version that earlier sshpod
releases do not understand: they reject the whole configuration file, including
unrelated workspaces. Delete such workspaces with this release before
downgrading.

sshpod checks the listed files when it plans the workspace, and Compose reads
them again when it starts the services. A file changed in between is used as
changed. Compose files are repository configuration that sshpod does not
confine, as with a single file.

## Limits

Use Compose `volumes` for additional mounts. Custom `container_name`,
`include`, `extends`, Dev Container Features, and `overrideCommand: true` are
outside this initial support. sshpod checks the resolved Compose model for drift, including values
read from `.env` or service environment files. To apply changes, run `delete`
followed by `up`. Use the same workspace name, provider, and source to retain
the previous project volumes. Workspaces created by development builds that
used the earlier Compose fingerprint can be updated this way as well.

Run `cargo test --locked --test workspace_session compose` for the isolated
local and SSH lifecycle tests. With rootless Podman and a Compose backend,
`cargo test --locked --test live_podman compose -- --ignored` starts a base
file and an override.
