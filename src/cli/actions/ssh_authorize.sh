# Run as the workspace session user. Stdin ends with an empty commit marker.
set -eu
umask 077

case "${HOME:-}" in
    /*) ;;
    *) exit 20 ;;
esac
# C0, DEL, and UTF-8 C1 controls. POSIX sh cannot represent NUL.
c1=$(printf '\302')
c1_start=$(printf '\200')
c1_end=$(printf '\237')
export LC_ALL=C
case "$HOME" in
    *[[:cntrl:]]*|*"$c1"["$c1_start"-"$c1_end"]*) exit 20 ;;
esac

ssh_dir=${HOME%/}/.ssh
[ ! -L "$ssh_dir" ] || exit 21
mkdir -p -- "$ssh_dir"
[ ! -L "$ssh_dir" ] || exit 21
cd -P -- "$ssh_dir"
[ ! -L "$ssh_dir" ] && [ . -ef "$ssh_dir" ] || exit 21
chmod 700 .

destination=./authorized_keys
check_destination() {
    [ ! -L "$destination" ] || exit 22
    if [ -e "$destination" ] && [ ! -f "$destination" ]; then
        exit 23
    fi
}

# Serialize sshpod writers so two merges cannot lose each other's updates.
lock=./.sshpod-authorize.lock
mkdir -- "$lock" 2>/dev/null || exit 24
tmp=
trap 'if [ -n "$tmp" ]; then rm -f -- "$tmp"; fi; rm -f -- "$lock/existing"; rmdir -- "$lock"' EXIT
trap 'exit 1' HUP INT TERM
check_destination
tmp=$(mktemp ./.sshpod-authorize.XXXXXXXXXX)
existing=/dev/null
if [ -f "$destination" ]; then
    # A physical hard link pins the file without opening a raced symlink or FIFO.
    existing=$lock/existing
    ln -T -- "$destination" "$existing"
    [ ! -L "$existing" ] || exit 22
    [ -f "$existing" ] || exit 23
fi
# Preserve existing lines and restrictions. Options may have quoted spaces.
awk '
function pair(line, fields) {
    split(line, fields, /[[:blank:]]+/)
    return fields[1] " " fields[2]
}
FILENAME != "-" {
    print
    line = $0
    sub(/^[[:blank:]]+/, "", line)
    if (line == "" || line ~ /^#/) next
    if (line !~ /^(ssh-|sk-|ecdsa-)/ &&
        match(line, /^([^[:blank:]"\\]|\\.|"([^"\\]|\\.)*")+[[:blank:]]+/)) {
        line = substr(line, RLENGTH + 1)
    }
    seen[pair(line)] = 1
    next
}
$0 == "" { complete = 1; next }
complete { exit 1 }
!seen[pair($0)]++ { print }
END { if (!complete) exit 1 }
' "$existing" - > "$tmp"
chmod 600 "$tmp"
check_destination
# Linux container mv must replace the file itself even if the name races to a directory.
mv -fT -- "$tmp" "$destination"
tmp=
