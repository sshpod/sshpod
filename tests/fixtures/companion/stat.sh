#!/bin/sh
case $2 in
    %u:%a|%u:%Lp)
        path=$3
        case $path in "$FIXTURE"|"$FIXTURE"/*) ;; *) exec /usr/bin/stat "$@" ;; esac
        result=$(/usr/bin/stat "$@") || exit
        if [ -L "$path" ]; then
            if grep -Fxq -- "$path" "$FIXTURE/trusted-links" 2>/dev/null; then
                printf '0:%s\n' "${result#*:}"
                exit
            fi
            # Keep fixture links user-owned even when tests run as host root.
            if [ "${result%:*}" = 0 ]; then
                printf '23104:%s\n' "${result#*:}"
                exit
            fi
        elif [ -n "${COMPANION_EMULATE_ROOT:-}" ]; then
            printf '0:%s\n' "${result#*:}"
            exit
        fi
        printf '%s\n' "$result"
        ;;
    *) exec /usr/bin/stat "$@" ;;
esac
