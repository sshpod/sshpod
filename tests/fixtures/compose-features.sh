#!/bin/sh
set -eu
BASE=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
BUILT=cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
case "$1 ${2-}" in
    'buildx version') echo buildx ;;
    'pull --')
        test "$#" = 3
        printf 'pull\n' >> "$HOME/feature-events"
        test ! -f "$HOME/fail-pull" || exit 125
        touch "$HOME/base-present"
        ;;
    'image inspect')
        echo inspect >> "$HOME/feature-events"
        for reference do :; done
        case "$reference" in
            localhost/sshpod-feature-*|localhost/sshpod-compose-*)
                test -f "$HOME/feature-present" || exit 125
                grep -qFx "$reference" "$HOME/feature-tags" || exit 125
                cat "$HOME/feature-inspection" ;;
            *)
                test "$5" = --
                test -f "$HOME/base-present" || exit 125
                cat "$HOME/base-inspection" ;;
        esac
        ;;
    'image exists')
        for reference do :; done
        case "$reference" in
            localhost/sshpod-feature-*|localhost/sshpod-compose-*) grep -qFx "$reference" "$HOME/feature-tags" ;;
            *) test "$3" = --; test -f "$HOME/base-present" ;;
        esac
        ;;
    'tag --')
        test "$3" = "$BUILT"
        test ! -f "$HOME/fail-tag" || exit 125
        test -f "$HOME/feature-present" || exit 125
        echo "$4" > "$HOME/private-feature-tag"
        echo "$4" >> "$HOME/feature-tags"
        echo tag >> "$HOME/feature-events"
        ;;
    'untag '*)
        test ! -f "$HOME/fail-untag" || exit 125
        for tag do :; done
        awk -v tag="$tag" '$0 != tag' "$HOME/feature-tags" > "$HOME/remaining-tags"
        mv "$HOME/remaining-tags" "$HOME/feature-tags"
        echo untag >> "$HOME/feature-events"
        ;;
    'ps --all')
        test -f "$HOME/compose-state" || exit 0
        exec "$HOME/compose-runtime" "$@"
        ;;
    'container inspect')
        if [ "$4" = '{{json .Image}}' ]; then
            test "$5" = -- && test "$6" = "$CID"
            test -f "$HOME/compose-state" || exit 125
            if [ -f "$HOME/wrong-after-start" ] && [ "$(cat "$HOME/compose-state")" = running ]; then
                cat "$HOME/wrong-after-start"
            elif [ -f "$HOME/wrong-container-image" ]; then
                cat "$HOME/wrong-container-image"
            else
                printf '"sha256:%s"\n' "$BUILT"
            fi
        else
            exec "$HOME/compose-runtime" "$@"
        fi
        ;;
    *) exec "$HOME/compose-runtime" "$@" ;;
esac
