# Read the selected Dev Container configuration through one descriptor.
# Paths arrive as separate, executor-quoted arguments. With a workspace
# subdirectory, the open descriptor itself must be a regular file inside that
# directory, so a link retargeted after resolution is refused, not followed.
set -eu
# Never resolve the deadline or reader from a repository-controlled PATH.
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
deadline=$(command -v timeout) || {
    echo "bounded configuration reads require timeout on the provider; install GNU coreutils" >&2
    exit 127
}
command -v head >/dev/null || exit 127
# The deadline includes open: a regular file can become a FIFO after the check.
exec "$deadline" -k 1 5 /bin/sh -c '
set -eu
directory=$1
path=$2
limit=$3
# A saved Git session may fold the login-directory lookup into this bounded
# read. Keep its bytes framed separately from the verified file records.
if [ -n "${4:-}" ]; then
    home=$(pwd -P && printf .) || exit
    home=${home%??}
    root=${home%/}/$4
    path=${root%/}/$path
    printf "root\0%s\0" "$root"
fi
# Refuse files that are already special; the deadline covers replacement races.
if [ -n "$directory" ] && [ ! -d /proc/self/fd ]; then
    echo "configuration descriptor verification requires a Linux provider with /proc mounted" >&2
    exit 126
fi
if [ ! -f "$path" ]; then
    printf "absent\0"; exit 0
fi
exec 3< "$path"
if [ -z "$directory" ]; then
    printf "file\0"
else
    # Linux names the file behind a descriptor. The sentinel preserves
    # trailing newlines; remove exactly the readlink newline and the sentinel.
    physical=$(readlink /proc/self/fd/3 && printf .)
    physical=${physical%??}
    if [ ! -f /proc/self/fd/3 ]; then
        printf "special\0"; exit 0
    fi
    case "$physical" in
        "$directory"/*) ;;
        *) printf "outside\0"; exit 0 ;;
    esac
    printf "contained\0%s\0" "$physical"
fi
exec head -c "$limit" <&3
' sshpod-config-read "$@"
