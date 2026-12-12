# Called with the provider checkout parent as cwd and all inputs as arguments.
set -eu
umask 077
key=$1
repo=$2
destination=$3
reference=$4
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
# A provider lock prevents two clients from cleaning or publishing the same checkout.
if [ -L "$prefix.lock" ]; then
    printf '%s\n' 'Refusing a symbolic link at the checkout lock' >&2
    exit 1
fi
exec 9>>"$prefix.lock"
flock -n 9 || { printf '%s\n' 'Another sshpod clone is active for this checkout' >&2; exit 1; }
if [ -e "$destination" ] || [ -L "$destination" ]; then
    printf '%s\n' 'Remote checkout destination became occupied; retry sshpod up' >&2
    exit 1
fi
for abandoned in "$prefix".stage.*; do
    if [ -d "$abandoned" ] && [ ! -L "$abandoned" ]; then
        rm -r -- "$abandoned"
    fi
done
staging=$(mktemp -d "$prefix.stage.XXXXXXXX")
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
    git_nohooks clone --progress --no-recurse-submodules -- "$repo" "$staging"
else
    case "$reference" in
        refs/heads/*)
            git_nohooks check-ref-format "$reference"
            git_nohooks clone --progress --no-recurse-submodules --no-checkout -- "$repo" "$staging"
            # The clone already created a local branch for the remote's
            # default branch; -B lets that branch be the requested one.
            branch=${reference#refs/heads/}
            git_nohooks -C "$staging" -c submodule.recurse=false checkout -B "$branch" --track "refs/remotes/origin/$branch"
            ;;
        refs/tags/*)
            git_nohooks check-ref-format "$reference"
            git_nohooks clone --progress --no-recurse-submodules --no-checkout -- "$repo" "$staging"
            git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach "$reference"
            ;;
        refs/*)
            # Pull and merge request refs are not cloned. A validated refs/
            # name cannot be a refspec, and -- stops option parsing.
            git_nohooks check-ref-format "$reference"
            git_nohooks clone --progress --no-recurse-submodules --no-checkout -- "$repo" "$staging"
            git_nohooks -C "$staging" fetch --no-tags -- origin "$reference"
            git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach FETCH_HEAD
            ;;
        *)
            case "$reference" in
                *[!0123456789abcdefABCDEF]*) commit= ;;
                *) case "${#reference}" in 40|64) commit=$reference ;; *) commit= ;; esac ;;
            esac
            if [ -n "$commit" ]; then
                git_nohooks clone --progress --no-recurse-submodules --no-checkout -- "$repo" "$staging"
                git_nohooks -C "$staging" -c submodule.recurse=false checkout --detach "$commit"
            else
                git_nohooks check-ref-format "refs/heads/$reference"
                git_nohooks clone --progress --no-recurse-submodules --branch="$reference" -- "$repo" "$staging"
            fi
            ;;
    esac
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
mv -nT -- "$staging" "$destination"
if [ -e "$staging" ]; then
    printf '%s\n' 'Remote checkout destination became occupied; retry sshpod up' >&2
    exit 1
fi
