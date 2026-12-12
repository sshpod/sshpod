#!/bin/sh
# Sourced by the fixture runtime, with its working directory set to the test home.
case "$1" in
    info)
        printf '%s\n' "$@" >> mapping-info-args
        default_info='[false,"5.6.0-dev"]'
        printf '%s\n' "${MAPPING_INFO-$default_info}"
        exit "${MAPPING_INFO_EXIT:-0}" ;;
    create)
        if [ "$2" = --pull ]; then
            printf '%s\n' "$@" >> probe-create
            if test -f stall-create; then
                printf '%s' "${10}" > pending-probe
                sleep 120
            fi
            test -z "${PROBE_CREATE_EXIT:-}" || exit "$PROBE_CREATE_EXIT"
            touch "${10}"
            exit 0
        fi ;;
    container)
        case "$2:$3" in
            exists:sshpod-probe-*)
                if test -f "$3"; then exit 0; fi
                # Commit the stalled server-side create just after the first
                # absence check, independently of its terminated client.
                if test -f pending-probe && test -f probe-cleanup; then
                    touch "$(cat pending-probe)"
                    rm pending-probe
                fi
                exit 1 ;;
        esac ;;
    cp)
        printf '%s\n' "$@" >> probe-copy
        if test -f stall; then printf 'waiting for copy\n' >&2; sleep 120; fi
        if test -n "${PROBE_COPY_EXIT:-}"; then
            printf 'copy refused\033[31m\nsecond line%5000sdiscarded suffix\n' '' >&2
            exit "$PROBE_COPY_EXIT"
        fi
        case "$2" in
            *:/etc/passwd) tar cf - passwd ;;
            *:/etc/group) tar cf - group ;;
            *) exit 96 ;;
        esac
        exit ;;
    rm)
        if [ "$2" = -f ]; then
            printf '%s\n' "$@" >> probe-cleanup
            if test -n "${PROBE_CLEANUP_EXIT:-}"; then
                printf 'remove refused\rretry\n' >&2
                exit "$PROBE_CLEANUP_EXIT"
            fi
            rm -f -- "$3"
            exit
        fi ;;
esac
