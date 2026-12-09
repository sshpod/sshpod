//! Install operator-selected dotfiles inside the container as its session user.

use crate::{config::Dotfiles, devcontainer::LifecycleCommand};

// URL and installer are argv. The project lifecycle configuration cannot select them.
const INSTALL: &str = r#"
set -eu
: "${HOME:?the container session user needs a home directory}"
root="$HOME/.local/share/sshpod/dotfiles"
mkdir -p "${root%/*}"
if [ -e "$root" ] || [ -L "$root" ]; then
    if [ -L "$root" ] || [ "$(git -C "$root" config --local --get remote.origin.url)" != "$1" ]; then
        printf '%s\n' 'Existing dotfiles checkout has a different origin or is a symlink' >&2
        exit 1
    fi
    if ! git -C "$root" rev-parse --verify --quiet 'HEAD^{commit}' >/dev/null ||
       { [ ! -e "$root/$2" ] && git -C "$root" cat-file -e "HEAD:$2" 2>/dev/null; }; then
        # Preserve anything left by an earlier, non-atomic clone.
        backup=$(mktemp -d "$root.incomplete.XXXXXXXX")
        mv -- "$root" "$backup/checkout"
    fi
fi
if [ ! -e "$root" ]; then
    staging=$(mktemp -d "$root.stage.XXXXXXXX")
    cleanup() {
        if [ -d "$staging" ]; then rm -r -- "$staging"; fi
    }
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    git clone -- "$1" "$staging"
    mv -nT -- "$staging" "$root"
    if [ -e "$staging" ]; then
        printf '%s\n' 'Dotfiles destination became occupied; retry sshpod up' >&2
        exit 1
    fi
    trap - EXIT INT TERM HUP
fi
root=$(realpath "$root")
installer=$(realpath "$root/$2")
case "$installer" in
    "$root"/*) ;;
    *) printf '%s\n' 'Dotfiles installer resolves outside its checkout' >&2; exit 1 ;;
esac
cd "$root"
exec /bin/sh "$installer"
"#;

pub(super) fn installer(dotfiles: &Dotfiles) -> LifecycleCommand {
    LifecycleCommand::Exec(vec![
        "/bin/sh".into(),
        "-c".into(),
        INSTALL.into(),
        "sshpod-dotfiles".into(),
        dotfiles.repository.clone(),
        dotfiles.script().into(),
    ])
}
