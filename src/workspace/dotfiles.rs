//! Install operator-selected dotfiles inside the container as its session user.

use anyhow::Result;

use crate::{config::Dotfiles, devcontainer::LifecycleCommand};

use super::source::validate_network_git_source;

// URL and installer are argv. The project lifecycle configuration cannot select them.
const INSTALL: &str = r#"
set -eu
: "${HOME:?the container session user needs a home directory}"
root="$HOME/.local/share/sshpod/dotfiles"
mkdir -p "${root%/*}"
if [ ! -e "$root" ] && [ ! -L "$root" ]; then
    git clone -- "$1" "$root"
fi
if [ -L "$root" ] || [ "$(git -C "$root" config --local --get remote.origin.url)" != "$1" ]; then
    printf '%s\n' 'Existing dotfiles checkout has a different origin or is a symlink' >&2
    exit 1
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

pub(super) fn installer(dotfiles: &Dotfiles) -> Result<LifecycleCommand> {
    validate_network_git_source(&dotfiles.repository)?;
    Ok(LifecycleCommand::Exec(vec![
        "/bin/sh".into(),
        "-c".into(),
        INSTALL.into(),
        "sshpod-dotfiles".into(),
        dotfiles.repository.clone(),
        dotfiles.script().into(),
    ]))
}
