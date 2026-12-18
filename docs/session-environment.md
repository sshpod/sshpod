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

Values reach Podman through a private environment file, never through its
process arguments or environment, for the attach hook and for local sessions.
On an SSH provider, the interactive session itself still passes values as
process arguments because the session owns stdin, so other users on the client
or provider can read them while it runs. A multi-line value, a value over
32 KiB, or one whose line would exceed Podman's 64 KiB limit stays an argument
on every provider, and sshpod names the variable in a warning. Without a
controlling terminal, the attach hook on an SSH provider requires
non-interactive SSH authentication. See the README's Dev Container support
notes for details.

A [recovery session](../README.md#recovery-sessions) (`--recover` with an
invalid configuration) applies the same overrides and ignores the same
workspace variables, but no `remoteEnv` and no probed values. The container's
own environment remains, including names that `remoteEnv: null` would
remove.

Run `cargo test --locked --test workspace_session session_env::` to check that
overrides work on both transports and stay out of saved settings.

## Git identity

**sshpod checks identity once, at session start in the workspace folder.**
A name or email injected at that point overrides Git configuration files for
the rest of the session, including in nested and other repositories, after
switching branches with conditional includes, and after later configuration
edits. Shell startup files can further change the environment.

Pass `--git-identity` on each `sshpod ssh` (including `--start`) or
`sshpod exec` invocation that should use the client’s identity. With the flag
off, sshpod skips both identity reads and probes. The client reads its XDG and
home global Git configuration, with includes and Git's usual last-value
precedence, or the file selected by `GIT_CONFIG_GLOBAL`. Use absolute paths for
`HOME`, `XDG_CONFIG_HOME`, and `GIT_CONFIG_GLOBAL`. The client read runs from
`/` and could read repository configuration only if `/` itself were a Git
repository trusted by Git (on normal systems, it is not). sshpod refuses
the read if `/.git` exists and excludes client system settings and the SSH
host’s identity. Missing keys contribute nothing.
Present values must be valid UTF-8, at most 4096 bytes, with a non-whitespace
character and no controls, line separators, or bidi formatting controls. The combined
Git response for these two keys, including overridden entries, is limited to 64 KiB.

When the client supplies either field, sshpod runs a read-only check as the
session user with the session environment and `SSH_AUTH_SOCK` removed, after `postAttachCommand`
for a shell. Exec skips that hook. The check uses the workspace’s effective
system, global, repository, worktree, and included Git configuration.
One Git query checks both key names. An empty configured value counts as
present. If the session user cannot read the selected global or system Git
configuration, or traverse its parent directories, the check fails.
For its client and container reads, sshpod clears `GIT_CONFIG` and Git tracing variables, including `GIT_TRACE`.
It disables all three Trace2 output targets, including destinations set in Git
configuration files. Git commands you run later use your own tracing settings.
The container needs Git with environment configuration support, readable
`/proc/$$/environ`, `/bin/sh`, `setsid`, and `timeout -s TERM`.

Only missing keys with client values enter the final session through
`GIT_CONFIG_COUNT` and indexed key/value pairs. If injection is needed,
existing or explicitly removed `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_*`,
`GIT_CONFIG_VALUE_*`, or `GIT_CONFIG_PARAMETERS` cause the session to fail.
Set the missing identity in the container or omit the flag. Git applies its
usual `author.*`, `committer.*`, `GIT_AUTHOR_*`, and `GIT_COMMITTER_*` rules.

The provider receives the injected identity. Local sessions use a private
environment file. On SSH providers these values are visible in client and
provider process arguments. With verbose SSH options such as `sshArgs: ["-v"]`,
OpenSSH may print the remote command, including the injected values.
Startup, hooks, builds, editor connections and
sshd sessions receive no overlay. sshpod never writes Git configuration or
sets `gpg.ssh.program`. Signing remains under your control.

## User environment probe

Profile scripts often add `PATH` entries and variables for version managers
and toolchains. `userEnvProbe` makes them visible to commands sshpod runs:

| Value | Shell started for the probe |
| --- | --- |
| `loginInteractiveShell` (default) | `-l -i` |
| `loginShell` | `-l` |
| `interactiveShell` | `-i` |
| `none` | No probe |

An omitted property uses the default; an explicit `null` is rejected. `sshpod
check` prints the effective value and its source, for example
`userEnvProbe: loginInteractiveShell (default)`, without running the probe.
A `userEnvProbe` in image metadata is not read yet.

### When the probe runs

sshpod probes at most once per operation and shares the result with every hook
of that operation. `up`, `rebuild`, and `ssh --start` probe before the first
container hook that launches a command, and probe again after the dotfiles
installer so `postStartCommand` and `postAttachCommand` see the startup files
it installed. A hook that launches nothing, such as an empty parallel object
`{}`, does not probe. `ssh --start` reuses the startup probe for
`postAttachCommand` when the provider name and record, container, user, and
mode are unchanged. On a local provider, `sshpod exec` and `sshpod ssh` probe
once per session. On an SSH provider, `sshpod ssh` probes only for a
`postAttachCommand` that launches a command, and `sshpod exec` never probes.
`check`, `status`, `down`, `delete`, `initializeCommand`, `ssh-proxy`, and
diagnostic commands never probe.

The probe runs inside the workspace container as the session user, through
`podman exec` with closed stdin, no TTY, and only the container's own
environment: `remoteEnv`, session overrides, and earlier probes are not
passed in. A fixed script resolves the user's UID with `id -u`, reads the
login shell for that UID from the container's `/etc/passwd` (an absent,
empty, or relative entry uses `/bin/sh`), starts it with the flags above, and
runs
`/bin/sh -c 'printf ...; env -0'` between two markers, so output from startup
files is ignored. The image needs `env -0`, `id`, and `/bin/sh`. Startup files
that ask for input, wait on a terminal, or exit early make the probe fail.

The capture is limited to 1 MiB of output and 30 seconds. In the container,
the whole script, the UID and passwd lookups included, runs under
`timeout -k 5 30`, which sends `KILL` five seconds after `TERM` so a startup
process that ignores `TERM` still ends. Where `timeout` lacks `-k` it uses
`timeout 30`, and where `timeout` does not work there is no in-container
limit. Over SSH, stopping the client does not always stop the remote
`podman exec`, which the in-container time limit then ends. The script
assigns no shell variable before starting the login shell, so container
variables such as `login` or `uid` reach it unchanged.

### Effective environment

From lowest to highest precedence:

1. The container's environment, which `podman exec` inherits
2. The probe's variables
3. The project's `remoteEnv`, where `null` removes a variable
4. Session `--env-file` files, then `--env` assignments

`SSHPOD`, `SSHPOD_WORKSPACE_ID`, `SSHPOD_WORKSPACE_UID`, and
`REMOTE_CONTAINERS` always keep the container's values. sshpod ignores a
`remoteEnv` or session setting for one of them and names it in a warning.
The probe overlays the container's environment, so a startup file that
`unset`s a container variable does not remove it.

sshpod keeps only probe records whose name is a shell identifier
(`[A-Za-z_][A-Za-z0-9_]*`) and that are valid UTF-8. That drops exported bash
functions such as `BASH_FUNC_name%%`. A later duplicate wins. Values keep `=`,
spaces, and empty strings. `PWD`, `OLDPWD`, `SHLVL`, and `_` describe the probe
process and are dropped, as are the four sshpod variables above.

Probe values reach commands only through the private environment file. A
value that would have to become a process argument (a line break or NUL, over
32 KiB, or a line over Podman's limit) is dropped. Debug logging lists up to
twelve dropped variable names with the reason, never their values.

On an SSH provider, a hook's private environment travels on the provider's
stdin and may hold at most 1 MiB. If the probe's variables would push a hook
past that limit, an explicit mode fails the operation with a `userEnvProbe`
error and leaves the hook pending, and the default mode warns and runs that
hook without the probed environment.

### SSH sessions

On an SSH provider, a session passes its values as process arguments, so probe
values are never added to it. `postAttachCommand` still receives them through
the private file. The interactive shell of `sshpod ssh` starts in the probed
mode instead, `-l` for `loginShell`, `-i` for `interactiveShell`, and `-l -i`
for `loginInteractiveShell`, so its own startup files set up the environment.
The shell is `$SHELL` in the container when it is executable, else `bash`,
else `/bin/sh`. If a default-mode probe of the same operation failed or timed
out, for `postAttachCommand` or during `ssh --start`, the shell starts without
those flags, as it did before `userEnvProbe` was supported, so a startup file
that hangs cannot block attaching. An interactive shell without a terminal may
print a job-control notice on stderr.

In that interactive shell, precedence differs from the table above: sshpod
sets `remoteEnv` and `--env` values before the shell starts, and its startup
files run afterwards, so a profile that assigns the same name wins. Set such a
variable in only one place, or guard the profile assignment, for example
`: "${TOOL_HOME:=/opt/tool}"`.

`sshpod exec` on an SSH provider neither runs the probe nor applies its
values: the command owns stdin, and no private transport exists for the
values. The command runs directly, as it did before `userEnvProbe` was
supported, with its own stdin, stdout, stderr, and exit status. Set
`SSHPOD_LOG_LEVEL=debug` to show why the probe is skipped:

```text
[vm] userEnvProbe loginShell is not applied to sshpod exec on SSH providers; hooks and interactive sessions use it
```

To have startup files set up such a command,
run it through a login shell yourself, for example
`sshpod exec demo -- bash -lc 'tool --version'`.

### Failures and secrecy

A probe fails when `id -u` cannot determine the session user's UID, the
shell or `env -0` is missing, the shell exits
unsuccessfully (a `nologin` shell, for example), it times out, the provider
connection fails, or the output is incomplete, holds more than one
environment, or is over the limit. OpenSSH exits with status 255 when the
connection fails, so on an SSH provider a probe whose shell itself exits
with 255 cannot be told apart from a dropped connection and is reported as
`the provider connection failed`. With an
explicitly set mode, the operation fails and pending hooks stay pending:

```text
userEnvProbe loginShell failed for workspace "demo" on provider "vm": timed out after 30 seconds; fix shell startup or set userEnvProbe to none
```

With the default mode, sshpod warns once per operation that it is continuing
without the probed environment, and hooks run with the environment they had
before probing existed. Set `userEnvProbe` explicitly to make a failure fatal,
or to `none` to skip the probe.

When a value cannot travel privately, debug logging lists the skipped variable
names and reasons. Errors and diagnostics omit probe output and values.
The probe's stderr is discarded unread. The captured variables are kept in
sshpod's memory for one command and never cached beyond it, never logged,
and never applied to client or provider processes. They reach a hook or local
session through the same private delivery as `remoteEnv`: locally an unlinked
file read through an inherited descriptor, so nothing remains on disk; over
SSH a private temporary file on the provider that the fixed wrapper removes
when Podman exits or when it is signalled. A wrapper killed with `SIGKILL`
cannot clean up and can leave that file behind, the same residual as for
`remoteEnv`. Because nothing is cached between commands, each operation sees
current startup files without a container restart. This deliberately differs
from caching one probe per container start, which would keep secrets at rest
and serve stale values after profile changes. Changing `userEnvProbe` never
requires a rebuild.

Run `cargo test --locked --test workspace_session user_env_probe::` to check
precedence, failure handling, and secrecy without Podman.

Configuration loading over SSH has a 30-second deadline that includes interactive
authentication. Timeout and I/O failures are fatal, including with `--recover`.
The provider-side reader requires `timeout` (coreutils), runs within 25 seconds,
and checks for a regular file before reading; absent `timeout`, it fails without
starting an unbounded reader. Recovery logs name `Configuration load for --recover`
and include the recovery notice. A successful ordinary load leaves the existing
provisioning log unchanged.
