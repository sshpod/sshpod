# Earlier providers have no ownership receipts. Once a publisher has recorded
# one, register independent clients before allowing them to use this directory.
# The client's receipt arrives on stdin; private names carry only its digest.
set -eu
parent=$1 key=$2 leaf=$3 origin=$4 reference=$5
token=
IFS= read -r token || [ -z "$token" ]
cd -P -- "$parent"
unverified() {
    echo "Could not verify checkout ownership; check provider permissions and stat support" >&2
    exit 1
}
# A failed pathname test cannot distinguish absence from denied access.
# Only a successful directory listing can establish a legacy checkout.
lock=.sshpod-checkout-$key.lock
locked=$(find . -maxdepth 1 -name "$lock" -print) || unverified
# Publication exposes the leaf just before recording it. Always synchronize
# with a publisher, even when its receipt is not visible yet.
if [ -n "$locked" ]; then
    [ -f "$lock" ] && [ ! -L "$lock" ] || unverified
    exec 9<"$lock"
    flock -n 9 || { echo "Checkout is busy; retry sshpod up" >&2; exit 1; }
fi
[ -d "$leaf" ] && [ ! -L "$leaf" ] || exit 1
owners=$(find . -maxdepth 1 -name .sshpod-owners -print) || unverified
[ -n "$owners" ] || exit 0
[ -d "$owners" ] && [ ! -L "$owners" ] && [ -x "$owners" ] || unverified
[ "$(stat -c '%u:%a' -- "$owners")" = "$(id -u):700" ] || unverified
quarantine=$(find "$owners" -maxdepth 1 -name "$key.*.tree" -print) || unverified
if [ -n "$quarantine" ]; then
    echo "Pending checkout purge; finish sshpod delete --purge before starting" >&2
    exit 1
fi
current=$(find "$owners" -maxdepth 1 -name "$key.current" -print) || unverified
[ -n "$current" ] || exit 0
[ -n "$locked" ] && [ -f "$current" ] && [ ! -L "$current" ] || unverified
[ "$(stat -c '%u:%a' -- "$current")" = "$(id -u):600" ] || unverified
# The client checked this checkout before the lock. Check again under it, so
# only a client that will use the checkout revokes the publisher's exclusivity.
changed() {
    echo "Remote checkout changed while it was checked; retry sshpod up" >&2
    exit 1
}
git_checkout() {
    git -c core.hooksPath=/dev/null -C "$leaf" "$@"
}
[ "$(git_checkout rev-parse --show-toplevel)" = "$PWD/$leaf" ] || changed
[ "$(git_checkout config --get remote.origin.url)" = "$origin" ] || changed
if recorded=$(git_checkout config --local --get sshpod.ref); then
    [ "$recorded" = "$reference" ] || changed
else
    [ "$?" = 1 ] && [ -z "$reference" ] || changed
fi
# Only the directory instance the receipt names can lose its exclusivity; a
# same-origin replacement at this name was never the publisher's checkout.
identity=$(stat -c '%d %i' -- "$leaf") || unverified
born=$(LC_ALL=C TZ=UTC0 stat -c %w -- "$leaf") || unverified
cd -P -- "$owners" || unverified
{ IFS= read -r publisher && IFS= read -r published && IFS= read -r published_born; } <"$key.current" || unverified
case "$publisher" in *[!0-9a-f]*|'') unverified ;; esac
[ "${#publisher}" = 32 ] || unverified
digest=$(printf '%s' "$publisher" | sha256sum)
digest=${digest%% *}
[ "$key.current" -ef "$key.$digest" ] || unverified
for value in "$identity" "$published"; do
    printf '%s\n' "$value" | grep -Eq '^[0-9]+ [0-9]+$' || unverified
done
for value in "$born" "$published_born"; do
    case "$value" in [0-9]*-*-*' '*:*:*' '+0000) ;; *) unverified ;; esac
done
if [ "$published" != "$identity" ] || [ "$published_born" != "$born" ]; then exit 0; fi
if [ "$publisher" != "$token" ]; then
    if [ ! -e "$key.$digest.shared" ]; then
        ln -T -- "$key.current" "$key.$digest.shared" 2>/dev/null || {
            echo "Could not record shared checkout use" >&2; exit 1;
        }
    fi
    # A lost marker would restore the publisher's authority after a crash, so
    # reuse is acknowledged only once the marker is durable.
    sync -- "$key.$digest.shared" . || {
        echo "Could not record shared checkout use durably" >&2; exit 1;
    }
fi
