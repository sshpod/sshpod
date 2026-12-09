# Called with the provider checkout parent as cwd and all inputs as arguments.
set -eu
umask 077
key=$1
repo=$2
destination=$3
reference=$4
prefix=".sshpod-checkout-$key"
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
if [ -z "$reference" ]; then
    git clone --progress -- "$repo" "$staging"
else
    case "$reference" in
        refs/heads/*)
            git check-ref-format "$reference"
            git clone --progress --no-checkout -- "$repo" "$staging"
            git -C "$staging" checkout --track "refs/remotes/origin/${reference#refs/heads/}"
            ;;
        refs/tags/*)
            git check-ref-format "$reference"
            git clone --progress --no-checkout -- "$repo" "$staging"
            git -C "$staging" checkout --detach "$reference"
            ;;
        *)
            case "$reference" in
                *[!0123456789abcdefABCDEF]*) commit= ;;
                *) case "${#reference}" in 40|64) commit=$reference ;; *) commit= ;; esac ;;
            esac
            if [ -n "$commit" ]; then
                git clone --progress --no-checkout -- "$repo" "$staging"
                git -C "$staging" checkout --detach "$commit"
            else
                git check-ref-format "refs/heads/$reference"
                git clone --progress --branch="$reference" -- "$repo" "$staging"
            fi
            ;;
    esac
    git -C "$staging" config --local sshpod.ref "$reference"
fi
mv -nT -- "$staging" "$destination"
if [ -e "$staging" ]; then
    printf '%s\n' 'Remote checkout destination became occupied; retry sshpod up' >&2
    exit 1
fi
