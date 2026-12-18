# Run as the workspace user with the verified bind mount as the working directory.
set -eu
# Git index status letters are ASCII; locale collation can put H in [a-z].
LC_ALL=C
export LC_ALL
die() {
    printf '%s\n' "$1" >&2
    exit 1
}

# Avoid redirecting worktree/index operations through inherited Git variables.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_NAMESPACE
unset GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
export GIT_NO_REPLACE_OBJECTS=1
command -v git >/dev/null || die 'Install Git in the workspace image to use sshpod pull.'
[ "$(pwd -P)" = "$1" ] && [ -d .git ] && [ ! -L .git ] ||
    die 'The verified checkout mount must contain a standalone Git repository.'
[ "$(git rev-parse --show-toplevel)" = "$1" ] &&
    [ "$(git rev-parse --absolute-git-dir)" = "$1/.git" ] &&
    [ "$(git rev-parse --path-format=absolute --git-common-dir)" = "$1/.git" ] ||
    die 'Git resolved a different checkout or metadata directory.'

umask 077
lock=.git/sshpod-pull.lock
if ! mkdir "$lock" 2>/dev/null; then
    [ -d "$lock" ] ||
        die 'Cannot lock the checkout for sshpod pull: .git/sshpod-pull.lock could not be created. Check the permissions of the .git directory in the checkout.'
    die 'Cannot lock the checkout for sshpod pull. Another pull may be active. If none is, an interrupted pull left the empty directory .git/sshpod-pull.lock in the checkout: remove it and pull again.'
fi
private_ref=
cleanup() {
    if [ -n "$private_ref" ]; then
        git update-ref -d "$private_ref" ||
            printf '%s\n' 'Could not remove the temporary sshpod pull ref.' >&2
    fi
    if [ -n "${scratch:-}" ]; then
        rmdir "$scratch" || printf '%s\n' 'Could not remove the temporary sshpod pull directory.' >&2
    fi
    rmdir "$lock" || printf '%s\n' 'Could not remove the sshpod pull lock.' >&2
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
# dash skips the EXIT trap when an untrapped signal ends it. PIPE arrives when
# the client is gone and a message cannot be written.
trap 'exit 141' PIPE

origin_matches() {
    # Preserve trailing newlines so empty or duplicate values cannot match.
    actual=$(git config --get-all remote.origin.url && printf '.') &&
        [ "$actual" = "$(printf '%s\n.' "$expected")" ]
}
# Whether Git reaches the upstream over SSH, after any insteadOf rewrite,
# by Git's own rules. Git refuses rsync: outright. A URL with :// anywhere
# names its protocol before it. A remote helper is a scheme-like word, which
# starts with a letter or digit, followed by :: at the start. Anything else
# with a colon before its first slash is the scp-like host:path form, a
# bracketed IPv6 host included. Only the first URL of the remote is fetched.
# A helper configured for the remote takes the fetch whatever the URL says.
ssh_remote() {
    [ -z "$(git config --get "remote.$remote.vcs" 2>/dev/null)" ] || return 1
    url=${remote_urls%%"
"*}
    case "$url" in
        rsync:*) return 1 ;;
        ssh://* | git+ssh://* | ssh+git://*) return 0 ;;
        *://*) return 1 ;;
        *::*)
            case "${url%%::*}" in
                [!A-Za-z0-9]* | *[!A-Za-z0-9+.-]*) ;;
                *) return 1 ;;
            esac ;;
    esac
    case "$url" in
        *:*) case "${url%%:*}" in */*) return 1 ;; *) return 0 ;; esac ;;
        *) return 1 ;;
    esac
}
clean_checkout() {
    for state in MERGE_HEAD CHERRY_PICK_HEAD REVERT_HEAD rebase-merge rebase-apply sequencer BISECT_START; do
        [ ! -e ".git/$state" ] || return 1
    done
    entries=$(git ls-files -v) || return 1
    # These flags can hide changes from status.
    case "
$entries" in
        *'
'[a-zS]' '*) return 1 ;;
    esac
    changes=$(git -c core.fsmonitor=false --no-optional-locks status --porcelain=v1 \
        --untracked-files=all --ignore-submodules=none) &&
        [ -z "$changes" ]
}

# Keep the expected URL in a variable so it never appears in diagnostics.
expected=$2
origin_matches || die 'Checkout origin does not match the configured Git URL.'
branch=$(git symbolic-ref --quiet HEAD) || die 'The checkout is detached. Switch to a branch with an upstream.'
head=$(git rev-parse --verify HEAD) || die 'The checkout has no current commit.'
case "$branch" in refs/heads/*) ;; *) die 'HEAD must point to a local branch.' ;; esac
branch_name=${branch#refs/heads/}
remote_key=branch.$branch_name.remote
merge_key=branch.$branch_name.merge
remote=$(git config --get-all "$remote_key") &&
    merge=$(git config --get-all "$merge_key") &&
    git check-ref-format "$merge" &&
    remote_urls=$(git remote get-url --all -- "$remote" 2>/dev/null) ||
    die 'Configure one upstream branch on a Git remote for the current branch.'
case "$merge" in refs/heads/*) ;; *) die 'The upstream must be a branch.' ;; esac
record=${3:-}
if [ -n "$record" ]; then
    [ "$branch_name" = "$record" ] && [ "$remote" = origin ] && [ "$merge" = "$branch" ] ||
        die 'Switch to the branch named by --ref and configure its same-named upstream on origin first.'
    [ "$remote_urls" = "$(git remote get-url -- origin 2>/dev/null)" ] ||
        die 'Recording a workspace ref requires a single origin URL.'
fi
clean_checkout || die 'The checkout is dirty or a Git operation is in progress. Finish it before pulling.'

# Isolate the fetched commit from other processes that write FETCH_HEAD or
# remote-tracking refs. Git can still update its normal tracking ref.
scratch=$(mktemp -d .git/sshpod-pull.XXXXXXXX)
private_ref=refs/sshpod/${scratch##*/}
git -c core.hooksPath=/dev/null fetch --no-tags --no-write-fetch-head \
    --no-recurse-submodules -- "$remote" "$merge:$private_ref" >/dev/null 2>&1 || {
    if ssh_remote && [ -z "${SSH_AUTH_SOCK:-}" ]; then
        die 'Could not fetch the upstream branch. The remote uses SSH and no SSH agent was forwarded to this pull. Run sshpod pull again with --forward-agent, or check the remote and the SSH keys inside the workspace.'
    fi
    die 'Could not fetch the upstream branch. Check the remote and Git credentials inside the workspace.'
}
next=$(git rev-parse --verify "$private_ref^{commit}") || die 'The fetched branch has no commit.'

advance=no
if ! git merge-base --is-ancestor "$next" "$head"; then
    git merge-base --is-ancestor "$head" "$next" ||
        die 'The checkout has diverged from its upstream. Merge or rebase it manually.'
    advance=yes
fi
[ "$(git symbolic-ref --quiet HEAD)" = "$branch" ] &&
    [ "$(git rev-parse --verify HEAD)" = "$head" ] &&
    [ "$(git config --get-all "$remote_key")" = "$remote" ] &&
    [ "$(git config --get-all "$merge_key")" = "$merge" ] &&
    [ "$(git remote get-url --all -- "$remote" 2>/dev/null)" = "$remote_urls" ] &&
    origin_matches && clean_checkout ||
    die 'The checkout changed during fetch. Inspect your work before retrying.'

if [ "$advance" = no ]; then
    printf '%s\n' 'The workspace already contains the upstream commit.'
else
    # Keep Git's index/worktree overwrite checks active, including ignored paths.
    git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c submodule.recurse=false \
        merge --ff-only --no-autostash --no-overwrite-ignore "$next" || exit $?
fi
if [ -n "$record" ]; then
    [ "$(git symbolic-ref --quiet HEAD)" = "$branch" ] &&
        [ "$(git config --get-all "$remote_key")" = "$remote" ] &&
        [ "$(git config --get-all "$merge_key")" = "$merge" ] &&
        origin_matches ||
        die 'The checkout changed before recording its ref.'
    # Publish the typed ref first. Until sshpod.ref changes, status accepts
    # this value only if it matches the previous record.
    git config --local --replace-all sshpod.remoteRef "$branch" ||
        die 'Could not record the origin branch in the checkout.'
    git config --local --replace-all sshpod.ref "$record" ||
        die 'Could not record the new workspace ref in the checkout.'
fi
