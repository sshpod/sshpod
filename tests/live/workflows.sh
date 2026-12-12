#!/usr/bin/env bash
# Called by just test-integration. Each run owns a fresh, empty Podman store.
set -euo pipefail
if ! command -v podman >/dev/null || ! podman --remote=false info >/dev/null; then
    if [[ ${1:-} == --require-podman ]]; then
        echo 'A working local Linux Podman runtime is required.' >&2
        exit 1
    fi
    echo 'SKIP: a working local Linux Podman runtime is required.' >&2
    exit 0
fi
export SSHPOD_WORKFLOW_PODMAN
SSHPOD_WORKFLOW_PODMAN=$(type -P podman)
export SSHPOD_WORKFLOW_ROOT
SSHPOD_WORKFLOW_ROOT=$(mktemp -d)
root=$SSHPOD_WORKFLOW_ROOT
mkdir -p "$root/bin" "$root/home" "$root/run" "$root/tmp"
cat > "$root/bin/podman" <<'PODMAN'
#!/bin/sh
set -eu
root=$SSHPOD_WORKFLOW_ROOT
if [ "${1:-}" = build ]; then
    echo build >> "$root/builds"
fi
exec "$SSHPOD_WORKFLOW_PODMAN" --remote=false --root "$root/storage" \
    --runroot "$root/run" --tmpdir "$root/tmp" "$@"
PODMAN
chmod 700 "$root/bin/podman"
private=$root/bin/podman
cleanup() {
    # Confirm the active store before looking up any resources to remove.
    if [[ $("$private" info --format '{{.Store.GraphRoot}}') != "$root/storage" ]]; then
        echo "Cannot verify disposable storage; retained $root" >&2
        return 1
    fi
    local ids
    ids=$("$private" ps -aq --filter label=sshpod.managed=true) || return 1
    if [[ -n $ids ]]; then
        while read -r id; do
            "$private" rm --force --volumes "$id" >/dev/null || return 1
        done <<< "$ids"
    fi
    # Image layers may contain subordinate UIDs, inaccessible in the host namespace.
    "$SSHPOD_WORKFLOW_PODMAN" --remote=false unshare rm -rf -- "$root"
}
trap 'status=$?; cleanup || exit 1; exit "$status"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
filters=()
if ! command -v devcontainer >/dev/null; then
    echo 'SKIP: Feature installation needs the optional Dev Container CLI on PATH.' >&2
    filters+=(--skip installs_ordered_features --skip applies_runtime_settings_a_local_feature_requests)
fi
cargo test --locked --test devcontainer_workflows -- --ignored --nocapture --test-threads=1 "${filters[@]}"
