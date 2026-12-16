# Try one location as the container session user. The provider launcher can
# reopen its verified cache file for another candidate if this one fails.
version=$1 target=$2 size=$3 digest=$4 expected_uid=$5 candidate=$6
[ -z "$expected_uid" ] || [ "$uid" = "$expected_uid" ] || exit 29
hash=$(hash_tool)
staging_traps

can_execute() {
    "$1" --version </dev/null 3<&- >/dev/null 2>&1 &
    child=$!
    wait "$child"
    executed=$?
    child=
    [ "$executed" -eq 0 ]
}

case $candidate in
    state)
        base=${XDG_STATE_HOME:-}
        if [ -z "$base" ]; then
            safe_path "${HOME:-}" || exit 30
            base=${HOME%/}/.local/state
        fi
        base=$(directory_tree "$base" create) || exit 30
        ;;
    runtime)
        base=$(directory_tree "${XDG_RUNTIME_DIR:-}" existing real-leaf) || exit 30
        is_private_dir "$base" || exit 30
        ;;
    envtmp|tmp|shm|vartmp)
        case $candidate in
            envtmp) base=${TMPDIR:-} ;;
            tmp) base=/tmp ;;
            shm) base=/dev/shm ;;
            vartmp) base=/var/tmp ;;
        esac
        base=$(directory_tree "$base" existing) || exit 30
        ephemeral=$(mktemp -d "${base%/}/.sshpod-agent.XXXXXXXXXX" 2>/dev/null) || exit 31
        is_private_dir "$ephemeral" || exit 31
        ;;
    *) exit 29 ;;
esac

if [ -n "$ephemeral" ]; then
    dir=$ephemeral
    lifetime=ephemeral
else
    lifetime=persistent
    dir=${base%/}
    for component in sshpod-agent "$version" "$target"; do
        dir=$dir/$component
        private_dir "$dir" create || exit 31
    done
fi

binary=$dir/sshpod-agent
safe_path "$binary" || exit 30
if [ -e "$binary" ] || [ -L "$binary" ]; then
    is_owned_binary "$binary" || exit 31
    if contents_match "$binary"; then
        can_execute "$binary" || exit 33
        printf 'persistent\t%s\n' "$binary"
        exit 0
    fi
fi

tmp=$(mktemp "$dir/.agent.XXXXXXXXXX" 2>/dev/null) || exit 31
receive || exit 32
can_execute "$tmp" || exit 33
publish_binary || exit 31
printf '%s\t%s\n' "$lifetime" "$binary" || exit 34
# The caller now owns this directory and can remove it after the session.
ephemeral=
