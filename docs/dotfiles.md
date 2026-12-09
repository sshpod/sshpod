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
Git, `/bin/sh`, and `realpath`.

The workspace records the personal setup when its target is first registered.
To opt in for an existing target, add the same block under that provider in
`workspaces.<workspace>.targets` and run `sshpod rebuild <workspace> --provider <provider>`.

sshpod clones the repository to `~/.local/share/sshpod/dotfiles` inside the
container and runs the script from there as the session user. It runs after
`postCreateCommand` and before `postStartCommand`. Fix an installer failure
and rerun `up` to resume. Keep the script idempotent if it can fail partway
through. Use a repository you trust to run as that user.

```sh
sshpod up demo --provider local
sshpod exec demo --provider local -- sh -c 'git -C "$HOME/.local/share/sshpod/dotfiles" status --short'
cargo test --locked --test workspace_session dotfiles::
```
