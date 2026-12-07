#!/bin/sh
set -eu
printf '%s %s\n' "$1" "$PWD" >> hook-trace
if [ "$1" = onCreateCommand ]; then
    printf '%s\n' "$PWD" > /hook-data/marker
fi
