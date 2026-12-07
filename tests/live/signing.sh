# Run inside the disposable container, under its own temporary ssh-agent.
set -eu
dir=$(mktemp -d)
trap 'rm -rf -- "$dir"' EXIT
cd "$dir"
ssh-keygen -q -t ed25519 -N '' -f key
ssh-add key
rm key
printf 'fixture@example.invalid %s\n' "$(cat key.pub)" > signers

export GIT_AUTHOR_NAME=Fixture GIT_AUTHOR_EMAIL=fixture@example.invalid
export GIT_COMMITTER_NAME=Fixture GIT_COMMITTER_EMAIL=fixture@example.invalid
git init -q
for key in "$(cat key.pub)" "$dir/key.pub"; do
    git -c gpg.format=ssh -c user.signingkey="$key" commit -q -S --allow-empty -m fixture
    git -c gpg.ssh.allowedSignersFile="$dir/signers" verify-commit HEAD
    if env -u SSH_AUTH_SOCK git -c gpg.format=ssh -c user.signingkey="$key" commit -q -S --allow-empty -m unagented; then
        echo 'Unexpected signing success without the temporary agent' >&2
        exit 1
    fi
done
