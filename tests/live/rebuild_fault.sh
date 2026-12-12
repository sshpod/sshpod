#!/usr/bin/env bash
# Inject faults only into the workspace swap, never image-account probes.
set -euo pipefail
podman=$SSHPOD_WORKFLOW_ROOT/bin/podman
args=("$@")
transaction=0
if [[ $1 == create ]]; then
    for index in "${!args[@]}"; do
        if (( index > 0 )) && [[ ${args[index-1]} == --label && ${args[index]} == sshpod.rebuild=* ]]; then
            transaction=1
            if [[ ${CONCURRENT_CREATE:-} == 1 ]]; then
                args[index]=sshpod.rebuild=competing
            fi
        fi
    done
elif [[ $1 == rm || $1 == start || $1 == rename ]]; then
    # These production invocations target one container. Rename's final
    # argument is its destination name; the preceding argument is its ID.
    target=${args[${#args[@]}-1]}
    if [[ $1 == rename ]]; then target=${args[${#args[@]}-2]}; fi
    # Inspect before removal/rename, while the target still exists. A missing
    # target is left to the actual command to diagnose with its normal status.
    if labels=$("$podman" container inspect --format '{{index .Config.Labels "sshpod.managed"}}|{{index .Config.Labels "sshpod.workspace"}}|{{index .Config.Labels "sshpod.provider"}}' -- "$target") &&
        [[ $labels == "true|$SSHPOD_WORKFLOW_WORKSPACE|fault" ]]; then
        transaction=1
    fi
fi
"$podman" "${args[@]}"
if [[ $transaction == 1 ]]; then
    if [[ $1 == create && ${CONCURRENT_CREATE:-} == 1 ]]; then exit 125; fi
    if [[ $1 == "${INTERRUPT_AFTER:-}" ]]; then kill -KILL "$PPID"; fi
fi
