#[path = "workspace_session/local_git.rs"]
mod local_git;

#[path = "workspace_session/secrets.rs"]
mod secrets;

#[path = "workspace_session/attach_start.rs"]
mod attach_start;

#[path = "workspace_session/provider_fixture.rs"]
mod provider_fixture;

#[path = "workspace_session/agent.rs"]
mod agent;

#[path = "workspace_session/preflight.rs"]
mod preflight;

#[path = "workspace_session/host_requirements.rs"]
mod host_requirements;

#[path = "workspace_session/compose.rs"]
mod compose;

#[path = "workspace_session/compose_files.rs"]
mod compose_files;

#[path = "workspace_session/compose_backend.rs"]
mod compose_backend;

#[path = "workspace_session/compose_features.rs"]
mod compose_features;

#[path = "workspace_session/compose_inputs.rs"]
mod compose_inputs;

#[path = "workspace_session/git_identity.rs"]
mod git_identity;

#[path = "workspace_session/session_env.rs"]
mod session_env;

#[path = "workspace_session/private_env.rs"]
mod private_env;

#[path = "workspace_session/user_env_probe.rs"]
mod user_env_probe;

#[path = "workspace_session/provider_environment.rs"]
mod provider_environment;
#[path = "workspace_session/provider_show.rs"]
mod provider_show;

#[path = "workspace_session/image_metadata.rs"]
mod image_metadata;
#[path = "workspace_session/user_mapping.rs"]
mod user_mapping;

#[path = "workspace_session/ssh_config.rs"]
mod ssh_config;

#[path = "workspace_session/health_cli.rs"]
mod health_cli;

#[path = "workspace_session/dotfiles.rs"]
mod dotfiles;

#[path = "workspace_session/pull.rs"]
mod pull;

#[path = "workspace_session/source.rs"]
mod source;

#[path = "workspace_session/purge.rs"]
mod purge;

#[path = "workspace_session/submodules.rs"]
mod submodules;

#[path = "workspace_session/subdir.rs"]
mod subdir;

#[path = "workspace_session/naming.rs"]
mod naming;

#[path = "workspace_session/checkout_naming.rs"]
mod checkout_naming;

#[path = "workspace_session/checkout_rivals.rs"]
mod checkout_rivals;

#[path = "workspace_session/default_mount.rs"]
mod default_mount;

#[path = "workspace_session/readonly_mount.rs"]
mod readonly_mount;

#[path = "workspace_session/runtime_options.rs"]
mod runtime_options;

#[path = "workspace_session/json.rs"]
mod json;

#[path = "workspace_session/recovery.rs"]
mod recovery;

#[path = "workspace_session/config_recovery.rs"]
mod config_recovery;

#[path = "workspace_session/override_command.rs"]
mod override_command;

#[path = "workspace_session/concurrency.rs"]
mod concurrency;

use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    os::unix::fs::{PermissionsExt, symlink},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn require_success(output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn successful_output(command: &mut Command) -> Result<Output> {
    let output = command.output()?;
    require_success(&output)?;
    Ok(output)
}

fn successful_stdout(output: Output) -> Result<String> {
    require_success(&output)?;
    Ok(String::from_utf8(output.stdout)?)
}

fn successful_stderr(output: impl std::borrow::Borrow<Output>) -> Result<String> {
    let output = output.borrow();
    let stderr = std::str::from_utf8(&output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    Ok(stderr.to_owned())
}

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// Names the `demo` targets use when they have no legacy container.
const DEMO_LOCAL: &str = "sshpod-demo-local.b8dff01dc8048b386b299c74";
const DEMO_REMOTE: &str = "sshpod-demo-remote.94d851341f16c36d0a0b3988";
const DEMO_REMOTE_CHECKOUT: &str = "demo-remote.94d851341f16c36d0a0b3988";

fn hashed_demo_name(target: &str) -> &'static str {
    if target == "local" {
        DEMO_LOCAL
    } else {
        DEMO_REMOTE
    }
}
const GIT: &str = "[user]\n\tsigningkey = ssh-ed25519 fixture-public\n[gpg \"ssh\"]\n\tprogram = /usr/bin/ssh-keygen\n\tallowedSignersFile = ~/.config/git/signers\n";

/// Where a fixture notes the OpenSSH staging directories its sessions made
/// outside the fixture directory.
const STAGED_DIRECTORIES: &str = "staged-directories";

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        // Only the directories the staging script names are removed.
        let staged = fs::read_to_string(self.0.join(STAGED_DIRECTORIES)).unwrap_or_default();
        for directory in staged.lines().map(Path::new) {
            let named = directory
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("sshpod-stdio."));
            if named && directory.is_absolute() {
                let _ = fs::remove_dir_all(directory);
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// Fixture surgery that fails when its anchor is gone. A plain `replace`
/// would leave the fixture unchanged and the test would stop testing.
trait Patch {
    fn patch(&self, anchor: &str, replacement: &str) -> String;
}

impl Patch for str {
    fn patch(&self, anchor: &str, replacement: &str) -> String {
        assert!(
            self.contains(anchor),
            "fixture anchor not found: {anchor:?}"
        );
        self.replace(anchor, replacement)
    }
}

fn script(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// The readiness projection of a rootless engine, as Podman 5.4 prints it.
const ROOTLESS_INFO: &str = r#"[true,false,false,[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}],[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}]]"#;

/// The readiness projection template, verified against a live Podman 5.4.
const RUNTIME_FORMAT: &str = "[{{json .Host.Security.Rootless}},{{json .Host.Security.SELinuxEnabled}},{{json .Host.ServiceIsRemote}},{{json .Host.IDMappings.UIDMap}},{{json .Host.IDMappings.GIDMap}}]";

/// Replace the fake Podman with one that logs each call to `podman-calls`,
/// prints `info` for exactly the readiness projection template, rejects any
/// other template as Podman does, and accepts the `accepted` case pattern of
/// first arguments.
fn projecting_podman(f: &Fixture, info: &str, accepted: &str) -> Result<()> {
    script(
        &f.0.join("custom podman"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$HOME/podman-calls\"\ncase \"$1\" in\ninfo) [ \"$#\" = 1 ] && exit 0\n[ \"$#\" = 3 ] && [ \"$2\" = --format ] && [ \"$3\" = '{RUNTIME_FORMAT}' ] || exit 125\nprintf '%s\\n' '{info}'; exit 0 ;;\n{accepted}) exit 0 ;;\nesac\nexit 1\n"
        ),
    )
}
impl Fixture {
    fn new() -> Result<Self> {
        // Under /tmp: a long $TMPDIR, as on macOS, overflows the agent
        // socket paths built beneath this directory.
        let out = Command::new("mktemp")
            .args(["-d", "/tmp/sshpod-test.XXXXXXXXXX"])
            .output()?;
        ensure!(out.status.success(), "mktemp failed");
        // On macOS /tmp is a symlink to /private/tmp.
        let f = Self(fs::canonicalize(String::from_utf8(out.stdout)?.trim())?);
        let dir = &f.0;
        if cfg!(target_os = "macos") {
            provider_fixture::install(&f)?;
        }
        fs::create_dir_all(dir.join("sshpod"))?;
        fs::create_dir(dir.join("project"))?;
        fs::write(
            dir.join("mapping-probe.sh"),
            include_str!("fixtures/mapping-probe.sh"),
        )?;
        fs::write(dir.join(".gitconfig"), GIT)?;
        script(
            &dir.join("session-shell"),
            include_str!("fixtures/session-shell.sh"),
        )?;
        fs::write(
            dir.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"MODE":"hi there"}}"#,
        )?;
        script(
            &dir.join("ssh"),
            r#"#!/bin/sh
while [ "$1" = -o ]; do shift 2; done
[ "$1" = "-i" ] && [ "$2" = "identity file" ] || exit 98
shift 2
while [ "${1#-o}" != "$1" ]; do shift; done
set -- -i "identity file" "$@"
[ "$3" = "-T" ] && [ "$4" = "--" ] && [ "$5" = "my-alias" ] || exit 98
exec /bin/sh -c "$6"
"#,
        )?;
        script(
            &dir.join("custom podman"),
            r#"#!/bin/sh
case " $* " in *' sshpod-user-env-probe '*)
    echo probe >> "$HOME/user-env-probes"
    printf '%s\n' "$@" > "$HOME/user-env-probe-args"
    if [ -f "$HOME/user-env-probe" ]; then exec /bin/sh "$HOME/user-env-probe"; fi
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0 ;;
esac
case "$1 $2" in
'--version ') echo 'podman version fixture';;
'container exists') [ "$STATE" != missing ];;
'container inspect') [ "$STATE" != missing ] || exit 125
 case "$4" in *NetworkMode*)
 [ "$5" = "$CID" ] || exit 97
 echo observed >> "$HOME/network-inspections"
 if [ "${RUNTIME_RESULT:-}" = failure ]; then exit 125; fi
 if [ "${RUNTIME_RESULT:-}" = disconnected ]; then exit 255; fi
 if [ -n "${RUNTIME_RESULT:-}" ]; then printf '%s' "$RUNTIME_RESULT"
 else printf '{"NetworkMode":"bridge"}'; fi
 exit 0;;
 esac
 printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"%s","sshpod.workspace":"demo","sshpod.provider":"%s"}}}]' "$CID" "$STATE" "$MANAGED" "$TARGET";;
'exec -i')
 echo exec >> "$HOME/relay-executions"
 shift 2
 [ "$1" = --workdir ] && [ "$2" = "/work tree" ] && [ "$3" = --user ] && [ "$4" = developer ] || exit 93
 case "$TARGET:$5" in
 local:--env-file) [ "$(cat "$6")" = 'MODE=hi there' ];;
 remote:--env) [ "$6" = 'MODE=hi there' ];;
 *) false;;
 esac || exit 93
 [ "$7" = "$CID" ] || exit 93
 shift 7
 exec "$@";;
*) exit 99;;
esac
"#,
        )?;
        let root = dir.display();
        fs::write(
            dir.join("sshpod/config.yaml"),
            format!(
                "providers:\n  local:\n    type: local\n    podman: '{root}/custom podman'\n  remote:\n    type: ssh\n    host: my-alias\n    sshArgs: ['-i', 'identity file']\n    podman: '{root}/custom podman'\nworkspaces:\n  demo:\n    targets:\n      local:\n        source: '{root}/project'\n      remote:\n        source: '{root}/project'\n"
            ),
        )?;
        Ok(f)
    }
    fn configure_linux_ssh(&self) -> Result<()> {
        let ssh = self.0.join("ssh");
        let fixture = fs::read_to_string(&ssh)?;
        script(
            &ssh,
            &fixture.patch("exec /bin/sh", "cd \"$HOME\" || exit 97\nexec /bin/sh"),
        )?;
        // The SSH shim executes locally. Model the Linux provider's GNU
        // realpath call so the client test also runs on macOS.
        script(
            &self.0.join("realpath"),
            r#"#!/bin/sh
if [ "$#" -eq 4 ] && [ "$1" = -e ] && [ "$2" = -z ] && [ "$3" = -- ]; then
    file=$4
    while [ -L "$file" ]; do
        target=$(readlink "$file") || exit
        case "$target" in /*) file=$target ;; *) file=${file%/*}/$target ;; esac
    done
    [ -f "$file" ] || exit 1
    cd -P -- "${file%/*}" || exit
    printf '%s/%s\0' "$PWD" "${file##*/}"
    exit 0
fi
[ "$#" -eq 3 ] && [ "$1" = -m ] && [ "$2" = -- ] || exit 96
if [ -L "$3" ]; then
    readlink "$3"
else
    printf '%s\n' "$3"
fi
"#,
        )?;
        // Linux names an open descriptor's file under /proc; the macOS
        // adapter obtains the exact bytes through F_GETPATH instead.
        script(
            &self.0.join("readlink"),
            r#"#!/bin/sh
if [ -x "$HOME/provider-bin/readlink" ]; then exec "$HOME/provider-bin/readlink" "$@"; fi
exec /usr/bin/readlink "$@"
"#,
        )?;
        self.configure_linux_move()?;
        // The fixture exercises one clone at a time on all client platforms.
        script(
            &self.0.join("flock"),
            "#!/bin/sh\n[ \"$1\" = -n ] && [ \"$2\" = 9 ]\n",
        )
    }

    fn configure_linux_move(&self) -> Result<()> {
        // GNU help text lets SSH readiness pass `mv -nT` on every client.
        script(
            &self.0.join("mv"),
            r#"#!/bin/sh
if [ "$1" = --help ]; then
    printf '%s\n' '  -n, --no-clobber' '  -T, --no-target-directory'
    exit 0
fi
if [ "$1" = -- ]; then exec /bin/mv "$2" "$3"; fi
[ "$#" -eq 4 ] && [ "$1" = -nT ] && [ "$2" = -- ] || exit 96
[ ! -e "$4" ] && [ ! -L "$4" ] || exit 0
exec /bin/mv "$3" "$4"
"#,
        )
    }
    fn command(&self, target: &str) -> Command {
        self.command_with(target, Command::new(env!("CARGO_BIN_EXE_sshpod")))
    }
    fn command_with(&self, target: &str, mut c: Command) -> Command {
        clear_git_environment(&mut c);
        c.env("HOME", &self.0)
            // The simulated provider must use only fixture Git configuration.
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .env("MAPPING_FIXTURE", self.0.join("mapping-probe.sh"))
            .env_remove("MAPPING_USER")
            .env_remove("CU")
            .env_remove("SSHPOD_TEST_SHORT_ACCOUNT_PROBE_TIMEOUT")
            .env_remove("SSHPOD_TEST_SHORT_USER_ENV_PROBE_TIMEOUT")
            .env_remove("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT")
            .env_remove("SSHPOD_TEST_SHORT_COMPOSE_TIMEOUT")
            .env_remove("SSHPOD_LOG_LEVEL")
            // A developer's startup file must not reach fixture shells.
            .env_remove("ENV")
            .env("XDG_CONFIG_HOME", &self.0)
            // Sessions never start a real interactive shell or read the
            // terminal, which would stop a test run started from one.
            .env("SHELL", self.0.join("session-shell"))
            .stdin(Stdio::null())
            .env("PATH", provider_fixture::path(self))
            .env("CID", ID)
            .env("STATE", "running")
            .env("MANAGED", "true")
            .env("TARGET", target);
        c
    }
}

#[test]
fn preserves_completed_sync_targets_from_0_2_0() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    let legacy = format!("{contents}        syncFrom: '/previous/local/checkout'\n");
    fs::write(&settings, legacy)?;

    for args in [
        ["provider", "list"].as_slice(),
        &["provider", "add", "spare", "--type", "local"],
        &["up", "demo", "--provider", "remote"],
    ] {
        let output = f.command("remote").args(args).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let saved = fs::read_to_string(&settings)?;
    assert!(saved.contains("spare:"));
    assert!(saved.contains("syncFrom: /previous/local/checkout"));
    assert!(saved.contains(&format!("source: {}/project", f.0.display())));
    Ok(())
}

#[test]
fn blocks_start_and_rebuild_only_for_interrupted_legacy_sync_targets() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    let legacy = format!(
        "{contents}        syncFrom: '/previous/local/checkout'\n        syncPending: '0123456789abcdef0123456789abcdef'\n"
    );
    fs::write(&settings, &legacy)?;

    for action in ["up", "rebuild"] {
        let output = f
            .command("remote")
            .env("PATH", "")
            .args([action, "demo", "--provider", "remote"])
            .output()?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("unfinished sync from sshpod 0.2.0"),
            "{stderr}"
        );
        assert!(!stderr.contains("failed to parse"));
    }
    assert_eq!(fs::read_to_string(&settings)?, legacy);

    let output = f
        .command("local")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fs::read_to_string(&settings)?.contains("0123456789abcdef0123456789abcdef"));
    Ok(())
}

#[test]
fn bootstraps_ssh_workspace_from_an_explicit_git_url() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    // Model a provider shell that enters its home through an alias, as on
    // hosts whose temporary directory lives under a symlinked parent.
    let provider_home = f.0.join("provider-home");
    symlink(&f.0, &provider_home)?;
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    let (providers, _) = contents
        .split_once("workspaces:")
        .context("missing fixture workspaces")?;
    fs::write(&settings, providers)?;
    let project = f.0.join("project");
    fixture_git(&project, &["init", "-q"])?;
    fixture_git(&project, &["add", ".devcontainer.json"])?;
    fixture_git(
        &project,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Add configuration",
        ],
    )?;
    let url = "https://example.invalid/project.git";
    let up = |provider: &str, repo: &str| {
        let mut command = f.command(provider);
        command
            .current_dir(&f.0)
            .env("HOME", &provider_home)
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", project.display()),
            )
            .env("GIT_CONFIG_VALUE_0", url)
            .args(["up", "demo", "--provider", provider, "--repo", repo]);
        command
    };
    for (provider, repo, message) in [
        ("remote", "file:///project", "requires a network Git URL"),
        ("remote", "File:///project", "requires a network Git URL"),
        ("remote", "/tmp/project:local", "requires a network Git URL"),
        (
            "remote",
            "Https://fixture@example.invalid/project.git",
            "requires a network Git URL",
        ),
        (
            "remote",
            "ext::git upload-pack",
            "requires a network Git URL",
        ),
        (
            "remote",
            "https://fixture@example.invalid/project.git",
            "HTTP Git URLs must omit user information",
        ),
    ] {
        let result = up(provider, repo).output()?;
        assert!(!result.status.success());
        assert!(String::from_utf8(result.stderr)?.contains(message));
    }
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(DEMO_REMOTE_CHECKOUT);
    fs::create_dir_all(checkout.parent().context("missing checkout parent")?)?;
    symlink(&project, &checkout)?;
    let result = up("remote", url).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("remote checkout is a symbolic link"));
    fs::remove_file(&checkout)?;

    let result = up("remote", url).output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(checkout.join(".devcontainer.json").is_file());
    assert!(fs::read_to_string(&settings)?.contains(url));
    fs::write(checkout.join("remote-edit"), "keep me")?;
    let result = f
        .command("remote")
        .current_dir(&f.0)
        .env("HOME", &provider_home)
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result = up("remote", "https://example.invalid/other.git").output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("already has a different source"));
    assert_eq!(fs::read_to_string(checkout.join("remote-edit"))?, "keep me");
    Ok(())
}

#[test]
fn streams_binary_io_and_preserves_status_and_arguments_on_both_transports() -> Result<()> {
    let f = Fixture::new()?;
    let arg = "two words ' quote \" $HOME $(printf INJECTED) ; * a{b,c} \nλ";
    for target in ["local", "remote"] {
        let mut child = f
            .command(target)
            .args([
                "exec",
                "demo",
                "--provider",
                target,
                "--",
                "sh",
                "-c",
                r#"test "$#" = 2 && test -z "$2" || exit 94; printf '%s' "$1" >&2; cat; exit 37"#,
                "sh",
                arg,
                "",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing pipe")?
            .write_all(b"\0\xff\n")?;
        let Output {
            status,
            stdout,
            stderr,
        } = child.wait_with_output()?;
        assert_eq!(
            status.code(),
            Some(37),
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(stdout, b"\0\xff\n");
        assert_eq!(stderr, arg.as_bytes());
    }
    assert_eq!(fs::read(f.0.join(".gitconfig"))?, GIT.as_bytes());
    Ok(())
}

#[test]
fn refuses_missing_stopped_and_foreign_containers() -> Result<()> {
    let f = Fixture::new()?;
    for (state, managed, diagnostic) in [
        ("exited", "true", "sshpod up"),
        ("missing", "true", "sshpod up"),
        ("running", "false", "unmanaged"),
    ] {
        for args in [
            ["exec", "demo", "--provider", "local", "--", "true"].as_slice(),
            &["forward", "demo", "--provider", "local", "8080"],
        ] {
            let out = f
                .command("local")
                .env("STATE", state)
                .env("MANAGED", managed)
                .args(args)
                .output()?;
            assert!(!out.status.success());
            assert!(String::from_utf8(out.stderr)?.contains(diagnostic));
        }
    }
    Ok(())
}

#[test]
fn down_checks_ownership_and_status_distinguishes_absence() -> Result<()> {
    let f = Fixture::new()?;
    let out = f
        .command("local")
        .env("MANAGED", "false")
        .args(["down", "demo", "--provider", "local"])
        .output()?;
    // The availability probe precedes inspection.
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("unmanaged"));
    for state in ["missing", "exited", "running"] {
        let out = f
            .command("local")
            .env("STATE", state)
            .args(["status", "demo", "--provider", "local"])
            .output()?;
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout)?.contains(&format!("State: {state}")));
    }
    Ok(())
}

#[test]
fn uses_the_default_bound_provider_and_reports_preflight_failures() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let config = fs::read_to_string(&path)?;
    fs::write(&path, format!("defaultProvider: remote\n{config}"))?;
    let ok = f
        .command("remote")
        .args(["exec", "demo", "--", "true"])
        .output()?;
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let explicit = f
        .command("local")
        .args(["exec", "demo", "--provider", "local", "--", "true"])
        .output()?;
    assert!(explicit.status.success());
    for (code, expected) in [(255, "unreachable"), (127, "not installed")] {
        script(&f.0.join("ssh"), &format!("#!/bin/sh\nexit {code}\n"))?;
        let out = f
            .command("remote")
            .args(["exec", "demo", "--", "true"])
            .output()?;
        assert!(!out.status.success());
        assert!(String::from_utf8(out.stderr)?.contains(expected));
    }
    Ok(())
}

#[test]
fn rejects_ssh_arguments_that_replace_the_destination() -> Result<()> {
    let f = Fixture::new()?;
    for arg in ["other-host", "--", "-n", "-oRemoteCommand=other"] {
        let out = f
            .command("local")
            .args([
                "provider",
                "add",
                "other",
                "--type",
                "ssh",
                "--host",
                "alias",
                "--ssh-arg",
                arg,
            ])
            .output()?;
        assert!(!out.status.success());
    }
    Ok(())
}

#[test]
fn sets_workspace_identity_in_the_container_on_both_providers() -> Result<()> {
    let mut uids = Vec::new();
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        script(
            &f.0.join("custom podman"),
            include_str!("fixtures/podman-lifecycle.sh"),
        )?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            br#"{"image":"alpine","containerEnv":{"SSHPOD":"false","WORK_ID":"${devcontainerId}"}}"#,
        )?;
        let result = f
            .command(provider)
            .args(["up", "demo", "--provider", provider])
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let arguments = fs::read_to_string(f.0.join("create-args"))?;
        assert!(!arguments.lines().any(|arg| arg == "--env"), "{provider}");
        let file = fs::read_to_string(f.0.join("create-env"))?;
        let value = |name: &str| -> Result<&str> {
            let mut entries = file.lines().filter_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key == name).then_some(value)
            });
            let value = entries
                .next()
                .with_context(|| format!("missing {name} for {provider}"))?;
            assert_eq!(entries.next(), None, "duplicate {name} for {provider}");
            Ok(value)
        };
        assert_eq!(value("SSHPOD")?, "true");
        assert_eq!(value("SSHPOD_WORKSPACE_ID")?, "demo");
        assert_eq!(value("REMOTE_CONTAINERS")?, "true");
        let uid = value("SSHPOD_WORKSPACE_UID")?;
        assert_eq!(uid, value("WORK_ID")?);
        assert_eq!(uid.len(), 64);
        uids.push(uid.to_owned());
    }
    assert!(matches!(uids.as_slice(), [local, remote] if local != remote));
    Ok(())
}

#[test]
fn filters_progress_labels_without_hiding_the_failure() -> Result<()> {
    let f = Fixture::new()?;
    for (threshold, debug, info) in [
        ("debug", true, true),
        ("info", false, true),
        ("warn", false, false),
    ] {
        let output = f
            .command("local")
            .env("STATE", "missing")
            .env("SSHPOD_LOG_LEVEL", threshold)
            .args(["down", "demo", "--provider", "local"])
            .output()?;
        assert!(!output.status.success());
        assert_eq!(output.stdout.as_slice(), &[] as &[u8]);
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(
            stderr.contains(" debug [local] Using local provider"),
            debug
        );
        assert_eq!(stderr.contains(" info Stopping workspace"), info);
        assert!(stderr.contains(" error Failed stopping workspace"));
        assert!(stderr.contains("has no container"));
        assert!(!stderr.contains('\x1b'));
    }
    Ok(())
}

#[test]
fn streams_provisioning_output_while_the_hook_is_running() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("fixtures/podman-lifecycle.sh"),
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        br#"{
            "image":"alpine",
            "initializeCommand":"echo host-hook-output > /dev/stderr",
            "postCreateCommand":"echo container-hook-output; echo hook-diagnostic >&2; for step in 1 2 3 4 5 6 7 8 9 10; do test ! -f resume || exit 0; sleep 1; done; exit 71"
        }"#,
    )?;
    let mut child = f
        .command("local")
        .args(["up", "demo", "--provider", "local"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take().context("missing stderr pipe")?;
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || -> Result<Vec<String>> {
        let mut lines = Vec::new();
        for line in BufReader::new(stderr).lines() {
            let line = line?;
            if line == "container-hook-output" {
                let _ = sender.send(());
            }
            lines.push(line);
        }
        Ok(lines)
    });

    let live_output = receiver.recv_timeout(Duration::from_secs(5));
    let resume = fs::write(f.0.join("resume"), "");
    let output = child.wait_with_output()?;
    let progress = reader
        .join()
        .map_err(|_| anyhow::anyhow!("stderr reader terminated"))??
        .join("\n");
    resume?;
    assert!(
        live_output.is_ok(),
        "hook output arrived too late: {progress}"
    );
    assert!(output.status.success(), "{progress}");
    assert!(progress.contains("initializeCommand"));
    assert!(progress.contains(" done [local] Finished initializeCommand"));
    assert!(progress.contains("host-hook-output"));
    assert!(progress.contains("postCreateCommand"));
    assert!(progress.contains(" done [local] Finished postCreateCommand"));
    assert!(progress.contains("hook-diagnostic"));
    for message in ["Starting workspace", "Finished starting workspace"] {
        let line = progress
            .lines()
            .find(|line| line.contains(message))
            .with_context(|| format!("missing progress message {message:?}: {progress}"))?;
        let timestamp = line
            .strip_prefix('[')
            .and_then(|line| line.split(']').next())
            .context("missing progress timestamp")?;
        assert!(timestamp.ends_with('Z'));
        timestamp.parse::<jiff::Timestamp>()?;
    }
    let stdout = String::from_utf8(output.stdout)?;
    assert_eq!(
        stdout,
        format!("Workspace \"demo\" created and started on provider \"local\" ({DEMO_LOCAL})\n")
    );
    Ok(())
}

#[test]
fn provisioning_completes_if_the_stderr_reader_closes() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("fixtures/podman-lifecycle.sh"),
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        br#"{"image":"alpine","postCreateCommand":"echo fixture-output && touch completed"}"#,
    )?;
    let mut child = f
        .command("local")
        .args(["up", "demo", "--provider", "local"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    drop(child.stderr.take());
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    assert!(f.0.join("completed").is_file());
    Ok(())
}

#[test]
fn resumes_failed_hooks_and_detects_creation_drift_before_restart() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("fixtures/podman-lifecycle.sh"),
    )?;
    let path = f.0.join("project/.devcontainer.json");
    // A waitFor stage that precedes the failing hook does not hide the failure.
    let spec = serde_json::json!({"image":"alpine","onCreateCommand":"echo once >> hooks",
        "postCreateCommand":"test -f ready", "postStartCommand":"echo start >> hooks",
        "waitFor":"onCreateCommand"});
    fs::write(&path, serde_json::to_vec(&spec)?)?;
    let up = || {
        f.command("local")
            .args(["up", "demo", "--provider", "local"])
            .output()
    };
    let down = || {
        f.command("local")
            .args(["down", "demo", "--provider", "local"])
            .output()
    };
    let failure = up()?;
    assert!(!failure.status.success());
    let diagnostics = String::from_utf8(failure.stderr)?;
    assert!(diagnostics.contains("postCreateCommand failed"));
    assert!(diagnostics.contains("Failed starting workspace"));
    fs::write(f.0.join("ready"), "")?;
    assert!(up()?.status.success());
    assert!(up()?.status.success());
    assert!(down()?.status.success());
    assert!(down()?.status.success());
    let mut changed = spec.clone();
    changed.as_object_mut().context("expected object")?.insert(
        "containerEnv".into(),
        serde_json::json!({"FOO":"different"}),
    );
    fs::write(&path, serde_json::to_vec(&changed)?)?;
    let out = up()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("configuration drift"));
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
    fs::write(&path, serde_json::to_vec_pretty(&spec)?)?;
    assert!(up()?.status.success());
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "once\nstart\nstart\n"
    );
    assert_eq!(fs::read(f.0.join(".gitconfig"))?, GIT.as_bytes());
    Ok(())
}

#[test]
fn changing_only_wait_for_reuses_the_container_without_rerunning_hooks() -> Result<()> {
    let base = serde_json::json!({"image":"alpine","onCreateCommand":"echo create >> hooks",
        "postStartCommand":"echo start >> hooks"});
    for (before, after) in [
        (Some("onCreateCommand"), Some("postStartCommand")),
        (None, Some("initializeCommand")),
        (Some("postCreateCommand"), None),
    ] {
        let f = Fixture::new()?;
        script(
            &f.0.join("custom podman"),
            include_str!("fixtures/podman-lifecycle.sh"),
        )?;
        let path = f.0.join("project/.devcontainer.json");
        let write = |wait_for: Option<&str>| -> Result<()> {
            let mut spec = base.clone();
            if let Some(value) = wait_for {
                spec.as_object_mut()
                    .context("expected object")?
                    .insert("waitFor".into(), value.into());
            }
            fs::write(&path, serde_json::to_vec(&spec)?)?;
            Ok(())
        };
        let run = |action: &str| {
            f.command("local")
                .args([action, "demo", "--provider", "local"])
                .output()
        };
        write(before)?;
        let created = run("up")?;
        ensure!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        write(after)?;
        // Both the running and the restarted container are reused without drift.
        for (restart, status) in [(false, "reused"), (true, "started")] {
            if restart {
                ensure!(run("down")?.status.success(), "{before:?} -> {after:?}");
            }
            let reused = run("up")?;
            let stdout = String::from_utf8(reused.stdout)?;
            let stderr = String::from_utf8(reused.stderr)?;
            ensure!(reused.status.success(), "{before:?} -> {after:?}: {stderr}");
            assert!(!stderr.contains("configuration drift"), "{stderr}");
            assert!(
                stdout.contains(&format!("\"demo\" {status} on provider")),
                "{stdout}"
            );
        }
        // Only the restart reruns postStartCommand; the creation hook never reruns.
        assert_eq!(
            fs::read_to_string(f.0.join("hooks"))?,
            "create\nstart\nstart\n",
            "{before:?} -> {after:?}"
        );
    }
    Ok(())
}

#[test]
fn delete_preserves_bindings_on_foreign_container_or_runtime_failure() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let before = fs::read(&path)?;
    for managed in ["false", "true"] {
        let result = f
            .command("local")
            .env("MANAGED", managed)
            .args(["delete", "demo", "--provider", "local"])
            .output()?;
        assert!(!result.status.success());
        if managed == "false" {
            assert!(String::from_utf8(result.stderr)?.contains("unmanaged"));
        }
        assert_eq!(fs::read(&path)?, before);
    }
    let result = f
        .command("local")
        .env("STATE", "missing")
        .args(["delete", "demo", "--provider", "local"])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result = f
        .command("remote")
        .args(["status", "demo", "--provider", "remote"])
        .output()?;
    assert!(result.status.success());
    Ok(())
}

#[test]
fn refuses_to_rebuild_a_foreign_container() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let before = fs::read(&path)?;
    let result = f
        .command("local")
        .env("MANAGED", "false")
        .args(["rebuild", "demo", "--provider", "local"])
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("unmanaged"));
    assert_eq!(fs::read(path)?, before);
    Ok(())
}

/// Exercise the actual connection command, not just the pre-bind relay probe.
/// The relay's `socat` must answer with the fixture banner.
fn connect_forward(cmd: &mut Command) -> Result<()> {
    connect_configured_forward(cmd.arg("0:8080"))
}

fn connect_configured_forward(cmd: &mut Command) -> Result<()> {
    let (reader, writer) = UnixStream::pair()?;
    let timeout = Duration::from_secs(10);
    reader.set_read_timeout(Some(timeout))?;
    let mut child = cmd.stderr(OwnedFd::from(writer)).spawn()?;
    let result = (|| -> Result<()> {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            ensure!(
                reader.read_line(&mut line)? != 0,
                "forward exited before binding"
            );
            if let Some(target) = line.strip_prefix("Forwarding tcp://") {
                let (addr, _) = target.split_once(" -> ").context("forward address")?;
                let socket = TcpStream::connect_timeout(&addr.parse::<SocketAddr>()?, timeout)?;
                socket.set_read_timeout(Some(timeout))?;
                line.clear();
                BufReader::new(socket).read_line(&mut line)?;
                ensure!(line == "SSH-2.0-Fixture\r\n", "forwarded banner: {line:?}");
                return Ok(());
            }
        }
    })();
    child.kill()?;
    child.wait()?;
    result
}

fn fixture_git(directory: &Path, args: &[&str]) -> Result<String> {
    let mut git = Command::new("git");
    clear_git_environment(&mut git);
    let result = git
        .arg("-C")
        .arg(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(result.status.success(), "{result:?}");
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn clear_git_environment(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
}
