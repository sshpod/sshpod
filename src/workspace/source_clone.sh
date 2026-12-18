# All inputs cross the provider boundary as separate arguments.
set -eu
record_ownership=${5:-}
exec 8>&1 >&2
umask 077
key=$1
repo=$2
destination=$3
reference=$4
cd -P -- "${destination%/*}" || exit 1
prefix=".sshpod-checkout-$key"
# Large-file content is never fetched and Git never prompts. The protocol
# allowlist is not exported: it applies to the submodule stage only, so the
# main clone keeps the provider's transports and insteadOf mirrors.
GIT_LFS_SKIP_SMUDGE=1
GIT_TERMINAL_PROMPT=0
export GIT_LFS_SKIP_SMUDGE GIT_TERMINAL_PROMPT
# Repository and provider hooks never run while sshpod prepares a checkout.
# A -c setting reaches nested submodule commands as well.
git_nohooks() {
    git -c core.hooksPath=/dev/null "$@"
}
# Report only the transport on the result descriptor. Git's diagnostics
# stream as usual, and the client uses them to identify an authentication error.
report_ssh_transport() {
    if git_uses_ssh "$1"; then
        printf '%s\n' ssh >&8
    fi
}
clone_origin() {
    git_nohooks clone --progress --no-recurse-submodules "$@" -- "$repo" "$staging" || {
        status=$?
        if url=$(git_nohooks ls-remote --get-url -- "$repo" 2>/dev/null); then
            report_ssh_transport "$url"
        fi
        return "$status"
    }
}
fetch_origin_ref() {
    git_nohooks -C "$staging" fetch --no-tags -- origin "$reference" || {
        status=$?
        if [ -z "$(git_nohooks -C "$staging" config --get remote.origin.vcs 2>/dev/null)" ] &&
            url=$(git_nohooks -C "$staging" remote get-url -- origin 2>/dev/null); then
            report_ssh_transport "$url"
        fi
        return "$status"
    }
}
# A provider lock prevents two clients from cleaning or publishing the same checkout.
if [ -L "$prefix.lock" ]; then
    printf '%s\n' 'Refusing a symbolic link at the checkout lock' >&2
    exit 1
fi
exec 9>>"$prefix.lock"
flock -n 9 || { printf '%s\n' 'Another sshpod clone is active for this checkout' >&2; exit 1; }
for quarantine in .sshpod-owners/"$key".*.tree; do
    if [ -e "$quarantine" ] || [ -L "$quarantine" ]; then
        echo "Pending checkout purge; finish sshpod delete --purge before starting" >&2
        exit 1
    fi
done
if [ -e "$destination" ] || [ -L "$destination" ]; then
    printf '%s\n' 'Checkout destination became occupied; retry sshpod up' >&2
    exit 1
fi
for abandoned in "$prefix".stage.*; do
    if [ -d "$abandoned" ] && [ ! -L "$abandoned" ]; then
        rm -r -- "$abandoned"
    fi
done
# Only a parent that no other account can write keeps the staging directory
# from being replaced between its creation below and the descriptor opened on
# it. Any other parent still gets a usable clone, never a receipt.
private_parent=
if [ "$record_ownership" = record ] && parent_mode=$(stat -c %a -- . 2>/dev/null) &&
    [ "$((0$parent_mode & 18))" -eq 0 ]; then
    private_parent=1
fi
staging=$(mktemp -d "$prefix.stage.XXXXXXXX")
# Pin the private staging directory as created. A directory found at its name
# later, or at the destination after publication, is not by itself evidence
# that this invocation created it, so only this instance can earn a receipt.
exec 7<"$staging"
cleanup() {
    if [ -d "$staging" ]; then
        rm -r -- "$staging"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
# Clones and checkouts never recurse on their own; submodules are initialized
# below with fixed settings, whatever the provider's Git configuration says.
if [ -z "$reference" ]; then
    clone_origin
else
    remote_ref=
    case "$reference" in
        refs/heads/*)
            remote_ref=$reference
            git_nohooks check-ref-format "$reference"
            clone_origin --no-checkout
            # The clone already created a local branch for the remote's
            # default branch; -B lets that branch be the requested one.
            branch=${reference#refs/heads/}
            git_nohooks -C "$staging" -c submodule.recurse=false checkout -B "$branch" --track "refs/remotes/origin/$branch"
            ;;
        refs/tags/*)
            remote_ref=$reference
            git_nohooks check-ref-format "$reference"
            clone_origin --no-checkout
            git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach "$reference"
            ;;
        refs/*)
            remote_ref=$reference
            # Pull and merge request refs are not cloned. A validated refs/
            # name cannot be a refspec, and -- stops option parsing.
            git_nohooks check-ref-format "$reference"
            clone_origin --no-checkout
            fetch_origin_ref
            git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach FETCH_HEAD
            ;;
        *)
            case "$reference" in
                *[!0123456789abcdefABCDEF]*) commit= ;;
                *) case "${#reference}" in 40|64) commit=$reference ;; *) commit= ;; esac ;;
            esac
            if [ -n "$commit" ]; then
                clone_origin --no-checkout
                git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach "$commit"
            else
                git_nohooks check-ref-format "refs/heads/$reference"
                clone_origin --branch="$reference"
                if remote_ref=$(git_nohooks -C "$staging" symbolic-ref --quiet HEAD); then
                    :
                elif [ "$?" = 1 ]; then
                    remote_ref=refs/tags/$reference
                else
                    exit 1
                fi
            fi
            ;;
    esac
    if [ -n "$remote_ref" ]; then
        git_nohooks -C "$staging" config --local sshpod.remoteRef "$remote_ref"
    fi
    git_nohooks -C "$staging" config --local sshpod.ref "$reference"
fi

# Submodule paths in reports come from the repository. C0, DEL, C1, Unicode
# bidirectional marks and controls (U+061C, U+200E-U+200F, U+202A-U+202E,
# U+2066-U+2069), and the line and paragraph separators U+2028-U+2029 are
# removed byte by byte, repeatedly so a removal cannot join a new sequence,
# and each path is capped at 256 bytes. Input is NUL-terminated paths;
# output is one sanitized path per line.
sanitize_paths() {
    c1=$(printf '\302[\200-\237]')
    arabic=$(printf '\330\234')
    marks=$(printf '\342\200[\216\217\250-\256]')
    isolate=$(printf '\342\201[\246-\251]')
    LC_ALL=C tr -d '\001-\037\177' | LC_ALL=C tr '\000' '\n' |
        LC_ALL=C sed -e ':a' -e "s/$c1//" -e 'ta' -e "s/$arabic//" -e 'ta' -e "s/$marks//" -e 'ta' -e "s/$isolate//" -e 'ta' |
        LC_ALL=C cut -b 1-256
}

refuse_too_many_submodules() {
    printf '%s\n' 'The repository records more than 256 submodules; sshpod initializes at most 256' >&2
    exit 1
}

# Name the submodules that did not reach their recorded commits, and the
# nested repository whose .gitmodules stopped initialization. URLs and Git
# output are never printed because they may hold credentials or
# repository-controlled text such as tag names.
report_submodule_failure() {
    printf '%s\n' 'Could not initialize Git submodules; check that the provider can access each submodule host, including its known_hosts entry, and that each recorded commit is published' >&2
    sanitize_paths < "$state/missing" > "$state/names"
    head -n 10 "$state/names" | sed 's/^/Submodule not initialized: /' >&2
    if [ "$(wc -l < "$state/names")" -gt 10 ]; then
        printf '%s\n' 'More submodules were not initialized' >&2
    fi
    if [ -e "$state/invalid" ]; then
        level=$state/invalid
    elif [ ! -s "$state/missing" ] && [ -e "$state/failed" ]; then
        level=$state/failed
    else
        exit 1
    fi
    printf 'Could not initialize the submodules inside %s; its .gitmodules file may be invalid\n' "$(sanitize_paths < "$level")" >&2
    exit 1
}

# Publish only a complete checkout: walk the repositories level by level from
# the index, never from Git's human-readable status, and require each gitlink
# at each depth to be checked out at its recorded commit. Paths stay
# NUL-terminated, so any byte except NUL is handled. Only checked-out
# submodules are entered; each one missing is recorded in $state/missing.
verify_submodules() {
    # Arguments: the entry script, then repository directories.
    verify='check=$1
shift
for dir do
    git -c core.hooksPath=/dev/null -C "$dir" ls-files -z --stage > "$SSHPOD_SUBMODULE_STATE/entries" || exit 1
    xargs -0 sh -c "$check" sshpod-verify "$dir" < "$SSHPOD_SUBMODULE_STATE/entries" || exit 1
done'
    # Arguments: a repository directory, then its index entries.
    check='dir=$1
shift
tab=$(printf "\t")
for entry do
    case $entry in
        "160000 "*) ;;
        *) continue ;;
    esac
    commit=${entry#"160000 "}
    commit=${commit%% *}
    path=$dir/${entry#*"$tab"}
    if [ -e "$path/.git" ] && head=$(git -c core.hooksPath=/dev/null -C "$path" rev-parse --verify -q HEAD) && [ "$head" = "$commit" ]; then
        printf "%s\0" "$path" >> "$SSHPOD_SUBMODULE_STATE/next"
    else
        printf "%s\0" "${path#./}" >> "$SSHPOD_SUBMODULE_STATE/missing"
    fi
done'
    printf '.\0' > "$state/level"
    : > "$state/missing"
    while [ -s "$state/level" ]; do
        : > "$state/next"
        if ! (cd -- "$staging" && xargs -0 sh -c "$verify" sshpod-verify "$check" < "$state/level") >/dev/null 2>&1 </dev/null; then
            return 1
        fi
        mv -- "$state/next" "$state/level"
    done
    [ ! -s "$state/missing" ]
}

# Count gitlinks before anything is fetched; a tree without any publishes as
# is. Git quotes a path containing a newline, so each entry is one line;
# core.quotepath=true keeps provider settings from changing that quoting.
entries=$(git_nohooks -c core.quotepath=true -C "$staging" ls-files --stage)
gitlinks=$(printf '%s\n' "$entries" | grep -c '^160000 ' || :)
entries=
if [ "$gitlinks" -gt 0 ]; then
    if [ "$gitlinks" -gt 256 ]; then
        refuse_too_many_submodules
    fi
    if ! git_nohooks -C "$staging" submodule status >/dev/null 2>&1 </dev/null; then
        printf '%s\n' 'The repository .gitmodules file is invalid or does not describe every recorded submodule' >&2
        exit 1
    fi
    # Submodule URLs come from the repository. Local paths, file://, and ext::
    # would let it read provider files or run commands, so only network
    # transports are allowed. The check is differential and fails closed:
    # provider Git must read this local repository through file:// without
    # the allowlist, and refuse it as file:// and as a plain path with it.
    # protocol.file.allow=always shows that the allowlist overrides config.
    allowed=http:https:ssh:git
    local_url=file://$PWD/$staging
    if ! (unset GIT_ALLOW_PROTOCOL; git_nohooks -c protocol.file.allow=always ls-remote -- "$local_url") >/dev/null 2>&1 </dev/null; then
        printf '%s\n' 'sshpod cannot verify protocol restrictions because provider Git could not read a local repository; check Git on the provider' >&2
        exit 1
    fi
    for probe in "$local_url" "$PWD/$staging"; do
        if (GIT_ALLOW_PROTOCOL=$allowed; export GIT_ALLOW_PROTOCOL; git_nohooks -c protocol.file.allow=always ls-remote -- "$probe") >/dev/null 2>&1 </dev/null; then
            printf '%s\n' 'Provider Git does not enforce protocol restrictions; update Git' >&2
            exit 1
        fi
    done
    # Private state shared by the sequential levels below: the running
    # gitlink total and failure records. It is removed before publishing.
    state=$PWD/$staging/.git/sshpod-submodules
    mkdir -- "$state"
    printf '%s\n' "$gitlinks" > "$state/count"
    SSHPOD_SUBMODULE_STATE=$state
    export SSHPOD_SUBMODULE_STATE
    if command -v timeout >/dev/null 2>&1; then
        set -- timeout 1800
    else
        set --
    fi
    printf '%s\n' 'Initializing Git submodules' >&2
    # Each repository level initializes every gitlink it records. A recursive
    # update would honor the provider's submodule.active pathspecs and
    # submodule.<name>.active settings below the top level and skip
    # submodules; an explicit pathspec makes init mark each one active instead.
    # --checkout also overrides update = none, merge, rebase, and !command in
    # .gitmodules, so no repository-defined command runs. Before its fetch,
    # each nested level adds its gitlinks to the total, which may not exceed
    # 256 across all depths, and checks its .gitmodules. Both scripts are
    # fixed text; the only repository value they see is foreach's
    # $displaypath, which is recorded and never executed. The -c settings
    # reach every nested Git command.
    level='count=$(git -c core.quotepath=true ls-files --stage | grep -c "^160000 ") || exit 0
total=$(($(cat "$SSHPOD_SUBMODULE_STATE/count") + count))
if [ "$total" -gt 256 ]; then
    : > "$SSHPOD_SUBMODULE_STATE/limit"
    exit 1
fi
printf "%s\n" "$total" > "$SSHPOD_SUBMODULE_STATE/count"
if ! git submodule status >/dev/null 2>&1; then
    printf "%s" "$displaypath" > "$SSHPOD_SUBMODULE_STATE/invalid"
    exit 1
fi
git submodule update --init --checkout -- . && exit 0
printf "%s" "$displaypath" > "$SSHPOD_SUBMODULE_STATE/failed"
exit 1'
    stage='cd "$1" || exit 1
git -c core.hooksPath=/dev/null -c submodule.recurse=false -c submodule.active=. submodule update --init --checkout -- . || exit 1
exec git -c core.hooksPath=/dev/null -c submodule.recurse=false -c submodule.active=. submodule foreach --quiet --recursive "$2"'
    stage_failed=
    if ! GIT_ALLOW_PROTOCOL=$allowed "$@" sh -c "$stage" sshpod-submodules "$staging" "$level" >/dev/null 2>&1 </dev/null; then
        if [ -e "$state/limit" ]; then
            refuse_too_many_submodules
        fi
        stage_failed=1
    fi
    # Whatever Git reported above, verify the result before publishing.
    if ! verify_submodules || [ -n "$stage_failed" ]; then
        report_submodule_failure
    fi
    rm -r -- "$state"
fi
# Record the published tags so purge can tell whether a local tag was added
# or moved without fetching. A provider without sha256sum records no receipt.
tags=
if [ "$record_ownership" = record ] &&
    list=$(git_nohooks -C "$staging" for-each-ref --sort=refname --format='%(objectname) %(refname)' refs/tags); then
    tags=$(printf '%s' "$list" | sha256sum 2>/dev/null) || tags=
fi
mv -nT -- "$staging" "$destination"
if [ -e "$staging" ]; then
    printf '%s\n' 'Checkout destination became occupied; retry sshpod up' >&2
    exit 1
fi

# Ownership recording is optional. If this provider cannot establish every
# invariant, the clone remains usable without acquiring deletion authority.
# A caller may retain its one-use receipt only on fresh clone success, never
# recover one by discovering a receipt beside an existing checkout.
if [ "$record_ownership" != record ]; then exit 0; fi
if [ -z "$private_parent" ]; then
    printf '%s\n' 'Checkout ownership was not recorded because ~/.local/share/sshpod/workspaces on the provider is writable by group or others; run chmod go-w on it so later clones can be purged' >&2
    exit 0
fi
# Do not make the subshell an `if` or `&&` condition: shells then disable
# errexit inside it, which would let a failed identity check fall through.
set +e
(
    set -eu
    receipt=$(od -An -N16 -tx1 /dev/urandom | tr -d " \n")
    case "$receipt" in *[!0123456789abcdef]*) exit 1 ;; esac
    [ "${#receipt}" -eq 32 ]
    case "$key" in *[!0123456789abcdef]*) exit 1 ;; esac
    [ "${#key}" -eq 64 ]
    parent=${destination%/*}
    home=${parent%/.local/share/sshpod/workspaces}
    [ -n "$home" ] && [ "$parent" = "$home/.local/share/sshpod/workspaces" ] || exit 1
    cwd=$(pwd -P && printf .)
    [ "${cwd%??}" = "$parent" ]
    uid=$(id -u)
    gid=$(id -g -- "$uid")
    mount_id() {
        awk '$1 == "mnt_id:" {print $2; found++} END {if (found != 1) exit 1}' "/proc/self/fdinfo/$1"
    }
    exec 6<"$home"
    mount=$(mount_id 6)
    parent_mode=$(stat -c %a -- "$parent")
    [ "$((0$parent_mode & 18))" -eq 0 ]
    for dir in "$home" "$home/.local" "$home/.local/share" "$home/.local/share/sshpod" "$parent" "$destination"; do
        [ ! -L "$dir" ] && [ -d "$dir" ] || exit 1
        exec 6<"$dir"
        [ "$(mount_id 6)" = "$mount" ]
        [ "$(stat -Lc %u -- /proc/self/fd/6)" = "$uid" ]
        mode=$(stat -Lc %a -- /proc/self/fd/6)
        [ "$((0$mode & 2))" -eq 0 ]
        [ "$((0$mode & 16))" -eq 0 ] || [ "$(stat -Lc %g -- /proc/self/fd/6)" = "$gid" ]
    done
    [ /proc/self/fd/6 -ef /proc/self/fd/7 ]
    owners=.sshpod-owners
    if ! mkdir -m 700 -- "$owners" 2>/dev/null; then
        [ -d "$owners" ] && [ ! -L "$owners" ] || exit 1
    fi
    exec 6<"$owners"
    cd -P -- /proc/self/fd/6
    [ "$(mount_id 6)" = "$mount" ] && [ "$(stat -c '%u:%a' .)" = "$uid:700" ] || exit 1
    # Include birth time so immediate inode recycling cannot turn a new
    # directory into the old checkout. A filesystem without it is ineligible.
    born=$(LC_ALL=C TZ=UTC0 stat -Lc %w -- /proc/self/fd/7)
    # GNU prints - and some other implementations ? when it is unknown.
    case "$born" in [0-9]*) ;; *) exit 1 ;; esac
    identity=$(stat -Lc '%d %i' -- /proc/self/fd/7)
    tags=${tags%% *}
    case "$tags" in *[!0123456789abcdef]*) exit 1 ;; esac
    [ "${#tags}" -eq 64 ]
    # Process arguments are visible to other accounts, so the receipt is
    # never one, and private names carry only its digest.
    digest=$(printf '%s' "$receipt" | sha256sum)
    digest=${digest%% *}
    case "$digest" in *[!0123456789abcdef]*) exit 1 ;; esac
    [ "${#digest}" -eq 64 ]
    record=$(mktemp -- .receipt.XXXXXXXX)
    trap 'rm -f -- "$record"' EXIT
    printf '%s\n' "$receipt" "$identity" "$born" "$tags" >"$record"
    # No-replace publication: a truncated write or interrupted publication
    # cannot expose a usable record. The file remains private outside Git.
    ln -T -- "$record" "$key.$digest"
    ln -fT -- "$record" "$key.current"
    printf '%s\n' "$receipt" >&8
) 2>/dev/null
written=$?
if [ "$written" -eq 0 ]; then exit 0; fi
printf '%s\n' 'Checkout ownership could not be recorded; purge will keep this checkout' >&2
exit 0
