#!/bin/sh
set -eu
cd "$HOME"
case "$1" in
    --version) echo 'podman version fixture' ;;
    container)
        case "$2" in
            exists) test -f state ;;
            inspect)
                test -f state || exit 125
                printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.provider":"%s","sshpod.workspace":"demo","sshpod.fingerprint":"%s"}}}]' "$CID" "$(cat state)" "$TARGET" "$(cat fingerprint)"
                ;;
            *) exit 96 ;;
        esac ;;
    create)
        test ! -f state
        printf '%s\n' "$@" > create-args
        for arg do
            case "$arg" in sshpod.fingerprint=*) printf '%s' "${arg#*=}" > fingerprint ;; esac
        done
        test -s fingerprint
        echo created > state
        echo "$CID" ;;
    start|stop)
        test "$2" = "$CID"
        case "$1" in start) echo running > state ;; stop) echo exited > state ;; esac ;;
    exec)
        while [ "$1" != "$CID" ]; do shift; done
        shift
        exec "$@" ;;
    *) exit 96 ;;
esac
