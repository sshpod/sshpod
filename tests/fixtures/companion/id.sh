#!/bin/sh
if [ "$1" = -u ]; then
    if [ -n "${COMPANION_WRONG_UID:-}" ]; then
        printf '23104\n'
        exit
    fi
    if [ -n "${COMPANION_EMULATE_ROOT:-}" ]; then
        printf '0\n'
        exit
    fi
fi
exec /usr/bin/id "$@"
