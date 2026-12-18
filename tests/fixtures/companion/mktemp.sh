#!/bin/sh
[ -z "${COMPANION_READ_ONLY:-}" ] || exit 1
# The fixture directory shadows mktemp on PATH, so look where systems keep it.
for directory in /usr/bin /bin /usr/local/bin /run/current-system/sw/bin; do
    [ ! -x "$directory/mktemp" ] || exec "$directory/mktemp" "$@"
done
echo 'the fixture needs mktemp' >&2
exit 127
