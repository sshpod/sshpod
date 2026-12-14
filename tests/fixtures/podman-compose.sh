#!/bin/sh
set -eu
case " $* " in *' sshpod-user-env-probe '*)
    echo probe >> "$HOME/user-env-probes"
    printf '%s\n' "$@" > "$HOME/user-env-probe-args"
    if [ -f "$HOME/user-env-probe" ]; then exec /bin/sh "$HOME/user-env-probe"; fi
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0 ;;
esac
# The workspace service answers to its ID and to the name Compose gave it.
named() {
    [ "$1" = "$CID" ] || grep -qF "\"container_name\":\"$1\"" "$HOME/compose-override"
}
case "$1 ${2-}" in
    '--version ') echo 'podman version fixture' ;;
    'container exists') test -f "$HOME/compose-state" && named "$3" ;;
    'container inspect')
        test -f "$HOME/compose-state" || exit 125
        case "$4" in *NetworkMode*)
            test "$5" = "$CID"
            agent="$(sed -n 's/.*"source":"\([^"]*\/sshpod-agent\/[^"]*\)".*/\1/p' "$HOME/compose-override")"
            printf '{"SecurityOpt":[],"CapAdd":[],"NetworkMode":"compose_project_default","AgentSources":['
            if [ -n "$agent" ]; then printf '"%s",' "$agent"; fi
            printf 'null]}'
            exit 0 ;;
        esac
        named "$5" || exit 125
        fingerprint="$(sed -n 's/.*"sshpod.fingerprint":"\([^"]*\)".*/\1/p' "$HOME/compose-override")"
        # A service image can supply an otherwise valid identity record.
        test -n "$fingerprint"
        generation="$(sed -n 's/.*"sshpod.agent-generation":"\([^"]*\)".*/\1/p' "$HOME/compose-override")"
        if [ -n "$generation" ]; then generation="$(printf ',"sshpod.agent-generation":"%s"' "$generation")"; fi
        printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.provider":"%s","sshpod.workspace":"%s","sshpod.fingerprint":"%s","sshpod.image-metadata":"v1:%s:planted","sshpod.folder":"/works","com.docker.compose.project":"%s"%s}}}]' \
            "$CID" "$(cat "$HOME/compose-state")" "$TARGET" "${COMPOSE_OWNER:-demo}" "$fingerprint" "$fingerprint" "$(cat "$HOME/compose-project")" "$generation${COMPOSE_LABELS-}"
        ;;
    'ps --all')
        test "$*" = "ps --all --no-trunc --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.ID}}" ||
            test "$*" = "ps --all --no-trunc --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.ID}} --filter status=running"
        if test -f "$HOME/compose-state"; then
            if [ "$*" = "${*%status=running}" ] || [ "$(cat "$HOME/compose-state")" = running ]; then
                echo "$CID"
            fi
        fi
        # A test can leave a stopped sibling service of the project.
        if [ "$*" = "${*%status=running}" ] && test -f "$HOME/compose-sibling"; then
            cat "$HOME/compose-sibling"
        fi
        ;;
    'stop --ignore')
        test "$*" = "stop --ignore -- $CID"
        echo exited > "$HOME/compose-state"
        echo stop >> "$HOME/compose-events"
        ;;
    'rm --force')
        test "$3 $4" = "--ignore --"
        shift 4
        for id do
            if [ "$id" = "$CID" ]; then
                rm "$HOME/compose-state"
                echo down >> "$HOME/compose-events"
            else
                test "$id" = "$(cat "$HOME/compose-sibling")"
                rm "$HOME/compose-sibling"
            fi
        done
        ;;
    'network ls')
        test "$*" = "network ls --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.Name}}"
        if test -f "$HOME/compose-networks"; then cat "$HOME/compose-networks"; fi
        ;;
    'network rm')
        test "$*" = "network rm -- $(cat "$HOME/compose-networks")"
        rm "$HOME/compose-networks"
        ;;
    'compose --project-name')
        test "$#" -ge 6
        # One argument per line, after the working directory.
        printf '%s\n' "$(pwd -P)" "$@" > "$HOME/compose-args"
        project="$3"
        shift 3
        first=
        while [ "${1-}" = --file ] && [ "${2-}" != - ]; do
            first=${first:-$2}
            test -f "$2" || exit 95
            shift 2
        done
        if [ -z "$first" ] || [ "$(dirname -- "$first")" != "$(pwd -P)" ]; then
            printf '%s\n' 'Compose runs in the physical directory of the first file' >&2
            exit 96
        fi
        case "$1" in
            --file)
                mv "$HOME/compose-args" "$HOME/compose-up-args"
                test "$2" = - && test "$3" = up && test "$4" = --detach && test "$5" = --no-recreate
                shift 5
                if test -f "$HOME/compose-project"; then
                    if [ "$project" != "$(cat "$HOME/compose-project")" ]; then
                        printf '%s\n' 'Replacement used a different Compose project namespace' >&2
                        exit 96
                    fi
                fi
                printf '%s' "$project" > "$HOME/compose-project"
                cat > "$HOME/compose-override"
                test "${COMPOSE_FAIL_START:-0}" = 0 || exit 97
                echo running > "$HOME/compose-state"
                printf '%s\n' "$*" >> "$HOME/compose-events"
                ;;
            --profile)
                mv "$HOME/compose-args" "$HOME/compose-config-args"
                test "$*" = '--profile * config --format json'
                # A test can replace the backend's model output and exit status.
                if [ -f "$HOME/compose-model-script" ]; then
                    exec /bin/sh "$HOME/compose-model-script"
                fi
                if [ -f "$HOME/compose-model" ]; then
                    cat "$HOME/compose-model"
                    exit 0
                fi
                # The merged model resolves .env values into the services.
                environment='{}'
                if [ -f .env ]; then environment=$(cat .env); fi
                printf '{"name":"%s","services":{"app":{"image":"alpine","environment":%s},"db":{"image":"alpine"}}}\n' \
                    "$project" "$environment"
                ;;
            *) exit 96 ;;
        esac
        ;;
    'exec '*)
        printf '%s\n' "$@" >> "$HOME/compose-exec-args"
        cd "$HOME/project"
        while [ "$1" != "$CID" ]; do shift; done
        shift
        exec "$@"
        ;;
    *) exit 96 ;;
esac
