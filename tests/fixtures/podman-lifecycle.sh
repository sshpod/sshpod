#!/bin/sh
set -eu
case " $* " in *' sshpod-user-env-probe '*)
    echo probe >> "$HOME/user-env-probes"
    printf '%s\n' "$@" > "$HOME/user-env-probe-args"
    if [ -f "$HOME/user-env-probe" ]; then exec /bin/sh "$HOME/user-env-probe"; fi
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0 ;;
esac
cd "$HOME"
. "$MAPPING_FIXTURE"
case "$1" in
    --version) echo 'podman version fixture' ;;
    container)
        case "$2" in
            exists)
                if [ -n "${CONTAINER_EXISTS_EXIT:-}" ]; then
                    printf 'exists-sentinel\033[2J' >&2
                    exit "$CONTAINER_EXISTS_EXIT"
                fi
                test -f state ;;
            inspect)
                test -f state || exit 125
                if [ "$4" = '{{json .Config.Env}}' ]; then
                    test "$5" = "$CID"
                    exec cat container-env.json
                fi
                if [ "$4" = '{{index .Config.Labels "devcontainer.metadata"}}' ]; then
                    test "$5" = "$CID"
                    exec cat container-image-label
                fi
                case "$4" in *NetworkMode*)
                    test "$5" = "$CID"
                    printf '%s' "${RUNTIME_RESULT:-}"
                    exit 0 ;;
                esac
                # Liveness probes: LIVENESS selects how the entrypoint behaves
                # after start, and a hook may write an exit code to `dead`.
                case "$4" in *ExitCode*)
                    test "$5" = "$CID"
                    if test -f inspect-fails; then
                        touch inspect-failed
                        printf 'probe-sentinel\033[2J' >&2
                        exit 125
                    fi
                    echo probe >> probes
                    probe=$(($(wc -l < probes)))
                    # Podman reports year 1 for a container that never started.
                    started=0001-01-01T00:00:00Z
                    [ ! -f started-at ] || started=$(cat started-at)
                    case "${LIVENESS:-}" in
                        immediate) echo exited > state ;;
                        window) [ "$probe" -lt 2 ] || echo exited > state ;;
                        restart) [ "$probe" -lt 2 ] || started=2026-01-01T00:59:00Z ;;
                        disconnect) printf 'ssh-sentinel\033[2J' >&2; exit 255 ;;
                    esac
                    code=${LIVENESS_EXIT:-0}
                    if test -f dead; then echo exited > state; code=$(cat dead); fi
                    status=$(cat state)
                    running=false
                    [ "$status" != running ] || running=true
                    printf '{"Id":"%s","Status":"%s","Running":%s,"ExitCode":%s,"StartedAt":"%s"}' "$CID" "$status" "$running" "$code" "$started"
                    exit 0 ;;
                esac
                test -z "${INSPECT_HANG:-}" || exec sleep 30
                if [ -n "${OWNERSHIP_EXIT:-}" ]; then
                    printf 'ownership-sentinel\033[2J' >&2
                    exit "$OWNERSHIP_EXIT"
                fi
                if [ -n "${OWNERSHIP_OUTPUT:-}" ]; then
                    printf '%s' "$OWNERSHIP_OUTPUT"
                    exit 0
                fi
                started=
                if test -f started-at && test "${OWNERSHIP_STARTED:-}" != omit; then
                    started=$(printf ',"StartedAt":"%s"' "$(cat started-at)")
                fi
                fp=
                if test -f fingerprint; then fp=$(printf '"sshpod.fingerprint":"%s",' "$(cat fingerprint)"); fi
                record=
                if test -f metadata-record; then record=$(printf '"sshpod.image-metadata":"%s",' "$(cat metadata-record)"); fi
                if test -f mapping-record; then record="$record$(printf '"sshpod.user-mapping":"%s",' "$(cat mapping-record)")"; fi
                printf '[{"Id":"%s","State":{"Status":"%s"%s},"Config":{"Labels":{"sshpod.managed":"true","sshpod.provider":"%s","sshpod.workspace":"demo",%s%s"com.docker.compose.project":"%s"}}}]' "$CID" "$(cat state)" "$started" "$TARGET" "$fp" "$record" "${COMPOSE_LABEL:-}"
                ;;
            *) exit 96 ;;
        esac ;;
    create)
        test ! -f state
        printf '%s\n' "$@" > create-args
        previous=
        for arg do
            if test "$previous" = --env-file; then cat "$arg" > create-env; fi
            previous=$arg
        done
        test -z "${CREATE_EXIT:-}" || exit "$CREATE_EXIT"
        for arg do
            case "$arg" in
                sshpod.fingerprint=*) printf '%s' "${arg#*=}" > fingerprint ;;
                sshpod.image-metadata=*) printf '%s' "${arg#*=}" > metadata-record ;;
                sshpod.user-mapping=*) printf '%s' "${arg#*=}" > mapping-record ;;
            esac
        done
        test -s fingerprint
        if test -f mangle-mapping; then
            printf 'v1:%s:root' "$(cat fingerprint)" > mapping-record
        fi
        echo created > state
        # CREATE_PRINTS models a create whose printed ID is not this container's.
        echo "${CREATE_PRINTS:-$CID}" ;;
    rm)
        test -z "${RM_HANG:-}" || exec sleep 30
        # Without --force Podman refuses a running container with status 2.
        case "$2" in
            --force) test "$3 $4" = "-- $CID" ;;
            --)
                test "$3" = "$CID"
                [ "$(cat state)" != running ] || exit 2 ;;
            *) exit 96 ;;
        esac
        rm -f state ;;
    start|stop)
        test "$2" = "$CID"
        case "$1" in
            start)
                echo start >> starts
                test -z "${START_HANG:-}" || exec sleep 30
                if [ -n "${START_FAIL:-}" ]; then
                    echo 'Error: OCI runtime error: executable file not found in $PATH' >&2
                    exit 125
                fi
                echo running > state
                rm -f probes dead
                printf '2026-01-01T00:00:%02dZ' "$(($(wc -l < starts)))" > started-at
                # The container started, but the client dies before it can say so.
                test -z "${START_SIGNAL:-}" || kill -9 $$
                # The container started, but the SSH connection drops.
                test -z "${START_DISCONNECT:-}" || exit 255 ;;
            stop) echo exited > state ;;
        esac ;;
    logs)
        echo logs >> logs-called
        echo "${SECRET_SENTINEL:-}" ;;
    exec)
        printf '%s\n' "$@" > exec-args
        echo exec >> exec-attempts
        for arg do
            if test "$arg" = nonexistent; then exit 126; fi
        done
        unset FIXTURE_USER
        # The container's own environment: the workspace markers sshpod set
        # when it created the container.
        if test -f create-env; then
            while IFS= read -r line; do
                case "${line%%=*}" in
                    SSHPOD|SSHPOD_WORKSPACE_ID|SSHPOD_WORKSPACE_UID|REMOTE_CONTAINERS) export "$line" ;;
                esac
            done < create-env
        fi
        while [ "$1" != "$CID" ]; do
            case "$1" in
                --env) export "$2"; shift ;;
                --env-file)
                    # Record every line; export those sh can name.
                    while IFS= read -r line; do
                        printf '%s\n' "$line" >> exec-env
                        case "${line%%=*}" in
                            *[!A-Za-z0-9_]*) ;;
                            *) export "$line" ;;
                        esac
                    done < "$2"
                    shift ;;
                --user) export FIXTURE_USER="$2"; shift ;;
            esac
            shift
        done
        shift
        exec "$@" ;;
    image)
        case "$2" in
            inspect)
                printf 'inspect %s\n' "$5" >> image-operations
                test -z "${INSPECT_EXIT:-}" || exit "$INSPECT_EXIT"
                test ! -f image-missing || exit 125
                if test -f inspect-output; then cat inspect-output; exit; fi
                printf '["%s",%s,"%s"]' "${IMAGE_ID:-$CID}" "${IMAGE_LABEL:-null}" "${PROCESS_USER:-}" ;;
            exists) test -z "${EXISTS_SLEEP:-}" || exec sleep "$EXISTS_SLEEP"
                test -z "${EXISTS_EXIT:-}" || exit "$EXISTS_EXIT"
                test ! -f image-missing ;;
            *) exit 96 ;;
        esac ;;
    pull)
        test "$#" = 2
        printf 'pull %s\n' "$2" >> image-operations
        test -z "${PULL_EXIT:-}" || exit "$PULL_EXIT"
        rm image-missing ;;
    build) echo "$IMAGE_ID" ;;
    *) exit 96 ;;
esac
