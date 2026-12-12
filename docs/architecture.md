# sshpod architecture

## Workspace flow

1. The binary in `src/bin/sshpod.rs` runs the action selected by the arguments in
   `src/cli/commands/` and `src/cli/dispatch/`. The action in
   `src/cli/actions/` formats the result and sends progress to stderr.
2. `src/workspace/` selects the provider and source. `source.rs` prepares the
   checkout, and `project.rs` finds and loads the Dev Container configuration.
3. `src/devcontainer/` parses JSONC into a schema-shaped model, validates
   relationships between properties, and normalizes the document. The output
   preserves variable expressions and applies defaults that can be determined
   without a provider.
4. Workspace orchestration resolves variables in context, checks runtime
   compatibility in `runtime.rs`, and prepares a typed creation plan in
   `plan.rs`. `src/podman/` turns that plan into Podman arguments, and
   `src/provider/` runs the command locally or over SSH.

Keep process execution behind the provider transport and construct Podman
arguments in the Podman layer. Dev Container configuration and provider output
are inputs across a trust boundary. Validate settings before planning runtime
actions, pass local arguments individually, and keep remote command quoting in
the SSH executor. Lifecycle strings intentionally use shell semantics.
Lifecycle argument arrays retain their argument boundaries.

## Persistent state and recovery

`src/config/model.rs` defines the YAML schema, including provider bindings and
workspace checkpoints. `src/config/store.rs` resolves the XDG path and owns
atomic replacement. `Store::commit` is the only write path: it takes the
configuration lock, loads the file fresh, applies one patch, validates, and
replaces the file. The patches in `src/config/commit.rs` replace or remove only
the operation's own target, so a writer never saves a stale snapshot.

`src/config/lock.rs` owns the advisory locks. A lifecycle operation holds its
target lock exclusively and its provider lock shared from the first locked read
through its final checkpoint. Provider deletion takes the provider lock
exclusively. Locks are taken in the order target, provider, configuration, and
nothing takes a target or provider lock while holding the configuration lock.
Provider prompts run before any lock; the selection is checked again against a
fresh read once the guards are held.

New target metadata is written in `targetOptions` so older sshpod releases can
read the original workspace bindings. An older release can discard sections it
does not understand when it saves the file. Before using an older release to
finish a legacy sync, back up the configuration. Preserve the newer sections
from that backup when returning to the current release.

Compose teardown discovers resources by the saved Compose project label. It can
remove a partially created stack even if its source is unavailable. The config
retains the project name after deletion so a matching workspace can reattach
the named volumes.

`src/workspace/startup.rs` records the next hook while bringing up a workspace.
If a hook fails or its completion is interrupted, `up` resumes from the saved
checkpoint. `src/workspace/rebuild.rs` journals replacements separately. Before
the replacement is committed, recovery restores the old container. After commit,
recovery finishes removing the verified backup. `status` uses the rebuild
journal first when both kinds of work are pending.

## Tests and documentation

Keep parsing, normalization, planning, and argument construction testable
without a runtime. Put focused unit tests beside the logic and use integration
tests through the CLI for output, persistence, retries, and subprocess
boundaries. For recovery changes, assert both the command outcome and the saved
state or container identity after failure.

Use `just ci` for the default gate and `just test-integration` for workflows
that require a real Podman runtime. Linux CI also runs the disposable OpenSSH
fixture with forwarding. Use `just coverage` to measure the default Rust
suite locally. Add assertions for observable behavior when a risk is untested.

Document externally reachable modules and items with Rustdoc. Module docs
should explain responsibilities, invariants, and trust boundaries. Item docs
should describe defaults, side effects, and failure behavior that callers need
to know. Update the README for changes to user-visible behavior and this guide
when a cross-module flow changes. `just doc-check` checks API documentation
and its intra-doc links.
