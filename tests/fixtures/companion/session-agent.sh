#!/bin/sh
set -eu
binary=$1
shift
cmp -s "$binary" "$FIXTURE/releases/expected-binary"
case $1 in
    --version) printf 'sshpod-agent fixture\n'; exit ;;
    ssh-stdio) ;;
    status|monitor)
        [ "$SSHPOD_WORKSPACE_FOLDER" = '/work tree' ]
        [ "$SSHPOD_WORKSPACE_ID" = demo ]
        printf '%s\n' "$binary" "$SSHPOD_WORKSPACE_FOLDER" >"$FIXTURE/telemetry-environment"
        printf '%s\0' "$@" >"$FIXTURE/telemetry-argv"
        if [ "$1" = status ]; then [ "$#" -eq 2 ] && [ "$2" = --json ]; fi
        exec cat "$FIXTURE/snapshot.json" ;;
    *) exit 97 ;;
esac
# Match the embedded server's ordering: authorization precedes the banner.
if ! cmp -s "$HOME/.ssh/authorized_keys" "$FIXTURE/login.pub"; then
    printf '%s\n' 'fixture has no authorized_keys' >&2
    exit 98
fi
[ "$SSHPOD_WORKSPACE_FOLDER" = '/work tree' ]
[ "$MODE" = 'hi there' ]
printf '%s\n' "$binary" "$SSHPOD_WORKSPACE_FOLDER" "$SSHPOD" "$SSHPOD_WORKSPACE_ID" "$SSHPOD_WORKSPACE_UID" "$REMOTE_CONTAINERS" >"$FIXTURE/server-environment"
printf 'SSH-2.0-sshpod-agent_fixture\r\n'
if [ "${FIXTURE_ECHO_STDIN:-}" = yes ]; then exec cat; fi
