#!/bin/sh
set -eu
case "$1 $2" in
    'container exists') [ "${FIXTURE_CONTAINER_STATE:-running}" != missing ]; exit ;;
    'container inspect')
        case ${FIXTURE_CONTAINER_STATE:-running} in
            missing) exit 125 ;;
            unreachable) exit 255 ;;
            inspect-error) exit 91 ;;
        esac
        case $4 in
            *SecurityOpt*) printf '{"NetworkMode":"host","AgentSources":[null],"Tmpfs":[]}'; exit ;;
            *NetworkMode*) touch "$FIXTURE/network-probe"; printf '{"NetworkMode":"host"}'; exit ;;
            *NetworkSettings.Ports*) printf '{}'; exit ;;
        esac
        printf '[{"Id":"%s","Image":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"%s"}}}]' "$CID" "$CID" "${FIXTURE_CONTAINER_STATE:-running}" "$FIXTURE_PROVIDER"
        exit ;;
    "exec $CID")
        [ "$3" = uname ] && [ "$4" = -m ] || exit 91
        touch "$FIXTURE/arch-probe"
        printf 'x86_64\n'
        exit ;;
esac
[ "$1" = exec ] || exit 91
shift
interactive=no
if [ "$1" = -i ]; then interactive=yes; shift; fi

if [ "$1" = --user ]; then
    # Staging checks the real user-owned fixture directories and bytes.
    [ "$2" = developer ] && [ "$3" = "$CID" ] || exit 92
    shift 3
    [ "$interactive" = yes ] && [ "$1" = /bin/sh ] && [ "$4" = sshpod-agent-container ] || exit 92
    export XDG_STATE_HOME="$FIXTURE/state" XDG_RUNTIME_DIR="$FIXTURE/runtime" TMPDIR="$FIXTURE/temp"
    # The synthetic release has ELF magic and pinned bytes, but it cannot
    # execute on the test host. Model --version with the fixture server.
    # shellcheck disable=SC2016
    stage=$(printf '%s\n' "$3" | sed 's@^    "\$1" --version @    "$FIXTURE/agent" "$1" --version @')
    shift 3
    exec /bin/sh -c "$stage" "$@"
fi

[ "$1" = --workdir ] && [ "$3" = --user ] && [ "$4" = developer ] || exit 93
workdir=$2
shift 4
# These variables come from the running container. The session's environment
# arguments follow, with the same precedence as a real Podman exec.
export SSHPOD=true SSHPOD_WORKSPACE_ID=demo SSHPOD_WORKSPACE_UID=fixture REMOTE_CONTAINERS=true
while [ "$1" = --env-file ] || [ "$1" = --env ]; do
    case $1 in
        --env-file) while IFS= read -r entry; do export "${entry?}"; done <"$2" ;;
        --env) export "${2?}" ;;
    esac
    shift 2
done
[ "$1" = "$CID" ] || exit 94
shift

case $workdir in
    /)
        case $1 in
            id) [ "$2" = -un ]; printf 'developer\n'; exit ;;
            /bin/sh)
                case $4 in
                    sshpod-ssh-authorize)
                        [ "$interactive" = yes ] || exit 95
                        exec "$@" ;;
                    sshpod-ssh-check-keys) exec "$@" ;;
                    sshpod-agent-cleanup) touch "$FIXTURE/cleanup-ran"; exec "$@" ;;
                esac ;;
        esac
        exit 95 ;;
    '/work tree')
        case $1 in
            /bin/sh)
                [ "$4" = sshpod-agent-cleanup ] || exit 96
                wrapper=$3
                shift 4
                directory=$1 binary=$2
                shift 2 ;;
            */sshpod-agent)
                wrapper=''
                binary=$1
                shift ;;
            *) exit 96 ;;
        esac
        case $1 in
            status) [ "$interactive" = no ] || exit 96 ;;
            ssh-stdio|monitor) [ "$interactive" = yes ] || exit 96 ;;
            *) exit 96 ;;
        esac ;;
esac
if [ -n "${wrapper:-}" ]; then
    exec /bin/sh -c "$wrapper" sshpod-agent-cleanup "$directory" "$FIXTURE/agent" "$binary" "$@"
fi
if [ -n "${binary:-}" ]; then
    exec "$FIXTURE/agent" "$binary" "$@"
fi
exit 96
