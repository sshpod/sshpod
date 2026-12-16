#!/bin/sh
# Simulate a successful chmod on a noexec filesystem. Execution must still
# fail so the script exercises its version check and candidate fallback.
if [ "$1" = -- ] && [ "$2" = 500 ] && [ -n "${COMPANION_NOEXEC:-}" ]; then
    case $3 in "$COMPANION_NOEXEC"/*) exec /bin/chmod -- 400 "$3" ;; esac
fi
exec /bin/chmod "$@"
