# Personal dotfiles

Add a `dotfiles` section to your own sshpod `config.yaml` to bootstrap new
workspaces from a personal Git repository.

```yaml
dotfiles:
  repository: https://github.com/example/dotfiles.git
  script: bootstrap/setup.sh
```

The script defaults to `install.sh`. Use a POSIX shell script, with the path
relative to the dotfiles checkout. For example, your script can run
`chezmoi init --apply` using chezmoi installed by the project. The image needs
Git, `/bin/sh`, `realpath`, `mktemp`, and `mv -nT`.

New workspace targets record whether they inherit your global dotfiles settings.
Changes to those settings apply the next time an inherited installer runs. For
an existing workspace, put the same block under
`targetOptions.<workspace>.<provider>.dotfiles` and rebuild. For a Compose target,
use its documented replacement workflow. Subscribe an existing target to global
settings with `targetOptions.<workspace>.<provider>.inheritDotfiles: true`.

sshpod clones the repository to `~/.local/share/sshpod/dotfiles` inside the
container and runs the script from there as the session user. It runs after
`postCreateCommand` and before `postStartCommand`. Unless `userEnvProbe` is
`none`, sshpod probes the user environment again after the installer, so
`postStartCommand` and `postAttachCommand` see `PATH` entries and variables
from startup files it installed. See
[the user environment probe](session-environment.md#user-environment-probe).
Fix an installer failure and rerun `up` to resume. A clone is published only after Git completes.
Incomplete checkouts from previous builds are preserved under a sibling
`dotfiles.incomplete.*` directory before retrying. Keep the installer idempotent
if it can fail partway through. Use a repository you trust to run as that user.

```sh
sshpod up demo --provider local
sshpod exec demo --provider local -- sh -c 'git -C "$HOME/.local/share/sshpod/dotfiles" status --short'
cargo test --locked --test workspace_session dotfiles::
```
