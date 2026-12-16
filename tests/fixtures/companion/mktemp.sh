#!/bin/sh
[ -z "${COMPANION_READ_ONLY:-}" ] || exit 1
exec /usr/bin/mktemp "$@"
