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
    'compose --project-name')
        test "$#" -ge 6
        project="$3"
        test "$4" = --file && test "$5" = "$PWD/compose.yaml"
        shift 5
        case "$1" in
            --file)
                test "$2" = - && test "$3" = up && test "$4" = --detach && test "$5" = --no-recreate
                shift 5
                test "$*" = '-- app db'
                if test -f "$HOME/compose-project"; then
                    test "$project" = "$(cat "$HOME/compose-project")"
                fi
                printf '%s' "$project" > "$HOME/compose-project"
                cat > "$HOME/compose-override"
                echo running > "$HOME/compose-state"
                ;;
            --profile)
                test "$2" = '*'
                shift 2
                case "$1" in
                    stop)
                        test "$project" = "$(cat "$HOME/compose-project")"
                        echo exited > "$HOME/compose-state"
                        ;;
                    down)
                        test "$project" = "$(cat "$HOME/compose-project")"
                        test "$*" = 'down --remove-orphans'
                        rm -f "$HOME/compose-state" "$HOME/compose-project"
                        ;;
                    *) exit 96 ;;
                esac
                ;;
            *) exit 96 ;;
        esac
        printf '%s\n' "$*" >> "$HOME/compose-events"
        ;;
    'exec '*)
        cd "$HOME/project"
        while [ "$1" != "$CID" ]; do shift; done
        shift
        exec "$@"
        ;;
    *) exit 96 ;;
esac
