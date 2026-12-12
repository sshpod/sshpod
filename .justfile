default:
    @just --list

import '.justfiles/release.just'

export RELEASE_BUMP_BRANCH := "sandbox"
# Date the changelog only when it is tracked in the candidate commit.
export RELEASE_BUMP_FILES := `git ls-tree --name-only HEAD -- CHANGELOG.md 2>/dev/null || true`

_release-bump-metadata version:
    @bash .github/scripts/changelog.sh release {{quote(version)}}

# Publish the tested develop commit and fast-forward main
release:
    @bash .github/scripts/release-develop.sh

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

check:
    cargo check --locked

unit-test:
    cargo test --locked
    python3 -B -m unittest discover -s tests/live -p test_containers.py

clippy:
    cargo clippy --locked --all-targets --all-features

doc-check:
    RUSTDOCFLAGS="-D missing-docs -D rustdoc::broken_intra_doc_links" cargo doc --locked --no-deps

coverage:
    cargo llvm-cov --locked --all-features --summary-only

release-tests:
    bash .github/tests/test-release-bump.sh
    bash .github/tests/test-release-develop.sh

test: fmt-check check unit-test clippy doc-check release-tests

# Opt-in network check: fail when the vendored upstream base schema has changed.
devcontainer-schema-check:
    #!/usr/bin/env bash
    set -euo pipefail
    schema_tmp="$(mktemp)"
    trap 'rm -f -- "$schema_tmp"' EXIT
    curl -fsSL https://raw.githubusercontent.com/devcontainers/spec/main/schemas/devContainer.base.schema.json -o "$schema_tmp"
    if ! cmp -s tests/fixtures/devContainer.base.schema.json "$schema_tmp"; then
        echo "The upstream Dev Container base schema changed; review and update the parser, conformance cases, pinned schema, source metadata, and hash." >&2
        exit 1
    fi
    echo "Vendored Dev Container base schema matches upstream main."

deny:
    cargo deny --all-features check

ci: test deny

# Live, network-dependent Linux suite using pinned official images and disposable storage.
test-integration:
    bash tests/live/workflows.sh
