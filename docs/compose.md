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
workspace, provider, and source are brought up again. With `delete --purge`,
Compose uses the same teardown, reports the project containers and networks it
found before the teardown and whether it removed the private Feature image tag,
even when the workspace service was already gone, and reports the checkout and
all volumes as kept.

## Workspace access and permissions

On SELinux-enabled providers, a new Compose binding gives the generated
checkout bind the shared `z` label after validating the source. Companion
services and repository-defined mounts retain their Compose settings. Existing
bindings keep their original checkout bind. Preserve any work in the writable
layer before using `delete` followed by `up` to adopt a new mount.

For rootless UID mapping, configure the workspace service's `user` and
`userns_mode` in Compose. A backend that forwards Podman's namespace mode
can map the provider account to a different numeric container UID and GID:

```yaml
services:
  app:
    user: "1234:2345"
    userns_mode: "keep-id:uid=1234,gid=2345"
```

Choose IDs suitable for the image. Verify the effective mapping and checkout
writes on your provider. Automatic `updateRemoteUserUID` mapping applies to
standalone workspaces. [Podman user namespaces](https://docs.podman.io/en/stable/markdown/podman-run.1.html#userns-mode)

For a trusted Compose project, use `sshpod up --forward-agent` when creating
the workspace service. sshpod binds a private generation to that service
only and verifies the recorded directory before starting a lease. A provider
default can use a mount that already exists, and explicit `--no-forward-agent`
disables the lease. Existing Compose services keep their mounts when `up`
runs. [Agent forwarding](agent-forwarding.md)

`ssh --recover` and `exec --recover` can enter a running Compose service
after a configuration load fails when sshpod recorded its folder and explicit
non-root numeric `remoteUser` or `containerUser` in the client binding at
creation. Recovery requires the same container ID and saved project
fingerprint.

For automatic secret delivery, declare a dedicated tmpfs on the workspace
service and register the client path with `sshpod secret map` while that
service is running. The mapping is tied to the verified container and session
user. [Compose secret mounts](session-secrets.md#prepare-the-workspace)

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

## Features

A Compose workspace can declare `features` when the selected service is backed
by an image. sshpod looks up that service in the merged model of all ordered
files. Any `build` on that service is rejected, even when another file also sets
`image`. Companion services may build normally. A `platform` on the selected
service is not supported with Features in this version.

The base image must be a registry image reference, optionally tagged or pinned
by a SHA-256 digest. Transport prefixes such as `oci:` or `docker-archive:`,
option-like values, control characters, `sha256:` references, and bare
hexadecimal names of any length are rejected, because Podman can resolve such a
name as an image ID prefix; add a tag such as `:latest`. `docker:<tag>`, such
as `docker:27-dind`, names the Docker Hub image `docker`. The selected service's
`pull_policy` controls base acquisition: `never` inspects only and fails if the
image is absent; `always` pulls; `missing` or omission inspects first and pulls
only if absent. Absence is confirmed with `podman image exists`; any other
inspection failure is reported as a failure and never triggers a pull. Other
policies fail before any image operation. Companions keep their policies.

Compose Feature builds require a frozen lockfile, and every locked OCI Feature
must be published with the `dev.containers.metadata` manifest annotation.
sshpod does not resolve the
Feature dependency graph itself and never lets the build follow a mutable tag.
Before any pull, manifest fetch, or build, it reads `devcontainer-lock.json`
(`.devcontainer-lock.json` beside a `.devcontainer.json`) and requires an
entry for every OCI Feature that will be installed, direct and transitive
(`dependsOn`; `installsAfter` only orders). Each entry must be pinned by a
SHA-256 digest: `resolved` names the Feature's repository with `@sha256:` and a
matching `integrity`, and its `dependsOn` list must match the locked manifest.
The repository is compared case-insensitively, because the CLI keys entries by
the id as written but records the repository in lowercase; a different
repository, a tag, or a short digest is rejected.
A missing lockfile, a missing entry, or an entry without a valid digest stops
`up` before Compose starts. Generate the lockfile with the Dev Container CLI
(for example `devcontainer upgrade --workspace-folder .`, which writes it beside
the configuration), review it, commit it, and retry. The Dev Container CLI
version and Podman's buildx alias are checked first, before the lockfile is read
or any manifest is fetched. sshpod then fetches each
locked manifest by digest only, validates option defaults and supplied values,
including dependency options, and builds with `--frozen-lockfile` from a staged
copy of exactly that lockfile; a build that would update the lockfile fails,
and the staged copy is verified again afterwards. Local `./` Features keep
content hashing and need no entry. Tarball URLs and the deprecated GitHub
shorthand are rejected. These rules apply only to Compose workspaces; image
and Dockerfile Feature builds are unchanged. sshpod reads each locked Feature's
options and `dependsOn` from that annotation before building. Some published
Features, including older and example Features, carry no such annotation; a
Compose workspace declaring one fails before any pull or build with an error
naming the Feature. Pin a Feature version published with the annotation
(`devcontainer features info manifest <reference> --output-format json` lists
it under `manifest.annotations`), or use the Feature through an image or
Dockerfile configuration, which does not need it.

The shared Feature builder installs against the inspected base image ID. It
requires the same provider prerequisites as image workspaces. The installation
user is explicit `containerUser`, otherwise the resolved Compose `user` (a
string or numeric UID), otherwise the image default. Compose users are literal
data and are not expanded again. Both installation selectors are passed explicitly,
so inherited image metadata cannot select an account. A `uid:gid` selector passes
only its user part to the installer; the group remains a runtime setting.
`remoteUser` remains an independent session selector, defaulting to the effective
container user for installation. Users and Feature option values containing `$`,
backticks, double quotes, backslashes, or control characters are rejected with
a bounded, escaped field name: the builder cannot preserve them literally at its
shell boundary. Option names that normalize to installer selectors are rejected, as is the
legacy manifest `buildArg` field, which could assign an installer selector.
Local Features are copied from a pinned working directory without following
symlinks, hard links are preserved, and the staged copy is hashed. One provider
process owns the private directory and is the only process that reads or writes
it, from staging through build. Delivering the private configuration and
staging share one deadline. The build itself, including base layers and Feature
downloads, is limited to 900 seconds; a longer build fails. The provider input
stays open during the build. Client EOF, the build deadline, or cancellation
makes the owner send TERM to the builder, which runs in its own session with its
children, wait up to five seconds, send KILL, and remove the directory. The
provider therefore needs `mkfifo` and either `setsid` or Perl with `POSIX::setsid`
(the macOS fallback). sshpod checks these before it hashes the Feature inputs.
If the owner itself dies, a guardian in the builder's session kills that
session. sshpod waits ten seconds
for the owner before it signals a local owner's process group, which also
removes any helper the owner left behind. Feature environment names must be POSIX names, cannot use
builder-reserved names such as `_DEV_CONTAINERS_IMAGE_USER`, `_REMOTE_USER` or
`_CONTAINER_USER`, and values cannot contain newline, carriage return, or NUL.
The built image must keep the base image's process user.

After the build, sshpod validates the built image's `devcontainer.metadata` label:
every installed Feature, direct and transitive, needs a recognizable record;
a missing, unrelated, repeated, or malformed record fails before startup.
Declarations locked to the same resolved digest with equal options share one
installation, which a record for any of them satisfies; a record for each of
them is also accepted. Different inputs require separate records. Verified staged local manifests
accept JSONC comments and trailing commas and are validated before building. Empty inherited records are normalized as in
the builder, and inherited base metadata stays inert. Feature `containerEnv` is
allowed because the builder bakes it into the workspace image as `ENV`; companions
do not receive it. Runtime properties such as `init`, `capAdd`, `securityOpt`,
mounts, lifecycle hooks, and entrypoints cause failure before services start, regardless of approvals. Unknown metadata
property names are redacted. Image inspection is bounded to 256 KiB of output
and one minute, and the container image check to 4 KiB; model capture retains
its 16 MiB per stream and five-minute limits. The stderr of image inspection and
container image checks is read and discarded against its own 1 MiB budget, so an
SSH banner or backend warnings do not compete with the output limit; past that
budget the process is terminated. Lockfile reads and manifest fetches send their
stderr to `/dev/null`.
The missing-image probe discards both streams and has a one-minute deadline.

Only the workspace service override receives the built image and
`pull_policy: never`. The image has a deterministic private local tag, applied
before the builder's temporary tag is removed so the image is never left
unnamed, which `delete` removes (an already absent tag is harmless). Pre-start failures after
tagging remove the tag best effort and report cleanup failures. Replacing a saved
Feature fingerprint removes its previous tag; failed cleanup retains state for a
retry. The creation fingerprint covers ordered Feature declarations
and options, explicit installation order, both user selectors, local Feature
content hashes, and the lockfile digest. The built image ID and tag are
excluded. Feature workspaces use `compose-features-v1`; workspaces without
Features retain their exact `compose-v2` or `compose-v3` fingerprints. Older
releases reject configuration files containing the new fingerprint or recorded
Feature image; delete these workspaces before downgrading.

On restart, sshpod verifies the existing container's image by its verified
container ID and reuses that image without pulling the base or invoking the
builder. A missing private tag is restored from the saved image ID; restoration
failure stops startup. Every Compose start receives the image override, and the
container's image is checked again afterward. A mismatch runs zero container
hooks (`onCreateCommand`, `updateContentCommand`, `postCreateCommand`,
`postStartCommand`, or `postAttachCommand`). `initializeCommand` remains host-side
repository code and runs before model resolution and building, so it can generate
Compose and build inputs. Attach verifies the recorded image and configuration
drift before container hooks. A saved Feature binding remains authoritative even
when the incoming branch no longer declares Features; inconsistent saved bindings
without a valid image ID fail before probing or execution.

Immediately before `up`, sshpod resolves the repository model again and rejects
a changed digest. A later image or build change is caught by the container image
check. Compose still rereads files between model resolution and startup; changes
to users or mounts in that remaining window follow the existing Compose
behavior. Keep repository configuration stable during startup.

The gated live test uses the digest-pinned official `git` Feature (published
with the metadata annotation) and its own CLI-generated lockfile, verifies
`git` only in the workspace service, and checks image identity and tag
restoration across restart. A local `alpine-bash` Feature installed first
provides the bash that the `git` Feature's installer needs on the Alpine base.
A local `check-git` Feature installed last
confirms the OCI Feature is present at build time, receives an option, and
bakes `FEATURE_BAKED_ENV`, which must be present only in the workspace service:

```sh
cargo test --locked --test live_podman compose_oci_feature_is_private_to_the_workspace_and_survives_restart -- --ignored
```

## Limits

Use Compose `volumes` for additional mounts. Custom `container_name`,
`include`, `extends`, and `overrideCommand: true` are
outside this initial support. sshpod checks the resolved Compose model for drift, including values
read from `.env` or service environment files. To apply changes, run `delete`
followed by `up`. Use the same workspace name, provider, and source to retain
the previous project volumes. Workspaces created by development builds that
used the earlier Compose fingerprint can be updated this way as well.

Run `cargo test --locked --test workspace_session compose` for the isolated
local and SSH lifecycle tests. With rootless Podman and a Compose backend,
`cargo test --locked --test live_podman compose -- --ignored` starts a base
file and an override.

Concurrent fallback builds can still share the upstream builder's fixed intermediate
image name. This pre-existing image/Dockerfile Feature limitation is deferred;
Compose does not introduce a separate solution in this change.
