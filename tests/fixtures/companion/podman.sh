#!/bin/sh
if [ "$1" = image ]; then
    [ "$2" = inspect ] && [ "$3" = --format ] && [ "$4" = '{{.Architecture}}' ] &&
        [ "$5" = -- ] || exit 125
    case $6 in fixture:image|"$COMPANION_IMAGE_ID"|"sha256:$COMPANION_IMAGE_ID") ;; *) exit 125 ;; esac
    printf '%s\n' inspect >>"$FIXTURE/podman.log"
    cat "$FIXTURE/image-arch"
    exit
fi
[ "$1" = exec ] || exit 125
shift
if [ "$2" = uname ] && [ "$3" = -m ]; then
    printf '%s\n' uname >>"$FIXTURE/podman.log"
    # Longer than the shortened test deadline, shorter than the normal probe deadline.
    [ ! -f "$FIXTURE/slow-uname" ] || exec sleep 5
    cat "$FIXTURE/uname-arch"
    exit "$(cat "$FIXTURE/uname-status")"
fi
[ "$1" = -i ] || exit 125
shift
selected=default
if [ "$1" = --user ]; then
    selected=$2
    case $selected in "$COMPANION_UID:$COMPANION_GID"|developer|0|0:0) ;; *) exit 125 ;; esac
    shift 2
fi
if [ -f "$FIXTURE/log-user" ]; then printf '%s\n' "$selected" >>"$FIXTURE/session-users"; fi
[ "$2" = /bin/sh ] || exit 125
shift
for candidate do :; done
printf '%s\n' "$candidate" >>"$FIXTURE/podman.log"
case $candidate in
    # Leave the real system temporary directories outside this fixture.
    tmp|shm|vartmp) exit 30 ;;
esac
export HOME="$FIXTURE/home"
[ ! -f "$FIXTURE/home-alias-mode" ] || export HOME="$FIXTURE/home-alias"
export XDG_STATE_HOME="$FIXTURE/state"
export XDG_RUNTIME_DIR="$FIXTURE/runtime/"
export TMPDIR="$FIXTURE/temp"
[ ! -f "$FIXTURE/tmp-alias-mode" ] || export TMPDIR="$FIXTURE/tmp-alias"
[ ! -f "$FIXTURE/no-state-env" ] || unset XDG_STATE_HOME
[ ! -f "$FIXTURE/no-runtime-env" ] || unset XDG_RUNTIME_DIR
[ ! -f "$FIXTURE/no-tmp-env" ] || unset TMPDIR
[ ! -f "$FIXTURE/read-only" ] || export COMPANION_READ_ONLY=1
[ ! -f "$FIXTURE/noexec-state" ] || export COMPANION_NOEXEC="$FIXTURE/state"
case $selected in default|0|0:0) export COMPANION_EMULATE_ROOT=1 ;; esac
[ ! -f "$FIXTURE/uid-mismatch" ] || export COMPANION_WRONG_UID=1
exec "$@"
