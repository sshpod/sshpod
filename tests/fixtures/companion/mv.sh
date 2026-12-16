#!/bin/sh
if [ -f "$FIXTURE/busybox-mv" ]; then
    [ "$2" = -- ] || exit 2
    case $1 in
        -fT) printf 'reject-T\n' >>"$FIXTURE/mv.log"; exit 1 ;;
        -f) printf 'portable\n' >>"$FIXTURE/mv.log" ;;
        *) exit 2 ;;
    esac
fi
exec /bin/mv "$@"
