# Hold user-private files until the client closes the staging connection.
set -eu
umask 077
size=$1
directory=
cleanup() {
    [ -z "$directory" ] || rm -rf -- "$directory"
}
trap cleanup EXIT
# dash skips the EXIT trap when an untrapped signal ends it. PIPE arrives when
# the client is gone before the directory is reported.
trap 'exit 1' HUP INT TERM PIPE
# Podman gives every container a tmpfs at /dev/shm, so the values normally
# never reach a disk. It can be full or absent. Refusing then would cut off
# OpenSSH when the workspace most needs a login, so fall back to /tmp, and
# report when that is the container's disk: the client warns the user.
#
# A directory needs no data block, so mktemp succeeds on a full tmpfs. The
# payload can be read from stdin only once, so its bytes are reserved before
# it is read: a place that cannot hold them is given up while /tmp can still
# be tried.
stage() {
    directory=$(mktemp -d "$1/sshpod-stdio.XXXXXXXXXX" 2>/dev/null) || return 1
    dd if=/dev/zero bs=1 count="$size" of="$directory/environment" 2>/dev/null && return 0
    rm -rf -- "$directory"
    directory=
    return 1
}
persistent=
stage /dev/shm || {
    stage /tmp
    case $(stat -f -c %T "$directory" 2>/dev/null) in
        tmpfs | ramfs) ;;
        *) persistent=' persistent' ;;
    esac
}
# dd reads exactly this many bytes, leaving the lease's stdin open, and writes
# them over the reservation. The payload holds no NUL, so one that remains
# means stdin ended early.
dd bs=1 count="$size" conv=notrunc of="$directory/environment" 2>/dev/null
[ "$(tr -d '\000' <"$directory/environment" | wc -c)" -eq "$size" ]
printf '%s%s\n' "$directory" "$persistent"
cat >/dev/null
