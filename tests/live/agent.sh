#!/bin/sh
# Opt-in: sh tests/live/agent.sh /absolute/path/to/sshpod [ssh-host-alias]
# The SSH alias must authenticate noninteractively without the disposable key.
set -eu
bin=$1
host=${2:-}
case "$bin" in /*) ;; *) exit 2;; esac
case "$host" in -*|*[!a-zA-Z0-9_@.-]*) exit 2;; esac
root=$(mktemp -d)
provider=local
workspace=agent-test-$(basename "$root" | tr '[:upper:].' '[:lower:]-')
export XDG_CONFIG_HOME=$root/config
mkdir -p "$root/project" "$XDG_CONFIG_HOME/sshpod"
source=$root/project
remote=
cleanup() {
    if [ -e "$XDG_CONFIG_HOME/sshpod/config.yaml" ]; then
        "$bin" delete "$workspace" --provider "$provider" || return 1
    fi
    if [ -n "$remote" ]; then
        ssh -T -- "$host" "rm -f -- '$remote/.devcontainer.json' '$remote/Containerfile' '$remote/hook' && rmdir -- '$remote'" || return 1
    fi
    rm -rf -- "$root"
}
trap cleanup EXIT
cat > "$source/.devcontainer.json" <<'JSON'
{"build":{"dockerfile":"Containerfile"},"postStartCommand":"if test -n \"${SSH_AUTH_SOCK:-}\"; then ssh-add -l > hook; else echo disabled > hook; fi"}
JSON
printf '%s\n' 'FROM docker.io/library/alpine:latest' 'RUN apk add --no-cache openssh-client' > "$source/Containerfile"
if [ -n "$host" ]; then
    provider=remote
    candidate=$(ssh -T -- "$host" 'mktemp -d /tmp/sshpod-test.XXXXXXXXXX')
    case "$candidate" in /tmp/sshpod-test.*) ;; *) exit 1;; esac
    case "${candidate#/tmp/sshpod-test.}" in ''|*[!a-zA-Z0-9]*) exit 1;; esac
    remote=$candidate
    for file in .devcontainer.json Containerfile; do
        ssh -T -- "$host" "cat > '$remote/$file'" < "$source/$file"
    done
    source=$remote
fi
python3 - "$provider" "$host" "$workspace" "$source" > "$XDG_CONFIG_HOME/sshpod/config.yaml" <<'PY'
import json, sys
provider, host, workspace, source = sys.argv[1:]
policy = {"type": "ssh", "host": host} if host else {"type": "local"}
policy["forwardAgent"] = True
json.dump({"providers": {provider: policy}, "workspaces": {workspace: {
    "targets": {provider: {"source": source}}}}}, sys.stdout)
PY
ssh-keygen -q -N '' -t ed25519 -f "$root/key"
ssh-agent sh -eu -c '
    bin=$1; name=$2
    ssh-add "$3" </dev/null
    "$bin" up "$name"
    test "$("$bin" exec "$name" --no-forward-agent -- cat hook)" = disabled
    fingerprint=$(ssh-add -l | cut -d" " -f2)
    "$bin" exec "$name" -- ssh-add -l | grep -F -- "$fingerprint"
    "$bin" exec "$name" --no-forward-agent -- sh -c "ssh-add -l >/dev/null 2>&1; test \$? -eq 2"
    "$bin" down "$name"
    "$bin" up "$name" --forward-agent
    "$bin" exec "$name" --no-forward-agent -- cat hook | grep -F -- "$fingerprint"
    ssh-add -D
    "$bin" exec "$name" -- sh -c "ssh-add -l >/dev/null; test \$? -eq 1"
' sshpod-live-agent "$bin" "$workspace" "$root/key"
