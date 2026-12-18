#!/bin/sh
case "${SCOPE:-}" in
    user) [ "$1" = --user ] || exit 96; shift ;;
    system) ;;
    '') [ "$1" != --user ] || shift ;;
    *) exit 96 ;;
esac
[ "$#" = 2 ] && [ "$2" = podman-restart.service ] || exit 96
case "$1" in
    is-enabled) printf '%s\n' "$UNIT_STATE" ;;
    cat)
        [ -n "${SCOPE:-}" ] || exit 96
        [ "$UNIT_READABLE" = yes ] && cat "$HOME/restart.service"
        ;;
    *) exit 96 ;;
esac
