#!/bin/sh
set -eu
case " $* " in *' sshpod-user-env-probe '*)
    echo probe >> "$HOME/user-env-probes"
    printf '%s\n' "$@" > "$HOME/user-env-probe-args"
    if [ -f "$HOME/user-env-probe" ]; then exec /bin/sh "$HOME/user-env-probe"; fi
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0 ;;
esac
cd "${RUNTIME_HOME:-$HOME}"
. "$MAPPING_FIXTURE"
mkdir -p containers
lookup() {
    for container in containers/*; do
        [ -d "$container" ] || continue
        if [ "${container##*/}" = "$1" ] || [ "$(cat "$container/name")" = "$1" ]; then
            return 0
        fi
    done
    return 1
}
# A container's `fate` file names a point and what happens to the container
# there: an exit code makes it exit, `restart` starts a new instance, `start`
# starts it, `rename` moves it off its name, and `disconnect` drops the
# connection of the probe that reaches the point. Points: `start` (right after
# it starts), `renamed` (once it takes another name), `probe` (its next
# liveness probe), `any-probe` (the next liveness probe of any container),
# `backup` (when the rebuild backup is inspected), and `rm` (when any
# container is removed).
befall() {
    [ -f "$1/fate" ] || return 0
    read -r point outcome < "$1/fate"
    [ "$point" = "$2" ] || return 0
    rm "$1/fate"
    case "$outcome" in
        restart) echo 2026-01-01T00:59:00Z > "$1/started-at" ;;
        start)
            echo start >> "$1/starts"
            echo running > "$1/state"
            echo 2026-01-01T00:58:00Z > "$1/started-at" ;;
        rename) echo renamed-away > "$1/name" ;;
        disconnect) exit 255 ;;
        *) echo exited > "$1/state"; echo "$outcome" > "$1/exit-code" ;;
    esac
}
befall_all() {
    for other in containers/*; do
        [ ! -d "$other" ] || befall "$other" "$1"
    done
}
case "$1" in
    --version) echo 'podman version fixture' ;;
    image) test "$2" = inspect
        printf 'inspect %s\n' "$5" >> image-operations
        printf '["%s",%s,"%s"]' "$CID" "${IMAGE_LABEL:-null}" "${PROCESS_USER:-}" ;;
    container)
        case "$2" in
            exists) lookup "$3" ;;
            inspect)
                lookup "$5" || exit 125
                if [ "$4" = '{{index .Config.Labels "devcontainer.metadata"}}' ]; then
                    exec cat container-image-label
                fi
                # Creation-time bindings follow the container's own create arguments.
                case "$4" in *PortBindings*)
                    if grep -qx -- --publish "$container/create-args"; then
                        printf '{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}]}'
                    else
                        printf '{}'
                    fi
                    exit 0 ;;
                esac
                # Relays need an observed network; other tests leave it unavailable.
                case "$4" in *NetworkMode*)
                    if [ -n "${NETWORK_MODE:-}" ]; then
                        printf '{"NetworkMode":"%s"}' "$NETWORK_MODE"
                        exit 0
                    fi ;;
                esac
                started=
                [ ! -f "$container/started-at" ] || started=$(cat "$container/started-at")
                case "$4" in *ExitCode*)
                    echo probe >> "$container/probes"
                    befall_all any-probe
                    befall "$container" probe
                    # A planted probe result replaces the computed one.
                    if [ -f "$container/probe-output" ]; then
                        cat "$container/probe-output"
                        exit 0
                    fi
                    started=
                    [ ! -f "$container/started-at" ] || started=$(cat "$container/started-at")
                    code=0
                    [ ! -f "$container/exit-code" ] || code=$(cat "$container/exit-code")
                    status=$(cat "$container/state")
                    running=false
                    [ "$status" != running ] || running=true
                    printf '{"Id":"%s","Status":"%s","Running":%s,"ExitCode":%s,"StartedAt":"%s"}' \
                        "${container##*/}" "$status" "$running" "$code" "$started"
                    exit 0 ;;
                esac
                test -z "${INSPECT_HANG:-}" || exec sleep 30
                case "$4" in *AgentSources*)
                    printf '{"AgentSources":['
                    if [ -f "$container/source" ]; then printf '"%s",' "$(cat "$container/source")"; fi
                    printf 'null]}'
                    exit 0;;
                esac
                # Podman projects only the labels the requested template names.
                generation_label=
                case "$4" in *'"sshpod.agent-generation"'*)
                    if [ -f "$container/generation" ]; then
                        generation_label=$(printf ',"sshpod.agent-generation":"%s"' "$(cat "$container/generation")")
                    fi ;;
                esac
                case "$5" in sshpod-previous-*) befall_all backup ;; esac
                [ -z "$started" ] || started=$(printf ',"StartedAt":"%s"' "$started")
                # Containers from before fingerprints carry no such label.
                fingerprint=
                [ ! -f "$container/fingerprint" ] ||
                    fingerprint=$(printf '"sshpod.fingerprint":"%s",' "$(cat "$container/fingerprint")")
                case "$4" in *'"sshpod.creation-details"'*)
                    if [ -s "$container/creation-details" ]; then
                        detail=$(sed 's/\\/\\\\/g;s/"/\\"/g' "$container/creation-details")
                        fingerprint=$fingerprint$(printf '"sshpod.creation-details":"%s",' "$detail")
                    fi ;;
                esac
                identity=
                [ ! -f "$container/subdir-identity" ] ||
                    identity=$(printf '"sshpod.subdir-identity":"%s",' "$(sed 's/\\/\\\\/g;s/"/\\"/g' "$container/subdir-identity")")
                # Legacy containers may lack the Feature runtime record.
                [ ! -f "$container/feature-runtime" ] ||
                    fingerprint=$fingerprint$(printf '"sshpod.feature-runtime":"%s",' "$(cat "$container/feature-runtime")")
                # Containers record their owner labels; planted ones may omit them.
                owner=demo
                [ ! -f "$container/workspace" ] || owner=$(cat "$container/workspace")
                provider=$TARGET
                [ ! -f "$container/provider" ] || provider=$(cat "$container/provider")
                printf '[{"Id":"%s","State":{"Status":"%s"%s},"Config":{"Labels":{"sshpod.managed":"true","sshpod.provider":"%s","sshpod.workspace":"%s",%s"sshpod.image-metadata":"%s","sshpod.user-mapping":"%s","sshpod.rebuild":"%s"%s}}}]' \
                    "${container##*/}" "$(cat "$container/state")" "$started" "$provider" "$owner" \
                    "$fingerprint$identity" "$(cat "$container/metadata-record")" "$(cat "$container/mapping-record")" "$(cat "$container/token")" "$generation_label"
                ;;
            *) exit 96 ;;
        esac ;;
    create)
        lookup "$3" && exit 96
        name=$3
        count=0
        [ ! -f sequence ] || count=$(cat sequence)
        count=$((count + 1))
        printf '%s\n' "$count" > sequence
        id=$(printf '%064x' "$count")
        container=containers/$id
        mkdir "$container"
        printf '%s\n' "$name" > "$container/name"
        printf '%s\n' "$@" > "$container/create-args"
        printf '%s\n' "$@" > create-args
        : > "$container/token"
        # Podman inherits image labels unless creation explicitly overrides them.
        if [ -f image-feature-runtime ]; then
            cp image-feature-runtime "$container/feature-runtime"
        fi
        if [ -f image-agent-generation ]; then
            cp image-agent-generation "$container/generation"
        fi
        env_file=
        for arg do
            if [ -n "$env_file" ]; then
                grep -E '^(SSHPOD|SSHPOD_WORKSPACE_ID|SSHPOD_WORKSPACE_UID|REMOTE_CONTAINERS)=' \
                    "$arg" > "$container/markers" || true
                env_file=
            fi
            case "$arg" in
                --env-file) env_file=1 ;;
                sshpod.subdir-identity=*) printf '%s' "${arg#*=}" > "$container/subdir-identity" ;;
                sshpod.fingerprint=*) printf '%s' "${arg#*=}" > "$container/fingerprint" ;;
                sshpod.creation-details=*) printf '%s' "${arg#*=}" > "$container/creation-details" ;;
                sshpod.image-metadata=*) printf '%s' "${arg#*=}" > "$container/metadata-record" ;;
                sshpod.user-mapping=*) printf '%s' "${arg#*=}" > "$container/mapping-record" ;;
                sshpod.rebuild=*) printf '%s' "${arg#*=}" > "$container/token" ;;
                sshpod.feature-runtime=*) printf '%s' "${arg#*=}" > "$container/feature-runtime" ;;
                sshpod.workspace=*) printf '%s' "${arg#*=}" > "$container/workspace" ;;
                sshpod.provider=*) printf '%s' "${arg#*=}" > "$container/provider" ;;
                sshpod.agent-generation=*) printf '%s' "${arg#*=}" > "$container/generation" ;;
                type=bind,source=*,target=/run/sshpod-agent|type=bind,source=*,target=/run/sshpod-agent,*)
                    src=${arg#type=bind,source=}; printf %s "${src%%,*}" > "$container/source" ;;
            esac
        done
        echo created > "$container/state"
        if [ "$count" -gt 1 ] && [ -n "${CANDIDATE_FATE:-}" ]; then
            printf '%s\n' "$CANDIDATE_FATE" > "$container/fate"
        fi
        # A replacement whose published host port is already taken.
        if [ "$count" -gt 1 ] && [ -n "${CANDIDATE_START_FAIL:-}" ]; then
            : > "$container/fail-start"
        fi
        # CREATE_PRINTS models a create whose printed ID names another container.
        printf '%s\n' "${CREATE_PRINTS:-$id}" ;;
    start|stop)
        lookup "$2"
        case "$1" in
            start)
                if [ -f "$container/fail-start" ]; then
                    echo 'Error: rootlessport listen tcp 127.0.0.1:8080: bind: address already in use' >&2
                    exit 125
                fi
                echo start >> "$container/starts"
                echo running > "$container/state"
                rm -f "$container/exit-code"
                printf '2026-01-01T00:00:%02dZ\n' "$(($(wc -l < "$container/starts")))" > "$container/started-at"
                befall "$container" start ;;
            stop)
                [ ! -f fail-stop ] || exit 1
                echo exited > "$container/state" ;;
        esac ;;
    rename)
        [ "$2" = -- ]
        [ ! -f fail-rename ] || exit 1
        lookup "$3"
        printf '%s\n' "$4" > "$container/name"
        befall "$container" renamed ;;
    rm)
        # Without --force Podman refuses a running container with status 2.
        force=
        if [ "$2" = --force ]; then force=1; shift; fi
        [ "$2" = -- ]
        # The file holds the diagnostic the failed removal prints.
        if [ -f fail-rm ]; then cat fail-rm >&2; exit 1; fi
        lookup "$3"
        [ -n "$force" ] || [ "$(cat "$container/state")" != running ] || exit 2
        rm -r -- "$container"
        befall_all rm ;;
    exec)
        printf '%s\n' "$@" > exec-args
        shift
        while ! lookup "$1"; do
            case "$1" in
                --env) export "$2"; shift ;;
                --env-file)
                    while IFS= read -r line; do
                        case "${line%%=*}" in
                            *[!A-Za-z0-9_]*) ;;
                            *) export "$line" ;;
                        esac
                    done < "$2"
                    shift ;;
            esac
            shift
        done
        if [ -f "$container/markers" ]; then
            while IFS= read -r line; do export "$line"; done < "$container/markers"
        fi
        shift
        exec "$@" ;;
    *) exit 96 ;;
esac
