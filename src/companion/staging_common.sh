# Shared by the provider and container scripts. Arguments are data supplied
# through Executor, and the provider or container account owns its environment.
set +x
umask 077
LC_ALL=C
export LC_ALL
uid=$(id -u) || exit 29
gid=$(id -g) || exit 29

safe_path() {
    case $1 in /*) ;; *) return 1 ;; esac
    case "$1/" in */../*|*/./*) return 1 ;; esac
    safe_path_text "$1"
}

safe_path_text() {
    [ "${#1}" -le 1024 ] || return 1
    # Appending a sentinel preserves a trailing newline in command substitution.
    clean=$(printf '%s.' "$1" | tr -d '[:cntrl:]') || return 1
    [ "$clean" = "$1." ] || return 1
    # UTF-8 encodes the additional C1 controls as C2 followed by 80–9F.
    c1_lead=$(printf '\302')
    c1_range=$(printf '\200-\237')
    case $1 in *"$c1_lead"[$c1_range]*) return 1 ;; esac
    return 0
}

metadata() {
    stat -c '%u:%a' "$1" 2>/dev/null && return 0
    # BSD's low mode field omits the sticky, setuid, and setgid bits.
    stat_record=$(stat -f '%u:%p' "$1" 2>/dev/null) || return 1
    stat_mode=${stat_record#*:}
    case $stat_mode in ''|*[!0-7]*) return 1 ;; esac
    printf '%s:%o\n' "${stat_record%:*}" "$((0$stat_mode & 07777))"
}

group_owner() {
    stat -c '%g' "$1" 2>/dev/null || stat -f '%g' "$1" 2>/dev/null
}

unmapped_overflow_uid() {
    [ -r /proc/sys/kernel/overflowuid ] && [ -r /proc/self/uid_map ] || return 0
    read -r overflow </proc/sys/kernel/overflowuid 2>/dev/null || return 0
    case $overflow in ''|*[!0-9]*) return 0 ;; esac
    has_mapping=0
    while read -r inside outside count extra; do
        [ -z "${extra:-}" ] || return 0
        case $inside:$outside:$count in ''|*[!0-9:]*) return 0 ;; esac
        has_mapping=1
        if [ "$overflow" -ge "$inside" ] && [ "$((overflow - inside))" -lt "$count" ]; then
            return 0
        fi
    done </proc/self/uid_map
    [ "$has_mapping" -eq 1 ] && printf '%s\n' "$overflow"
}

is_system_owner() {
    if [ "$1" = 0 ]; then
        return 0
    fi
    if [ "$1" = "$system_owner" ] && { [ "$uid" = 0 ] || [ "$system_owner" != "$uid" ]; }; then
        return 0
    fi
    [ -n "${overflow_owner:-}" ] && [ "$1" = "$overflow_owner" ]
}

trusted_dir() {
    [ ! -L "$1" ] && [ -d "$1" ] || return 1
    observed=$(metadata "$1") || return 1
    owner=${observed%:*} mode=${observed#*:}
    [ "$owner" = "$uid" ] || is_system_owner "$owner" || return 1
    case $mode in ''|*[!0-7]*) return 1 ;; esac
    # A sticky directory such as /tmp protects another user's children.
    [ "$((0$mode & 01000))" -ne 0 ] && return 0
    [ "$((0$mode & 0002))" -eq 0 ] || return 1
    if [ "$((0$mode & 0020))" -ne 0 ]; then
        [ "$owner" = "$uid" ] && [ "$(group_owner "$1")" = "$gid" ] || return 1
    fi
    return 0
}

# Inspect each hop before using its physical path. A system link may point
# through further links, whose ownership must also be verified individually.
directory_tree() (
    root_metadata=$(metadata /) || exit 1
    # A user namespace can present the filesystem root under a mapped UID
    # and unmapped host-root mounts under the kernel overflow UID.
    system_owner=${root_metadata%:*}
    overflow_owner=$(unmapped_overflow_uid)
    safe_path "$1" && trusted_dir / || exit 1
    create=$2
    remainder=$1
    path=
    links=0
    newline='
'
    while [ -n "$remainder" ]; do
        part=${remainder%%/*}
        case $remainder in */*) remainder=${remainder#*/} ;; *) remainder='' ;; esac
        case $part in
            ''|.) continue ;;
            ..) path=${path%/*}; continue ;;
        esac
        next=$path/$part
        if [ -L "$next" ]; then
            if [ "${3:-}" = real-leaf ]; then
                case $remainder in *[!/]*) ;; *) exit 1 ;; esac
            fi
            link_metadata=$(metadata "$next") || exit 1
            is_system_owner "${link_metadata%:*}" || exit 1
            links=$((links + 1))
            [ "$links" -le 16 ] && [ -d "$next" ] || exit 1
            raw_target=$(readlink "$next" && printf '.') || exit 1
            target=${raw_target%"$newline."}
            [ -n "$target" ] && safe_path_text "$target" || exit 1
            case $target in /*) path='' ;; esac
            remainder=$target/$remainder
            continue
        fi
        if [ "$create" = create ] && [ ! -e "$next" ]; then
            mkdir -- "$next" 2>/dev/null || [ -d "$next" ] || exit 1
        fi
        trusted_dir "$next" || exit 1
        path=$next
    done
    physical=$(CDPATH='' cd -P "${path:-/}" && pwd -P) || exit 1
    [ "$physical" = "${path:-/}" ] && safe_path "$physical" && trusted_dir "$physical" || exit 1
    printf '%s\n' "$physical"
)

is_private_dir() {
    [ ! -L "$1" ] && [ -d "$1" ] && [ "$(metadata "$1")" = "$uid:700" ]
}

private_dir() {
    if [ "$2" = create ] && [ ! -e "$1" ] && [ ! -L "$1" ]; then
        mkdir -- "$1" 2>/dev/null || [ -d "$1" ] || return 1
    fi
    is_private_dir "$1"
}

hash_tool() {
    for tool in sha256sum shasum openssl; do
        if command -v "$tool" >/dev/null 2>&1; then
            printf '%s\n' "$tool"
            return
        fi
    done
}

size_matches() {
    count=$(stat -c '%s' "$1" 2>/dev/null || stat -f '%z' "$1" 2>/dev/null) &&
        [ "$count" -eq "$size" ]
}

contents_match() {
    size_matches "$1" || return 1
    case $hash in
        sha256sum) result=$(sha256sum <"$1" 2>/dev/null) && [ "${result%% *}" = "$digest" ] ;;
        shasum) result=$(shasum -a 256 <"$1" 2>/dev/null) && [ "${result%% *}" = "$digest" ] ;;
        openssl) result=$(openssl dgst -sha256 <"$1" 2>/dev/null) && [ "${result##* }" = "$digest" ] ;;
        '') return 0 ;;
        *) return 1 ;;
    esac
}

is_owned_binary() {
    [ ! -L "$1" ] && [ -f "$1" ] && [ "$(metadata "$1")" = "$uid:500" ]
}

publish_binary() {
    if [ -e "$binary" ] || [ -L "$binary" ]; then
        is_owned_binary "$binary" || return 1
    fi
    if ! mv -fT -- "$tmp" "$binary" 2>/dev/null; then
        # BSD and some BusyBox builds lack -T. Inside our private directory,
        # concurrent publishers can only install a regular binary at this path.
        [ -f "$tmp" ] && [ ! -L "$tmp" ] &&
            [ ! -L "$binary" ] && [ ! -d "$binary" ] || return 1
        mv -f -- "$tmp" "$binary" 2>/dev/null || return 1
    fi
    tmp=''
}

# Close the write handle before checking execution or publishing. The extra
# byte distinguishes an exact transfer from an overlong stream.
receive() {
    head -c "$((size + 1))" <&3 3<&- 2>/dev/null >"$tmp" &
    child=$!
    wait "$child"
    received=$?
    child=
    [ "$received" -eq 0 ] && contents_match "$tmp" && chmod -- 500 "$tmp" 2>/dev/null
}

cleanup() {
    if [ -n "$tmp" ]; then rm -f -- "$tmp"; fi
    if [ -n "$ephemeral" ]; then rm -rf -- "$ephemeral"; fi
}

stop() {
    # An async stage keeps the shell responsive to signals while receiving
    # stdin or checking a candidate with --version.
    [ -z "$child" ] || kill -TERM "$child" 2>/dev/null
    exit "$1"
}

staging_traps() {
    tmp='' ephemeral='' child=''
    exec 3<&0
    trap cleanup 0
    trap 'stop 129' HUP
    trap 'stop 130' INT
    trap 'stop 143' TERM
}
