# Dev Container parser fixtures

The offline conformance oracle is
[`../devContainer.base.schema.json`](../devContainer.base.schema.json), copied
verbatim from `devcontainers/spec` commit
`c95ffeed1d059abfe9ffbe79762dc2fa4e7c2421`. Its immutable URL, SHA-256, and
license are recorded in
[`../devContainer.base.schema.source`](../devContainer.base.schema.source).

`tests/devcontainer_conformance.rs` compiles that schema as JSON Schema draft
2019-09 and compares its result with sshpod for:

- every schema-valid fixture and every semantic-invalid fixture;
- every container-source representation;
- scalar/array/object unions;
- lifecycle command representations and enum values;
- port boundaries and attributes;
- mount representations;
- host requirement boundaries;
- known-property type failures and closed objects.

The suite separately asserts two deliberate compatibility exceptions instead of
hiding them:

1. Unknown top-level fields are accepted, preserved, and warned about, as
   required for sshpod's forward-compatibility policy.
2. Common metadata without a source is accepted for existing-container flows.
   The reference CLI permits this (`image` is optional for an existing
   container), while the base schema's intended metadata-only branch is rejected
   by a strict draft 2019-09 validator because it combines `$ref` with sibling
   `additionalProperties: false`.

Reference behavior was inspected at Dev Container CLI commit
`5dc7533314b5ba7ec3875c30143dfe1aec644870`, particularly
`src/spec-configuration/configuration.ts` and
`src/spec-common/injectHeadless.ts`. The CLI is not executed in ordinary tests:
it has no stable, side-effect-free schema-validation command, and container-based
differential tests would make this parser suite depend on Docker/Podman, Node, and
the network.

Run `just devcontainer-schema-check` to compare the pinned schema with upstream
`main`. If it changes, review the diff first, then update the model, validation,
normalization, cases, pinned file, commit metadata, and SHA-256 together.

## sshpod extension

Separate from the reference-compatibility exceptions above, sshpod accepts
lowercase boolean `readonly` on bind mount objects. `true` becomes the typed
read-only flag; `false` and omission remain writable. Volume objects reject
both boolean values. No other object options are added.

`mounts-readonly-true` and `mounts-readonly-false` are valid sshpod extension
fixtures, excluded from the schema-valid fixture list.
`documented_sshpod_extension_divergences_are_deliberate_and_tested` reads these
files and asserts upstream schema rejection, sshpod acceptance, and no warning.
The normalization tests assert typed flags, preserved variable expressions,
and unchanged string mounts. The existing `mounts` fixture covers omission.

The invalid `mount-readonly-nonboolean.jsonc`,
`mount-readonly-volume-true.jsonc`, and `mount-readonly-volume-false.jsonc`
fixtures are rejected by both validators. Further negative cases cover every
non-boolean value kind, case variants, unknown keys, and error paths.
The pinned schema and its `.source` hash record remain unchanged; the
divergence is explicit rather than hidden in a modified schema.
