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
directory=$(mktemp -d /dev/shm/sshpod-stdio.XXXXXXXXXX 2>/dev/null) ||
    directory=$(mktemp -d /tmp/sshpod-stdio.XXXXXXXXXX)
# dd reads exactly this many bytes, leaving the lease's stdin open.
dd bs=1 count="$size" of="$directory/environment" 2>/dev/null
[ "$(wc -c <"$directory/environment")" -eq "$size" ]
printf '%s\n' "$directory"
cat >/dev/null
