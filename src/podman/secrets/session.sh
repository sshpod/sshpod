# $1 operation, $2 session selector, remaining arguments are absolute paths.
# Control channel only. This process never receives file contents.
umask 077
export LC_ALL=C
unset CDPATH
op=$1
selector=$2
shift 2

skipped=
defer=
reply=
fail() {
    if [ -n "$defer" ]; then reply=$1; exit 1; fi
    printf '%s\n' "$1"
    exit 1
}
physical() (cd -P "$1" && pwd -P)
exists() { [ -L "$1" ] || [ -e "$1" ]; }
directory() { [ ! -L "$1" ] && [ -d "$1" ]; }

generation_name() {
    suffix=${1#"$M"/.sshpod-secret-v1-}
    case "$suffix" in *[!0-9a-f]*) return 1 ;; esac
    [ "${#suffix}" = 32 ]
}

# Match identity::Selector. Numeric IDs exclude leading zeroes and u32::MAX.
selector_part() {
    case "$1" in
        ''|-*|*[!a-zA-Z0-9._-]*) return 1 ;;
        *[!0-9]*) return 0 ;;
        0?*) return 1 ;;
    esac
    [ "${#1}" -le 10 ] && [ "$1" -lt 4294967295 ]
}

valid_owner() {
    [ "$1" = @ ] && return 0
    [ "${#1}" -le 256 ] && selector_part "${1%%:*}" || return 1
    case "$1" in *:*) selector_part "${1#*:}" ;; esac
}

# Never use a marker as a pathname until the complete record is validated.
# Globbing is disabled while splitting the untrusted manifest.
marker() {
    generation_name "$1" || return 1
    directory "$1" && [ ! -L "$1/meta" ] && [ -f "$1/meta" ] || return 1
    {
        IFS= read -r record || return 1
        extra=
        if IFS= read -r extra || [ -n "$extra" ]; then return 1; fi
    } < "$1/meta" || return 1
    [ "${#record}" -le 12288 ] || return 1
    # Some shells silently drop NUL bytes during read.
    marker_bytes=$(wc -c < "$1/meta") || return 1
    [ "$marker_bytes" -eq "$((${#record} + 1))" ] || return 1
    set -f
    set -- $record
    set +f
    [ "$#" -ge 6 ] && [ "$#" -le 69 ] && [ "$1" = v1 ] || return 1
    path=$2 nonce=$3 stamp=$4 owner=$5
    valid_owner "$owner" || return 1
    shift 5
    case "$path" in
        /*) ;;
        *) return 1 ;;
    esac
    case "$path" in "$M"/*) ;; *) return 1 ;; esac
    case "$path/" in
        *[!a-zA-Z0-9/._-]*|*//*|*/./*|*/../*|*/.sshpod-*|*.sshpod-next-*) return 1 ;;
    esac
    # Match file_manifest::target, including room for the 45-byte link
    # suffix and the 158-byte generation path below the parent.
    leaf=${path##*/} rest=${path%/*}
    [ "${#path}" -le 4050 ] && [ "${#leaf}" -le 210 ] && [ "${#rest}" -le 3937 ] || return 1
    while [ -n "$rest" ]; do
        part=${rest##*/}
        [ "${#part}" -le 255 ] || return 1
        rest=${rest%/*}
    done
    [ "$nonce" = "$suffix" ] || return 1
    case "$stamp" in ''|0*|*[!0-9]*) return 1 ;; esac
    # jiff::Timestamp::MAX in whole Unix seconds.
    [ "${#stamp}" -le 12 ] && [ "$stamp" -le 253402207200 ] || return 1
    entries=$*
    [ "$record" = "v1 $path $nonce $stamp $owner $entries" ] || return 1
    names=' ' total=0
    for pair do
        name=${pair%:*}
        size=${pair##*:}
        [ "$pair" = "$name:$size" ] || return 1
        case "$name" in ''|.|..|.sshpod-*|*.sshpod-next-*|*[!a-zA-Z0-9._-]*) return 1 ;; esac
        case "$size" in ''|0?*|*[!0-9]*) return 1 ;; esac
        [ "${#name}" -le 100 ] && [ "${#size}" -le 7 ] || return 1
        total=$((total + size))
        [ "$total" -le 1048576 ] || return 1
        case "$names" in *" $name "*) return 1 ;; esac
        names="$names$name "
    done
}

# Unknown entries, including abandoned .init directories, are never swept.
# Distinguish an unreadable generation from a missing or incomplete marker.
discover() {
    if generation_name "$1" && directory "$1"; then
        [ -x "$1" ] || return 2
        if [ -f "$1/meta" ] && [ ! -L "$1/meta" ]; then
            [ -r "$1/meta" ] || return 2
            if marker "$1"; then return 0; fi
        fi
    fi
    skipped=yes
    return 1
}

current() {
    [ -L "$path" ] && directory "$gen/files" &&
        [ "$(physical "$path")" = "$gen/files" ]
}

# Require two matching bounded scans. A glob can outlive its entries,
# and the current link can switch while we walk the generations.
scan() {
    snapshot= skipped= incomplete= accessible=
    for M do
        if [ "$(physical "$M")" != "$M" ] || [ ! -r "$M" ] || [ ! -x "$M" ]; then
            incomplete=yes
            continue
        fi
        accessible=yes
        for gen in "$M"/.sshpod-secret-v1-*; do
            if ! exists "$gen"; then
                [ "$gen" = "$M/.sshpod-secret-v1-*" ] && continue
                return 1
            fi
            if discover "$gen"; then
                [ "$owner" = "$selector" ] || fail inaccessible
                state=inactive
                if current; then state=current; fi
                snapshot="$snapshot$M $path $nonce $stamp $state $entries
"
                [ "${#snapshot}" -le 65536 ] || return 1
            elif [ "$?" = 2 ]; then
                # Retirement may have removed the marker between -f and -r.
                directory "$gen" && [ -x "$gen" ] && ! exists "$gen/meta" && return 1
                exists "$gen" || return 1
                fail inaccessible
            fi
            exists "$gen" || return 1
        done
    done
    if [ -n "$incomplete" ]; then
        [ -n "$accessible" ] || fail inaccessible
        snapshot="${snapshot}incomplete
"
    fi
    if [ -n "$skipped" ]; then snapshot="${snapshot}skipped
"; fi
}

if [ "$op" = status ]; then
    previous=
    for attempt in 1 2 3 4; do
        if ! scan "$@"; then previous=; continue; fi
        if [ "$previous" = "ok:$snapshot" ]; then
            printf 'secrets-v1\n%send\n' "$snapshot"
            exit 0
        fi
        previous=ok:$snapshot
    done
    printf 'unavailable\n'
    exit 0
fi

for tool in cat mkdir ln mv rm rmdir chmod wc; do
    command -v "$tool" >/dev/null || fail "missing $tool"
done
T=$1
parent=${T%/*}
parent=${parent:-/}
actual=$(physical "$parent") || fail inaccessible
if [ "$op" = verify ]; then
    [ -r "$actual" ] && [ -w "$actual" ] && [ -x "$actual" ] || fail inaccessible
fi
printf 'mounts-v1 %s\n' "$actual"
cat /proc/self/mountinfo || { printf '\n'; fail mounts-error; }
printf 'end\n'
[ "$op" != verify ] || exit 0
read -r M mid token published manifest || exit 1

on_mount() (
    exec 3<"$1" || exit 1
    while read -r field value; do
        if [ "$field" = mnt_id: ]; then
            # A bare exit inside an EXIT trap may inherit the original failure.
            [ "$value" = "$mid" ] || exit 1
            exit 0
        fi
    done < /proc/self/fdinfo/3
    exit 1
)

if [ "$op" = owner ]; then
    # Pin the verified root as cwd. Never chown through a link or recurse.
    [ "$M" = "$parent" ] && cd -P "$M" && [ "$(pwd -P)" = "$M" ] &&
        on_mount . && chmod 700 . && chown "$selector" .
    exit $?
fi

# Verify both the link's physical destination and an independent marker.
managed_or_absent() (
    exists "$T" || exit 0
    [ -L "$T" ] || exit 1
    dest=$(physical "$T") || exit 1
    gen=${dest%/files}
    case "$gen" in "$M"/.sshpod-secret-v1-*) ;; *) exit 1 ;; esac
    marker "$gen" && [ "$path" = "$T" ] && [ "$owner" = "$selector" ] && current
)

# No recursive removal, no traversal through links, no guessed names. An
# interrupted retirement can leave only meta, or a subset of its files.
retire() (
    gen=$1
    marker "$gen" && [ "$path" = "$T" ] && [ "$owner" = "$selector" ] || exit 1
    if current; then exit 1; fi
    on_mount "$gen" || exit 1
    for item in "$gen"/* "$gen"/.[!.]* "$gen"/..?*; do
        exists "$item" || continue
        case "${item##*/}" in meta|files) ;; *) exit 1 ;; esac
    done
    if exists "$gen/files"; then
        directory "$gen/files" && on_mount "$gen/files" || exit 1
        # Only a verified, retired generation may become writable again.
        chmod 700 "$gen/files" || exit 1
        for pair in $entries; do
            file=$gen/files/${pair%:*}
            if exists "$file"; then
                [ ! -L "$file" ] && [ -f "$file" ] || exit 1
                rm -f -- "$file" || exit 1
            fi
        done
        rmdir "$gen/files" || exit 1
    fi
    rm -f -- "$gen/meta" || exit 1
    if ! rmdir "$gen"; then
        # Restore only our validated record, never overwrite a new entry.
        directory "$gen" && on_mount "$gen" &&
            (set -C; printf '%s\n' "$record" > "$gen/meta")
        exit 1
    fi
)

sweep() {
    for gen in "$M"/.sshpod-secret-v1-*; do
        # A failed path lookup must never retire the just-published set.
        [ "$gen" != "$1" ] || continue
        exists "$gen" || continue
        discover "$gen" || { [ "$?" = 1 ] && continue; return 1; }
        [ "$path" = "$T" ] || continue
        [ "$owner" = "$selector" ] || return 1
        if current; then continue; fi
        retire "$gen" || return 1
    done
}

# Only our freshly created, private init directory can lack a valid marker.
# It cannot yet contain payloads. Never attempt to reclaim someone else's.
discard_init() (
    directory "$init" && on_mount "$init" || exit 1
    if exists "$init/files"; then
        directory "$init/files" && on_mount "$init/files" && rmdir "$init/files" || exit 1
    fi
    if exists "$init/meta"; then
        [ ! -L "$init/meta" ] && [ -f "$init/meta" ] && rm -f -- "$init/meta" || exit 1
    fi
    rmdir "$init"
)

lock=$M/.sshpod-secret-v1.lock
init='' stage='' next='' held='' probe=''
cleanup() {
    result=$?
    trap - EXIT
    trap '' HUP INT TERM
    failed=
    if [ -n "$next" ] && [ -L "$next" ]; then rm -f -- "$next" || failed=yes; fi
    if [ -n "$init" ]; then discard_init || failed=yes; fi
    if [ -n "$stage" ]; then retire "$stage" || failed=yes; fi
    if [ -n "$probe" ]; then rm -f -- "$lock/a" "$lock/b" || failed=yes; fi
    if [ -n "$held" ]; then rmdir "$lock" || failed=yes; fi
    if [ -n "$failed" ]; then
        result=1
        case "$reply" in
            published|published-cleanup) reply='published-cleanup' ;;
            removed|cleanup|'') reply=cleanup ;;
            *) reply="$reply cleanup" ;;
        esac
    fi
    if [ -n "$skipped" ] && [ "$result" = 0 ]; then reply="$reply skipped"; fi
    if [ -n "$reply" ]; then printf '%s\n' "$reply"; fi
    exit "$result"
}
# A shell may run a signal trap after a successful child command but
# before its next assignment. Defer exit until ownership is recorded.
acquire() {
    pending=
    trap 'pending=yes' HUP INT TERM
}
acquired() {
    trap 'exit 1' HUP INT TERM
    [ -z "$pending" ] || exit 1
}
trap cleanup EXIT
defer=yes
trap 'exit 1' HUP INT TERM
on_mount "$M" && on_mount "$parent" || fail storage
[ -r "$M" ] && [ -w "$M" ] && [ -x "$M" ] || fail inaccessible
acquire
if ! mkdir -m 700 "$lock"; then
    if exists "$lock"; then fail busy; fi
    fail storage
fi
held=yes
acquired
managed_or_absent || fail unmanaged
if [ "$op" = rm ]; then
    if [ -L "$T" ]; then rm -f -- "$T" || fail cleanup; fi
    sweep "" || fail cleanup
    reply=removed
    exit 0
fi

# Exercise replacement of links to nonempty directories on this mount.
probe=yes
ln -s "$M" "$lock/a" && ln -s "$lock" "$lock/b" || fail link
mv -T "$lock/a" "$lock/b" && [ -L "$lock/b" ] &&
    [ "$(physical "$lock/b")" = "$M" ] || fail 'missing mv -T'
rm -f -- "$lock/b" || fail cleanup
probe=
generation=$M/.sshpod-secret-v1-$token
if exists "$generation"; then fail storage; fi
acquire
mkdir -m 700 "$generation.init" || fail storage
init=$generation.init
acquired
chmod 700 "$init" && on_mount "$init" &&
    printf 'v1 %s %s %s %s %s\n' "$T" "$token" "$published" "$selector" "$manifest" > "$init/meta" &&
    chmod 600 "$init/meta" &&
    mkdir -m 700 "$init/files" && chmod 700 "$init/files" &&
    on_mount "$init/files" || fail storage
acquire
mv -T "$init" "$generation" || fail storage
init=
stage=$generation
acquired
printf 'ready\n'
IFS= read -r decision && [ "$decision" = publish ] || exit 1

gen=$stage
marker "$gen" && [ "$record" = "v1 $T $token $published $selector $manifest" ] &&
    directory "$stage/files" && on_mount "$stage" && on_mount "$stage/files" &&
    [ "$(physical "$parent")" = "$parent" ] && on_mount "$parent" || fail storage
for pair in $entries; do
    file=$stage/files/${pair%:*}
    [ ! -L "$file" ] && [ -f "$file" ] || fail short
    count=$(wc -c < "$file") || fail short
    [ "$count" -eq "${pair##*:}" ] || fail short
done
for file in "$stage/files"/* "$stage/files"/.[!.]* "$stage/files"/..?*; do
    exists "$file" || continue
    actual_name=${file##*/}
    case "$actual_name" in ''|*[!a-zA-Z0-9._-]*) fail short ;; esac
    for pair in $entries; do
        if [ "$actual_name" = "${pair%:*}" ]; then continue 2; fi
    done
    fail short
done
if [ "$op" = mapped ]; then chmod 500 "$stage/files" || fail storage; fi
managed_or_absent || fail unmanaged
candidate=$T.sshpod-next-$token
if exists "$candidate"; then fail unmanaged; fi
acquire
ln -s "$stage/files" "$candidate" || fail link
next=$candidate
acquired
# From here a signal may arrive on either side of rename. Never roll back
# a generation that could already be public.
stage=
if ! mv -T "$next" "$T"; then
    if [ -L "$next" ]; then stage=$generation; fail rename; fi
    fail unknown
fi
next=
[ "$(physical "$T")" = "$generation/files" ] || fail unknown
sweep "$generation" || fail published-cleanup
reply=published
