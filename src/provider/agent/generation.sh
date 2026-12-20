set -eu
umask 077
uid=$(id -u)
root=/run/user/$uid
case "$2" in ''|*[!0-9a-f]*) exit 1;; esac
[ "${#2}" = 16 ]
case "$1:${3:-}" in
    home:*|*:*/.sshpod-agent/"$2")
        case ${HOME:-} in /*) ;; *) echo "Agent forwarding for automatic restart requires an absolute HOME" >&2; exit 1;; esac
        # A trailing slash keeps command substitution from trimming a newline
        # in HOME and pointing at a different directory.
        root=$(cd -P -- "$HOME" && printf '%s/' "$PWD")
        root=${root%/}
        case $root in *[[:cntrl:]]*) echo "Agent forwarding for automatic restart requires HOME without control characters" >&2; exit 1;; esac
        parent=${root%/}/.sshpod-agent
        check_root() {
            info=$(stat -c %u:%a -- "$root")
            if [ "${info%:*}" != "$uid" ] || [ "$((0${info#*:} & 022))" -ne 0 ]; then
                echo "Agent forwarding for automatic restart requires HOME owned by the provider user and writable only by that user" >&2
                exit 1
            fi
        };;
    *) parent=$root/sshpod-agent
       check_root() { check "$root" 700; };;
esac
gen=$parent/$2
if [ -n "${3:-}" ] && [ "$3" != "$gen" ]; then
    echo "The recorded agent directory is not $gen; run sshpod rebuild --forward-agent or --no-forward-agent to replace the container" >&2
    exit 1
fi
intact() { [ -d "$1" ] && [ ! -L "$1" ] && [ "$(stat -c %u:%a -- "$1")" = "$uid:$2" ]; }
check() {
    intact "$1" "$2" || {
        echo "Agent forwarding requires $1 to be a private directory owned by the provider user with mode $2" >&2
        exit 1
    }
}
absent() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
# Only the steps below that inspect or change directory contents need
# Python, so an intact generation starts with plain POSIX tools.
python() {
    command -v python3 >/dev/null 2>&1 || {
        echo "Agent forwarding requires Python 3 (python3) on the provider to $1; install python3 there and retry" >&2
        exit 1
    }
}
# A process in the container can change the generation's mode through the
# mount. The descriptor pins a real directory: a symlink is refused, never
# followed. An intact directory needs no repair.
repair() {
    [ -d "$1" ] && [ ! -L "$1" ] || {
        echo "Agent forwarding requires $1 to be a real directory" >&2
        exit 1
    }
    case "$(stat -c %u:%a -- "$1")" in
        "$uid:711") return;;
        "$uid:"*) ;;
        *) echo "Agent forwarding requires $1 to be owned by the provider user" >&2; exit 1;;
    esac
    python "restore mode 711 on $1"
    python3 - "$1" "$uid" <<'PY'
import os, sys
path, uid = sys.argv[1], int(sys.argv[2])
try:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
except OSError as error:
    sys.exit(f"Agent forwarding requires {path} to be a real directory: {error.strerror}")
try:
    if os.fstat(fd).st_uid != uid:
        sys.exit(f"Agent forwarding requires {path} to be owned by the provider user")
    os.fchmod(fd, 0o711)
finally:
    os.close(fd)
PY
}
ensure_dirs() {
    check_root
    if mkdir -- "$parent" 2>/dev/null; then
        chmod 700 -- "$parent"
    else
        check "$parent" 700
    fi
    if mkdir -- "$gen" 2>/dev/null; then
        chmod 711 -- "$gen"
    elif [ "$1" = create ]; then
        echo "Cannot create a new agent generation directory $gen" >&2
        exit 1
    else
        repair "$gen"
    fi
}
case "$1" in
runtime|home) check_root; printf %s "$root";;
create|ensure)
    ensure_dirs "$1"
    if [ -e /sys/fs/selinux/enforce ]; then printf selinux; fi;;
remove)
    # A runtime directory removed with its contents leaves nothing behind.
    if absent "$root"; then exit 0; fi
    check_root
    if absent "$parent"; then exit 0; fi
    check "$parent" 700
    if absent "$gen"; then exit 0; fi
    [ -d "$gen" ] && [ ! -L "$gen" ] || { echo "Invalid agent generation directory $gen" >&2; exit 1; }
    python "remove $gen"
    python3 - "$gen" <<'PY'
import os, sys
path = sys.argv[1]
with os.scandir(path) as entries:
    for entry in entries:
        try:
            os.unlink(entry.path)
        except OSError as error:
            sys.exit(f"cannot remove agent generation entry {ascii(entry.name)}: {error.strerror}")
try:
    os.rmdir(path)
except OSError as error:
    with os.scandir(path) as entries:
        remaining = next(entries, None)
    detail = f"; remaining entry {ascii(remaining.name)}" if remaining else ""
    sys.exit(f"cannot remove agent generation directory: {error.strerror}{detail}")
PY
    ;;
prepare)
    ensure_dirs ensure
    python "forward an agent into $gen"
    for sock in "$gen"/*.sock; do
        [ -S "$sock" ] && [ ! -L "$sock" ] || continue
        python3 - "$sock" <<'PY'
import errno, os, re, socket, stat, sys, time
path = sys.argv[1]
if re.fullmatch(r"[0-9a-f]{16}\.sock", os.path.basename(path)):
    with socket.socket(socket.AF_UNIX) as client:
        client.setblocking(False)
        if client.connect_ex(path) == errno.ECONNREFUSED:
            try:
                info = os.lstat(path)
                if stat.S_ISSOCK(info.st_mode) and time.time() - info.st_mtime > 60:
                    os.unlink(path)
            except FileNotFoundError:
                pass
PY
    done;;
*) exit 1;;
esac
