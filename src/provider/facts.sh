# Host capacity facts for advisory hostRequirements checks. Each fact is one
# "sshpod-fact:<name>=<value>" line whose value is a decimal integer of at most
# 20 digits or "unknown". Command output, diagnostics, and paths are never
# copied.
sshpod_fact() {
    case "$2" in
        '' | *[!0-9]*) sshpod_value=unknown ;;
        *) if [ "${#2}" -le 20 ]; then sshpod_value=$2; else sshpod_value=unknown; fi ;;
    esac
    printf 'sshpod-fact:%s=%s\n' "$1" "$sshpod_value"
}
# Without timeout(1) a command runs unbounded, so a hung command or mount
# blocks the operation that reads these facts, as any other provider command
# would.
sshpod_bounded() {
    if command -v timeout >/dev/null 2>&1; then
        timeout 5 "$@"
    else
        "$@"
    fi
}
# Print a bounded command's output only when it exits 0, so a value printed
# before a failure or a timeout (124) is never taken as a fact.
sshpod_checked() {
    sshpod_output=$(sshpod_bounded "$@") && printf '%s\n' "$sshpod_output"
}
sshpod_cpus() {
    # OpenMP variables change what nproc reports.
    unset OMP_NUM_THREADS OMP_THREAD_LIMIT
    sshpod_checked nproc || sshpod_checked getconf _NPROCESSORS_ONLN
}
# The whole storage resolution runs in one bounded child, because the
# existence walk, cd, and df can each block on a hung network or FUSE mount.
# $1 is "path" with an absolute path in $2, or "estimate" with a path relative
# to the session's physical start directory in $2. The nearest existing
# ancestor is measured without creating anything, and only when its physical
# location is still a prefix of the requested path. Only available KiB is
# printed: the field before df's "NN%" capacity field. Because a filesystem
# name or mount point may contain spaces, the capacity group is found by shape
# alone: any field ending in "%" after at least three fields. Unless exactly
# one such group exists and all four of its fields are integers, the row is
# ambiguous or invalid and prints nothing; judging validity first would let a
# group inside the mount point stand in for an invalid real one.
sshpod_storage_script='
case "$1" in
    path) requested=$2 ;;
    estimate) cd -P . || exit; requested=$PWD/$2 ;;
    *) exit 1 ;;
esac
case "$requested" in /*) ;; *) exit 1 ;; esac
existing=$requested
until [ -e "$existing" ] || [ "$existing" = / ]; do
    existing=${existing%/*}
    existing=${existing:-/}
done
cd -P -- "$existing" || exit
if [ "$PWD" != / ]; then
    case "$requested" in "$PWD" | "$PWD"/*) ;; *) exit 1 ;; esac
fi
LC_ALL=C
export LC_ALL
report=$(df -P -k .) || exit
integer() {
    case "$1" in "" | *[!0-9]*) return 1 ;; esac
}
set -f
unset IFS
set -- ${report#*"
"}
total= used= available= found= matches=0
for field do
    # Split fields are never empty, so a set total means three fields precede.
    case "$field" in
        *%) if [ -n "$total" ]; then
                matches=$((matches + 1))
                integer "${field%[%]}" && integer "$total" && integer "$used" &&
                    integer "$available" && found=$available
            fi ;;
    esac
    total=$used used=$available available=$field
done
[ "$matches" -eq 1 ] && [ -n "$found" ] || exit 1
printf "%s\n" "$found"
'
sshpod_storage() {
    case "$1" in
        path | estimate) sshpod_checked /bin/sh -c "$sshpod_storage_script" sshpod-storage "$1" "$2" ;;
    esac
}
sshpod_facts() {
    printf 'sshpod-fact:begin\n'
    # Facts are read only from Linux interfaces.
    if ! sshpod_os=$(sshpod_checked uname -s 2>/dev/null) || [ "$sshpod_os" != Linux ]; then
        for sshpod_name in cpus memory-kib storage-kib; do
            sshpod_fact "$sshpod_name" ''
        done
        return
    fi
    sshpod_fact cpus "$(sshpod_cpus 2>/dev/null)"
    sshpod_fact memory-kib "$(sshpod_checked awk '$1 == "MemTotal:" && $3 == "kB" { print $2; exit }' /proc/meminfo 2>/dev/null)"
    sshpod_fact storage-kib "$(sshpod_storage "$1" "$2" 2>/dev/null)"
}
