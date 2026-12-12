# Read-only records, each field ending in NUL: the canonical checkout root,
# then for each Compose path its kind (missing, file, other, or error), its
# canonical path, and a file's size. No listed file is opened: a FIFO could
# block, so sizes come from a long listing. Utility diagnostics are discarded,
# and a failure is reported in that entry's record.
set -f

# Set `resolved` to the canonical path. A sentinel retains realpath's final
# newline and any newlines in the path.
resolve() {
    resolved=$(realpath -- "$1" 2>/dev/null && printf '.') || return 1
    resolved=${resolved%.}
    resolved=${resolved%?}
}

# The exact size in bytes. GNU ls scales the size column by LS_BLOCK_SIZE or
# BLOCK_SIZE, and a locale can group its digits, so the listing runs without
# them.
size() {
    listing=$(
        unset LS_BLOCK_SIZE BLOCK_SIZE BLOCKSIZE POSIXLY_CORRECT
        LC_ALL=C ls -ln -- "$1" 2>/dev/null
    ) || return 1
    # Globbing is off, so only fields split. The size is the fifth.
    set -- $listing
    printf '%s' "$5"
}

# Whether a path that does not exist is really absent, as ENOENT reports it:
# its nearest existing ancestor is a searchable directory. A file used as a
# directory or a denied search is an error instead, as it is locally.
absent() {
    ancestor=$1
    while [ ! -e "$ancestor" ]; do
        ancestor=$(dirname -- "$ancestor")
    done
    [ -d "$ancestor" ] && [ -x "$ancestor" ]
}

resolve "$1" || exit 1
printf '%s\0' "$resolved"
shift
for path do
    if [ ! -e "$path" ]; then
        if absent "$path"; then
            printf 'missing\0\0\0'
        else
            printf 'error\0\0\0'
        fi
    elif ! resolve "$path"; then
        printf 'error\0\0\0'
    elif [ -f "$resolved" ]; then
        if bytes=$(size "$resolved"); then
            printf 'file\0%s\0%s\0' "$resolved" "$bytes"
        else
            printf 'error\0\0\0'
        fi
    else
        printf 'other\0%s\0\0' "$resolved"
    fi
done
