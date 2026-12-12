set -eu
socket=$1
trap 'rm -f -- "$socket"' EXIT
trap 'exit 1' HUP TERM INT
command -v python3 >/dev/null 2>&1 || { echo 'Agent forwarding requires Python 3 (python3) on the provider' >&2; exit 1; }
tries=0
until [ -S "$socket" ] && [ ! -L "$socket" ]; do
    [ "$tries" -lt 50 ] || exit 1
    tries=$((tries + 1))
    sleep 0.1
done
# The server controls the mode of remote forwards, not the client.
python3 - "$socket" <<'PY'
import os, stat, sys
# O_PATH and /proc/self/fd are Linux-only; other hosts cannot pin the inode,
# so they refuse rather than fall back to a pathname-based chmod.
if not hasattr(os, "O_PATH") or not os.path.isdir("/proc/self/fd"):
    sys.exit("Agent forwarding over SSH requires a Linux provider host")
# Pin the inode before changing its mode. The directory is also mounted
# in the container; a pathname-based chmod could follow a replacement.
fd = os.open(sys.argv[1], os.O_PATH | os.O_NOFOLLOW)
if not stat.S_ISSOCK(os.fstat(fd).st_mode):
    sys.exit("agent listener is not a socket")
os.chmod("/proc/self/fd/%d" % fd, 0o666)
PY
printf 'ready\n'
cat >/dev/null
