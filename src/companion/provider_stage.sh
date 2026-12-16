# Probe and optionally receive one verified release on an SSH host.
version=$1 target=$2 size=$3 digest=$4

fail() {
    printf 'error\t%s\n' "$1"
    exit 1
}

hash=$(hash_tool)
[ -n "$hash" ] || fail hash
if [ -n "${XDG_CACHE_HOME:-}" ]; then
    base=$XDG_CACHE_HOME
else
    safe_path "${HOME:-}" || fail directory
    base=${HOME%/}/.cache
fi
base=$(directory_tree "$base" create) || fail directory
dir=${base%/}
for component in sshpod agent "$version" "$target"; do
    dir=$dir/$component
    private_dir "$dir" create || fail directory
done
binary=$dir/sshpod-agent
safe_path "$binary" || fail directory
if [ -e "$binary" ] || [ -L "$binary" ]; then
    is_owned_binary "$binary" || fail file
    if contents_match "$binary"; then
        printf 'hit\t%s\n' "$binary"
        exit 0
    fi
fi

staging_traps
tmp=$(mktemp "$dir/.agent.XXXXXXXXXX" 2>/dev/null) || fail temporary
printf 'write\t%s\n' "$binary"
receive || exit 23
publish_binary || exit 24
