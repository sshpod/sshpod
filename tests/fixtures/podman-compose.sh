#!/bin/sh
set -eu
case "$1 ${2-}" in
    '--version ') echo 'podman version fixture' ;;
    'container exists') test -f "$HOME/compose-state" ;;
    'container inspect')
        test -f "$HOME/compose-state" || exit 125
        fingerprint="$(sed -n 's/.*"sshpod.fingerprint":"\([^"]*\)".*/\1/p' "$HOME/compose-override")"
        printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.provider":"%s","sshpod.workspace":"demo","sshpod.fingerprint":"%s","sshpod.folder":"/works","com.docker.compose.project":"%s"}}}]' \
            "$CID" "$(cat "$HOME/compose-state")" "$TARGET" "$fingerprint" "$(cat "$HOME/compose-project")"
        ;;
    'ps --all')
        test "$*" = "ps --all --no-trunc --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.ID}}" ||
            test "$*" = "ps --all --no-trunc --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.ID}} --filter status=running"
        if test -f "$HOME/compose-state"; then
            if [ "$*" = "${*%status=running}" ] || [ "$(cat "$HOME/compose-state")" = running ]; then
                echo "$CID"
            fi
        fi
        ;;
    'stop --ignore')
        test "$*" = "stop --ignore -- $CID"
        echo exited > "$HOME/compose-state"
        echo stop >> "$HOME/compose-events"
        ;;
    'rm --force')
        test "$*" = "rm --force --ignore -- $CID"
        rm "$HOME/compose-state"
        echo down >> "$HOME/compose-events"
        ;;
    'network ls')
        test "$*" = "network ls --filter label=com.docker.compose.project=$(cat "$HOME/compose-project") --format {{.Name}}"
        ;;
    'compose --project-name')
        test "$#" -ge 6
        project="$3"
        if [ "$4" != --file ] || [ "$5" != "$(pwd -P)/compose.yaml" ]; then
            printf '%s\n' 'Compose file argument must use the physical working directory' >&2
            exit 96
        fi
        shift 5
        case "$1" in
            --file)
                test "$2" = - && test "$3" = up && test "$4" = --detach && test "$5" = --no-recreate
                shift 5
                test "$*" = '-- app db'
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
                test "$*" = '--profile * config --format json'
                if [ -f .env ]; then
                    cat .env
                else
                    echo '{}'
                fi
                ;;
            *) exit 96 ;;
        esac
        ;;
    'exec '*)
        cd "$HOME/project"
        while [ "$1" != "$CID" ]; do shift; done
        shift
        exec "$@"
        ;;
    *) exit 96 ;;
esac
