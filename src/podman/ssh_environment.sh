# Hold user-private files until the client closes the staging connection.
set -eu
umask 077
size=$1
directory=
cleanup() {
    [ -z "$directory" ] || rm -rf -- "$directory"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
# Podman gives every container a tmpfs at /dev/shm, so the values normally
# never reach a disk. It can be full or absent. Refusing then would cut off
# OpenSSH when the workspace most needs a login, so fall back to /tmp, and
# report when that is the container's disk: the client warns the user.
persistent=
directory=$(mktemp -d /dev/shm/sshpod-stdio.XXXXXXXXXX 2>/dev/null) || {
    directory=$(mktemp -d /tmp/sshpod-stdio.XXXXXXXXXX)
    case $(stat -f -c %T "$directory" 2>/dev/null) in
        tmpfs | ramfs) ;;
        *) persistent=' persistent' ;;
    esac
}
# dd reads exactly this many bytes, leaving the lease's stdin open.
dd bs=1 count="$size" of="$directory/environment" 2>/dev/null
[ "$(wc -c <"$directory/environment")" -eq "$size" ]
printf '%s%s\n' "$directory" "$persistent"
cat >/dev/null
