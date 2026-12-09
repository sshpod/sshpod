# Session environment overrides

Use `--env` with `sshpod ssh` or `sshpod exec` to set a variable for an
individual session. Give only the name to read its value from the client
process. To keep values out of shell history, use a client variable or a
local `--env-file`.

```sh
sshpod exec demo --provider vm --env APP_MODE=debug -- printenv APP_MODE
sshpod ssh demo --provider vm --env TERM --env-file ./local.env
```

The file uses literal `NAME=VALUE` lines with blank lines and comments starting
with `#`. Values keep their spaces and are passed without shell expansion.
Later files override earlier files. Command-line assignments take precedence
over files and the project's `remoteEnv`. Overrides apply inside the workspace
and to the attach hook of that session. The config file and container creation
settings are unaffected.

Treat environments as readable by processes with access to the session or host
process arguments. Run `cargo test --locked --test workspace_session session_env::`
to check that overrides work on both transports and stay out of saved settings.
