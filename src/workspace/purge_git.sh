# The caller verifies ownership and exclusivity separately and bounds the whole
# operation. The arguments are the absolute path of the verified checkout and
# the digest of its tags recorded at creation.
# Only a fixed classification crosses the transport, never config or Git output.
# The caller passes a PATH of absolute entries that holds every tool used here.
exec 2>/dev/null </dev/null
LC_ALL=C
export PATH LC_ALL
(
    set -eu
    umask 077
    ulimit -f 32768
    root=$1
    published_tags=$2
    case "$root" in /*) ;; *) exit 2 ;; esac
    case "$published_tags" in *[!0123456789abcdef]*) exit 2 ;; esac
    [ "${#published_tags}" -eq 64 ] || exit 2
    meta=$root/.git
    uid=$(id -u)
    for dir in "$root" "$meta" "$meta/objects" "$meta/refs"; do
        [ ! -L "$dir" ] && [ -d "$dir" ] && [ "$(stat -c %u -- "$dir")" = "$uid" ] || exit 2
    done
    for item in HEAD index config; do
        [ ! -L "$meta/$item" ] && [ -f "$meta/$item" ] || exit 2
    done
    # Do not follow a gitfile, a common directory, alternates or a submodule.
    # A clean parent cannot establish publication inside a nested repository.
    for item in commondir config.worktree worktrees modules shallow info/grafts objects/info/alternates \
        MERGE_HEAD CHERRY_PICK_HEAD REVERT_HEAD rebase-merge rebase-apply sequencer; do
        [ ! -e "$meta/$item" ] && [ ! -L "$meta/$item" ] || exit 2
    done
    [ ! -e "$root/.gitmodules" ] && [ ! -L "$root/.gitmodules" ] || exit 2
    # Unknown state files and pseudo-refs may name unpublished commits.
    for entry in "$meta"/* "$meta"/.[!.]* "$meta"/..?*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        case ${entry##*/} in
            HEAD|config|description|hooks|info|objects|refs|logs|packed-refs|index|\
            ORIG_HEAD|FETCH_HEAD|COMMIT_EDITMSG|branches) ;;
            *) exit 2 ;;
        esac
    done
    # Local attributes take precedence over the checkout's own and could make
    # the private view hide an edit; their effect is not reproduced.
    [ ! -L "$meta/info/attributes" ] && [ ! -s "$meta/info/attributes" ] || exit 2
    state=$(mktemp -d -- /tmp/sshpod-git.XXXXXXXXXX)
    trap 'rm -rf -- "$state"' EXIT
    trap 'exit 2' HUP INT TERM
    cd -- "$state"
    view=$state/view
    mkdir -- "$view"
    git_view() {
        env -i PATH="$PATH" LC_ALL=C HOME="$state" GIT_DIR="$view" GIT_WORK_TREE="$root" \
            GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1 \
            GIT_OPTIONAL_LOCKS=0 GIT_TERMINAL_PROMPT=0 GIT_NO_REPLACE_OBJECTS=1 \
            GIT_ALLOW_PROTOCOL= GIT_NO_LAZY_FETCH=1 \
            git --no-pager -c core.hooksPath=/dev/null -c core.fsmonitor=false \
                -c core.untrackedCache=false -c core.fileMode=true -c core.bare=false "$@" \
                2>"$state/diagnostic" || return 2
        # Some incomplete directory scans only warn; they are not clean.
        [ ! -s "$state/diagnostic" ]
    }
    # Validate a private snapshot, not the file Git might reopen after a
    # check. Even the config parser runs outside the repository. Promote
    # only a fully checked snapshot into the private Git directory.
    cp -- "$meta/config" snapshot
    # Key names cannot contain a line break, so one key per line is exact
    # and needs no NUL-aware grep.
    git_view config --file "$state/snapshot" --no-includes --name-only --list >keys
    allowed='^(core\.(repositoryformatversion|filemode|bare|logallrefupdates)|remote\.origin\.(url|fetch)|branch\.[A-Za-z0-9_./-]+\.(remote|merge)|sshpod\.(ref|remoteref))$'
    if grep -Ev -- "$allowed" keys >/dev/null; then exit 2; else [ "$?" = 1 ]; fi
    mv -- snapshot "$view/config"
    # Only ordinary files-backed SHA-1 clones are supported. Copy the index
    # and HEAD; never let Git update checkout metadata or read live config.
    cp -- "$meta/HEAD" "$meta/index" "$view/"
    if [ -e "$meta/packed-refs" ] || [ -L "$meta/packed-refs" ]; then
        [ ! -L "$meta/packed-refs" ] && [ -f "$meta/packed-refs" ] || exit 2
        cp -- "$meta/packed-refs" "$view/"
    fi
    ln -s -- "$meta/refs" "$view/refs"
    ln -s -- "$meta/objects" "$view/objects"
    # Reflogs and ORIG_HEAD keep commits recoverable after a reset or rebase.
    # Git does not enumerate reflogs through a linked directory, so the view
    # gets a copy that holds nothing but directories and files.
    if [ -e "$meta/logs" ] || [ -L "$meta/logs" ]; then
        [ ! -L "$meta/logs" ] && [ -d "$meta/logs" ] || exit 2
        [ -z "$(find "$meta/logs" ! -type d ! -type f -print)" ] || exit 2
        cp -R -- "$meta/logs" "$view/logs"
    fi
    : >recoverable
    for pseudo in ORIG_HEAD FETCH_HEAD; do
        if [ -e "$meta/$pseudo" ] || [ -L "$meta/$pseudo" ]; then
            [ ! -L "$meta/$pseudo" ] && [ -f "$meta/$pseudo" ] || exit 2
            # Each line starts with a full object name; anything else is unknown.
            if grep -Ev '^[0-9a-f]{40}([[:space:]]|$)' "$meta/$pseudo" >/dev/null; then
                exit 2
            else
                [ "$?" = 1 ]
            fi
            cut -c1-40 "$meta/$pseudo" >>recoverable
        fi
    done
    git_view symbolic-ref -q HEAD >head || exit 2
    git_view rev-parse --verify 'HEAD^{commit}' >commit
    # A staged deletion can hide a gitlink from ls-files. Rebuilding the
    # index from HEAD would then hide work inside its former directory.
    git_view ls-tree -r HEAD >tree
    if grep '^160000 ' tree >/dev/null; then exit 2; else [ "$?" = 1 ]; fi
    # Git quotes line breaks in this (non-NUL) protocol. Only ordinary
    # tracked files, executable files and symlinks at stage zero qualify.
    # Lowercase or S marks entries whose local changes might be hidden.
    git_view ls-files -v --stage >entries
    if grep -Ev '^H (100644|100755|120000) [0-9a-f]{40} 0[[:space:]]' entries >/dev/null; then
        exit 2
    else
        [ "$?" = 1 ]
    fi
    git_view for-each-ref --format='%(upstream) %(upstream:track,nobracket)' refs/heads >branches
    [ -s branches ] || exit 2
    while IFS= read -r line; do
        case "$line" in
            "refs/remotes/"*" "|"refs/remotes/"*" behind "*) ;;
            *) exit 42 ;;
        esac
    done <branches
    git_view for-each-ref --format='%(objectname)' refs/stash >stash
    [ ! -s stash ] || exit 42
    commits=$(cat recoverable) || exit 2
    # Unquoted on purpose: one validated object name per word.
    git_view rev-list -n1 --all --reflog $commits --not --remotes >unpublished
    [ ! -s unpublished ] || exit 42
    # Tags cannot be traced to a remote offline. Any change since the clone
    # may be the only copy of a tag name, message or signature.
    tags=$(git_view for-each-ref --sort=refname --format='%(objectname) %(refname)' refs/tags)
    digest=$(printf '%s' "$tags" | sha256sum)
    [ "${digest%% *}" = "$published_tags" ] || exit 42
    git_view diff-index --cached --name-only --no-ext-diff --no-textconv HEAD -- >staged
    [ ! -s staged ] || exit 42
    # Rebuild only the private index, so stale stat or fsmonitor bits cannot
    # hide edited files. The index and worktree in the checkout are untouched.
    rm -- "$view/index"
    git_view read-tree HEAD
    git_view status --porcelain=v1 -z --ignored --untracked-files=all --ignore-submodules=all >changes
    [ ! -s changes ] || exit 42
) >/dev/null
case $? in
    0) printf '%s\n' clean ;;
    42) printf '%s\n' risk ;;
    *) printf '%s\n' unverifiable ;;
esac
