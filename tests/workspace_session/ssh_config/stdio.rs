//! Exercise the native inetd-mode transport through both provider types.

use crate::Patch as _;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, ensure};

use super::super::{Fixture, provider_fixture, script};

pub(super) fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer"}"#,
    )?;
    let podman = f.0.join("custom podman");
    // Model the container's absolute executable paths independently of the test host.
    let shim = fs::read_to_string(&podman)?;
    let start = shim
        .find(" case \"$TARGET:$5\"")
        .ok_or_else(|| anyhow::anyhow!("missing fixture environment"))?;
    let end = shim[start..]
        .find(" exec \"$@\";;")
        .ok_or_else(|| anyhow::anyhow!("missing fixture exec"))?
        + start;
    let shim = format!(
        "{}{}{}",
        &shim[..start],
        r#" shift 4
 while [ "$1" = --env ] || [ "$1" = --env-file ]; do
    if [ "$1" = --env-file ]; then
        while IFS= read -r assignment; do export "$assignment"; done < "$2"
    else
        export "$2"
    fi
    shift 2
 done
 [ "$1" = "$CID" ] || exit 93
 shift
 if [ "$4" = sshpod-ssh-stdio ]; then
    program=$(printf '%s' "$3" | sed 's|/usr/sbin/sshd|"$HOME/usr-sbin/sshd"|g; s|/sbin/sshd|"$HOME/sbin/sshd"|g')
    shift 3
    set -- /bin/sh -c "$program" "$@"
 fi
"#,
        &shim[end..]
    );
    let shim = shim.patch(
        "case \"$1 $2\" in",
        r#"case "$*" in
    *SSHPOD_TEST_PRIVATE*) touch "$HOME/env-visible-in-argv" ;;
esac
if [ "$1 $2 $3 $4" = 'exec -i --workdir /' ]; then
    case "$*" in
        *sshpod-stage-ssh-environment*)
            if [ "$5" = --user ]; then shift 2; fi
            shift 5
            exec "$@" ;;
    esac
fi
case "$1 $2" in"#,
    );
    script(&podman, &shim)?;
    // The staging script asks what backs its /tmp fallback, which is the only
    // candidate on hosts without /dev/shm. Answer the same on every test host.
    script(
        &f.0.join("stat"),
        "#!/bin/sh\n[ \"$1 $2 $3\" = '-f -c %T' ] || exit 96\nprintf '%s\\n' \"${STAGE_FILESYSTEM:-tmpfs}\"\n",
    )?;
    // The staging directory lives in the test host's real /dev/shm or /tmp.
    // A probe that kills the session leaves it there, so note each one for
    // the fixture to remove when it is dropped.
    script(
        &f.0.join("mktemp"),
        &format!(
            "#!/bin/sh\ndirectory=$('{}' \"$@\") || exit\ncase \"$directory\" in */sshpod-stdio.*) printf '%s\\n' \"$directory\" >>'{}' ;; esac\nprintf '%s\\n' \"$directory\"\n",
            provider_fixture::host_tool("mktemp")?.display(),
            f.0.join(crate::STAGED_DIRECTORIES).display()
        ),
    )?;
    Ok(f)
}

fn command(f: &Fixture, provider: &str, action: &str) -> Command {
    let mut command = f.command(provider);
    command
        .args([action, "demo", "--provider", provider])
        .env_remove("XDG_STATE_HOME")
        .env_remove("SSHPOD")
        .env_remove("SSHPOD_WORKSPACE_ID")
        .env_remove("SSHPOD_WORKSPACE_UID")
        .env_remove("REMOTE_CONTAINERS");
    if action == "ssh-config" {
        command.arg("--stdout");
    }
    command
}

fn succeeded(output: Output) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn config(f: &Fixture, name: &str) -> Result<PathBuf> {
    let path = f.0.join(name);
    fs::write(&path, "")?;
    Ok(path)
}

#[test]
fn stdio_keeps_the_session_umask_and_writes_private_files() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"TERM":"fixture"}}"#,
    )?;
    script(
        &f.0.join("ssh-keygen"),
        "#!/bin/sh\nfor path do :; done\nprintf 'fixture key' > \"$path\"\n",
    )?;
    script(
        &f.0.join("sshd"),
        "#!/bin/sh\nset -eu\numask\n/bin/ls -ld \"$3\" | cut -c1-10\n",
    )?;
    for mask in ["0022", "0027"] {
        let mut child = Command::new("/bin/sh");
        child.args([
            "-c",
            "umask \"$1\"; shift; exec \"$@\"",
            "fixture",
            mask,
            env!("CARGO_BIN_EXE_sshpod"),
        ]);
        let output = f
            .command_with("local", child)
            .env_remove("XDG_STATE_HOME")
            .args(["ssh-proxy", "demo", "--provider", "local", "--stdio"])
            .output()?;
        let output = String::from_utf8(succeeded(output)?)?;
        let (actual, private_config_mode) = output.split_once('\n').context("fixture modes")?;
        assert_eq!(
            u32::from_str_radix(actual, 8)?,
            u32::from_str_radix(mask, 8)?
        );
        assert_eq!(private_config_mode.trim_end(), "-rw-------");
    }
    let key = f.0.join(".local/state/sshpod-sshd/ssh_host_ed25519_key");
    assert_eq!(fs::metadata(key)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn stdio_delivers_resolved_remote_environment_without_shell_expansion() -> Result<()> {
    let f = fixture()?;
    let state = f.0.join(".local/state/sshpod-sshd");
    fs::create_dir_all(&state)?;
    fs::write(state.join("ssh_host_ed25519_key"), b"placeholder-key")?;
    script(
        &f.0.join("sshd"),
        r#"#!/bin/sh
if [ "$1" = -T ]; then
    [ -z "${BROKEN_SSHD:-}" ] || exit 255
    [ -z "${LEGACY_PARSER:-}" ] || { printf '%s\n' 'setenv SSHPOD_SSHD_TEST=a\"b'; exit 0; }
    printf '%s\n' 'setenv SSHPOD_SSHD_TEST=a"b'
    exit 0
fi
[ "$3" = /dev/null ] || cat "$3"
printf '%s\0' "$@"
"#,
    )?;
    let long = "é".repeat(23_000);
    let tricky = "'\"=$HOME $(touch injected) \\ ";
    for provider in ["local", "remote"] {
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image": "alpine",
                "workspaceFolder": "/work tree",
                "remoteUser": "developer",
                "remoteEnv": {"EMPTY": "", "VALUE": tricky, "LONG": long, "GONE": null, "SSHPOD_TEST_PRIVATE": "opaque"},
                "containerEnv": {"CONTAINER_ONLY": "ignored"}
            }))?,
        )?;
        let out = succeeded(command(&f, provider, "ssh-proxy").output()?)?;
        let out = std::str::from_utf8(&out)?;
        let assignments = format!(
            "\"EMPTY=\" \"LONG={long}\" \"SSHPOD_TEST_PRIVATE=opaque\" \"VALUE={}\" ",
            tricky.replace('\\', "\\\\").replace('"', "\\\"")
        );
        ensure!(
            out.starts_with(&format!("SetEnv {assignments}\n")),
            "missing private SetEnv"
        );
        assert!(!out.split('\0').any(|arg| arg.starts_with("SetEnv=")));
        assert!(!out.contains("CONTAINER_ONLY"));
        assert!(!out.contains("GONE"));
        assert!(!f.0.join("injected").exists());
        assert!(!f.0.join("env-visible-in-argv").exists(), "{provider}");
        let failure = command(&f, provider, "ssh-proxy")
            .env("LEGACY_PARSER", "1")
            .output()?;
        assert!(!failure.status.success());
        assert!(
            String::from_utf8(failure.stderr)?
                .contains("Escaped remoteEnv values require OpenSSH 8.7 or newer")
        );
        // An sshd that cannot run its own test mode is not an old parser.
        let failure = command(&f, provider, "ssh-proxy")
            .env("BROKEN_SSHD", "1")
            .output()?;
        assert!(!failure.status.success());
        assert!(String::from_utf8(failure.stderr)?.contains(
            "Cannot check how the workspace sshd reads escaped remoteEnv values: sshd -T failed"
        ));
    }
    Ok(())
}

#[test]
fn stdio_skips_multiline_environment_and_preflight_names_it() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"SSHPOD_TEST_PRIVATE":"first\nlast","INDIRECT":"${localEnv:FIXTURE_LINES}","OTHER":"synthetic"}}"#,
    )?;
    let state = f.0.join(".local/state/sshpod-sshd");
    fs::create_dir_all(&state)?;
    fs::write(state.join("ssh_host_ed25519_key"), "fixture key")?;
    script(&f.0.join("sshd"), "#!/bin/sh\ncat \"$3\"\n")?;
    let output = command(&f, "local", "ssh-proxy")
        .env("FIXTURE_LINES", "first\nlast")
        .output()?;
    let stderr = String::from_utf8(output.stderr.clone())?;
    let stdout = String::from_utf8(succeeded(output)?)?;
    assert!(stdout.contains("OTHER=synthetic") && !stdout.contains("SSHPOD_TEST_PRIVATE"));
    let check = f
        .command("local")
        .current_dir(f.0.join("project"))
        .env("FIXTURE_LINES", "first\nlast")
        .args(["check", "--config", ".devcontainer.json"])
        .output()?;
    for output in [stderr, String::from_utf8(succeeded(check)?)?] {
        assert!(
            output.contains("SSHPOD_TEST_PRIVATE") && output.contains("INDIRECT"),
            "{output}"
        );
        assert!(
            !output.contains("first") && !output.contains("last"),
            "{output}"
        );
    }
    Ok(())
}

#[test]
fn stdio_uses_remote_state_directory_for_host_identity_and_cleans_private_files() -> Result<()> {
    let f = fixture()?;
    let state = f.0.join("alternate");
    fs::create_dir_all(state.join("sshpod-sshd"))?;
    let key = state.join("sshpod-sshd/ssh_host_ed25519_key");
    fs::write(&key, "placeholder")?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image":"alpine", "workspaceFolder":"/work tree", "remoteUser":"developer",
            "remoteEnv":{"XDG_STATE_HOME":state}
        }))?,
    )?;
    script(
        &f.0.join("sshd"),
        "#!/bin/sh\nprintf '%s\\n' \"$3\" \"$5\"\nls -ld \"${3%/*}\" \"$3\" \"${3%/*}/environment\"\n",
    )?;
    let output = String::from_utf8(succeeded(command(&f, "local", "ssh-proxy").output()?)?)?;
    let mut lines = output.lines();
    let (Some(staged), Some(host_key)) = (lines.next(), lines.next()) else {
        anyhow::bail!("missing config/key output: {output}");
    };
    assert_eq!(host_key, format!("HostKey={}", key.display()));
    // Only the session user can list the directory or read either file.
    let modes: Vec<_> = lines.filter_map(|line| line.get(..10)).collect();
    assert_eq!(
        modes,
        ["drwx------", "-rw-------", "-rw-------"],
        "{output}"
    );
    let directory = Path::new(staged)
        .parent()
        .ok_or_else(|| anyhow::anyhow!("test fixture missing staging directory"))?;
    assert!(!directory.exists());
    Ok(())
}

#[test]
fn stdio_reports_missing_openssh_on_both_providers() -> Result<()> {
    let f = fixture()?;
    // PATH lookup must also reject a non-executable candidate.
    fs::write(f.0.join("sshd"), "#!/bin/sh\nexit 0\n")?;
    let filtered = provider_fixture::path_without(&f, "sshd")?;
    // Keep the simulated provider's GNU utilities and SSH wrapper on macOS.
    let path = provider_fixture::path(&f).patch("/usr/bin:/bin", &filtered);
    for provider in ["local", "remote"] {
        let failure = command(&f, provider, "ssh-proxy")
            .env("PATH", &path)
            .output()?;
        assert!(!failure.status.success());
        assert_eq!(failure.stdout, [] as [u8; 0]);
        let error = String::from_utf8(failure.stderr)?;
        assert!(
            error.contains("Install openssh-server in the workspace image to use OpenSSH --stdio"),
            "{error}"
        );

        let failure = command(&f, provider, "ssh-config")
            .env("PATH", &path)
            .arg("--check")
            .output()?;
        assert!(!failure.status.success());
        assert_eq!(failure.stdout, [] as [u8; 0]);
        let error = String::from_utf8(failure.stderr)?;
        assert!(error.contains("SSH identification line"), "{error}");
        assert!(
            error.contains("openssh-server") && error.contains("sshd -i"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn stdio_preserves_custom_path_through_openssh_and_the_remote_shell() -> Result<()> {
    let f = fixture()?;
    fs::create_dir(f.0.join("sbin"))?;
    script(
        &f.0.join("sbin/sshd"),
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$HOME/sshd-args\"\n",
    )?;
    let path = config(&f, "a ' %h %r $(touch injected) # config")?;
    let expected = [
        b"-i".as_slice(),
        b"-f",
        path.as_os_str().as_encoded_bytes(),
        b"",
    ];
    let stdout = succeeded(
        command(&f, "remote", "ssh-config")
            .arg("--sshd-config")
            .arg(&path)
            .args(["--user", "developer", "--forward-agent"])
            .output()?,
    )?;
    let snippet = String::from_utf8(stdout)?;
    assert!(snippet.starts_with("Host demo.remote.sshpod\n  ForwardAgent yes\n  User developer\n"));
    assert!(snippet.contains(r#"ssh-proxy demo --provider remote --stdio --sshd-config ""#));
    assert!(
        snippet.ends_with(concat!(r#"a ' %%h %%r \$(touch injected) # config""#, "\n")),
        "{snippet}"
    );

    let client_config = f.0.join("client-config");
    fs::write(&client_config, snippet)?;
    let client = Command::new(provider_fixture::host_tool("ssh")?);
    let output = f
        .command_with("remote", client)
        .env("SHELL", "/bin/sh")
        .current_dir(&f.0)
        .arg("-F")
        .arg(client_config)
        .arg("demo.remote.sshpod")
        .output()?;
    // The fixture exits after recording argv, before it sends a server banner.
    assert!(!output.status.success());
    let actual = fs::read(f.0.join("sshd-args"))?;
    assert_eq!(
        actual.split(|byte| *byte == 0).collect::<Vec<_>>(),
        expected
    );
    assert!(!f.0.join("injected").exists());
    assert!(!f.0.join(".local").exists());
    Ok(())
}

#[test]
fn stdio_check_uses_binary_io_and_only_accepts_stdout_on_host_network() -> Result<()> {
    let f = fixture()?;
    fs::create_dir(f.0.join("usr-sbin"))?;
    script(&f.0.join("sshd"), "#!/bin/sh\nexit 91\n")?;
    script(
        &f.0.join("usr-sbin/sshd"),
        r#"#!/bin/sh
[ "$#" = 3 ] && [ "$1" = -i ] && [ "$2" = -f ] && [ "$3" = "$HOME/custom sshd_config" ] || exit 92
case "$BANNER" in
    stderr) printf 'SSH-2.0-OpenSSH_fixture\r\n' >&2 ;;
    incomplete) printf 'SSH-2.0-OpenSSH_fixture' ;;
    legacy) printf 'SSH-1.99-OpenSSH_fixture\r\n' ;;
    *) printf 'SSH-2.0-OpenSSH_fixture\r\n' ;;
esac
"#,
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"MODE":"hi there"},"postAttachCommand":"exit 88"}"#,
    )?;
    let path = config(&f, "custom sshd_config")?;
    let remote = f.0.join("ssh");
    let shim = fs::read_to_string(&remote)?.patch(
        "#!/bin/sh\n",
        "#!/bin/sh\n[ \"$1\" = -o ] && [ \"$2\" = BatchMode=yes ] || exit 98\n",
    );
    script(&remote, &shim)?;
    for provider in ["local", "remote"] {
        let checked = |action, banner| {
            let mut c = command(&f, provider, action);
            c.env("RUNTIME_RESULT", r#"{"NetworkMode":"host"}"#)
                .env("BANNER", banner)
                .arg("--check")
                .arg("--sshd-config")
                .arg(&path);
            c
        };
        let banner = succeeded(checked("ssh-proxy", "stdout").output()?)?;
        assert_eq!(banner, b"SSH-2.0-OpenSSH_fixture\r\n");
        for banner in ["stdout", "legacy"] {
            let entry = succeeded(checked("ssh-config", banner).output()?)?;
            assert!(String::from_utf8(entry)?.contains(" --stdio --sshd-config "));
        }
        for banner in ["stderr", "incomplete"] {
            let output = checked("ssh-config", banner).output()?;
            assert!(!output.status.success());
            assert_eq!(output.stdout, [] as [u8; 0]);
            let error = String::from_utf8(output.stderr)?;
            assert!(
                error.contains("SSH identification line") && error.contains("sshd -i"),
                "{error}"
            );
        }
        // Inetd mode skips namespace inspection altogether, including when
        // the provider cannot report it for this container.
        succeeded(
            checked("ssh-config", "stdout")
                .env("RUNTIME_RESULT", "failure")
                .output()?,
        )?;
    }
    assert!(!f.0.join("network-inspections").exists());
    assert!(!f.0.join("user-env-probes").exists());
    for provider in ["local", "remote"] {
        let failure = f
            .command(provider)
            .args([
                "ssh-proxy",
                "demo",
                "--provider",
                provider,
                "--check",
                "--port",
                "22",
            ])
            .env("RUNTIME_RESULT", r#"{"NetworkMode":"host"}"#)
            .output()?;
        assert!(!failure.status.success());
        assert_eq!(failure.stdout, [] as [u8; 0]);
        assert!(String::from_utf8(failure.stderr)?.contains("cannot relay ports"));
    }
    Ok(())
}

#[test]
fn stdio_generates_and_reuses_one_valid_key_for_concurrent_connections() -> Result<()> {
    const CONNECTIONS: usize = 4;
    let f = fixture()?;
    let keygen = provider_fixture::host_tool("ssh-keygen")?;
    // All children must reach key generation while the destination is absent.
    script(
        &f.0.join("ssh-keygen"),
        r#"#!/bin/sh
: > "$HOME/keygen-ready.$$"
count_ready() { printf '%s\n' "$#"; }
i=0
while [ "$(count_ready "$HOME"/keygen-ready.*)" -lt "$CONNECTIONS" ]; do
    [ "$i" -lt 200 ] || exit 97
    i=$((i + 1))
    sleep 0.05
done
exec "$REAL_SSH_KEYGEN" "$@"
"#,
    )?;
    script(&f.0.join("sshd"), "#!/bin/sh\nprintf '%s\\0' \"$@\"\n")?;
    let children = (0..CONNECTIONS)
        .map(|_| {
            command(&f, "local", "ssh-proxy")
                .env("REAL_SSH_KEYGEN", &keygen)
                .env("CONNECTIONS", CONNECTIONS.to_string())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .collect::<std::io::Result<Vec<_>>>()?;

    let state = f.0.join(".local/state/sshpod-sshd");
    let key = state.join("ssh_host_ed25519_key");
    for child in children {
        let result = succeeded(child.wait_with_output()?)?;
        assert_hardened_options(&result, &key)?;
    }
    let public = succeeded(Command::new(&keygen).arg("-yf").arg(&key).output()?)?;
    assert!(public.starts_with(b"ssh-ed25519 "));
    let original = fs::metadata(&key)?;
    assert_eq!(original.permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(&state)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::read_dir(&state)?.count(), 1);
    assert_eq!(
        fs::read_dir(&f.0)?
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("keygen-ready."))
            .count(),
        CONNECTIONS
    );

    script(&f.0.join("ssh-keygen"), "#!/bin/sh\nexit 98\n")?;
    let next = succeeded(command(&f, "remote", "ssh-proxy").arg("--stdio").output()?)?;
    assert_hardened_options(&next, &key)?;
    assert_eq!(original.ino(), fs::metadata(&key)?.ino());
    assert_eq!(
        succeeded(Command::new(keygen).arg("-yf").arg(&key).output()?)?,
        public
    );
    Ok(())
}

fn assert_hardened_options(output: &[u8], key: &Path) -> Result<()> {
    let host_key = format!("HostKey={}", key.display());
    let mut expected = vec!["-i", "-f", "/dev/null"];
    for option in [
        host_key.as_str(),
        "AuthorizedKeysFile=.ssh/authorized_keys",
        "PasswordAuthentication=no",
        "KbdInteractiveAuthentication=no",
        "PubkeyAuthentication=yes",
        "UsePAM=no",
        "PidFile=none",
        "StrictModes=yes",
        "AllowAgentForwarding=yes",
        "Subsystem=sftp internal-sftp",
    ] {
        expected.extend(["-o", option]);
    }
    expected.push("");
    assert_eq!(
        std::str::from_utf8(output)?.split('\0').collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[test]
fn stdio_refuses_symlink_state_and_keys_without_touching_the_target() -> Result<()> {
    let f = fixture()?;
    script(&f.0.join("sshd"), "#!/bin/sh\nexit 0\n")?;
    let state_root = f.0.join("state");
    let state = state_root.join("sshpod-sshd");
    let target = f.0.join("unrelated-directory");
    fs::create_dir(&state_root)?;
    fs::create_dir(&target)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    symlink(&target, &state)?;
    let proxy = || {
        command(&f, "local", "ssh-proxy")
            .env("XDG_STATE_HOME", &state_root)
            .output()
    };
    let failure = proxy()?;
    assert!(!failure.status.success());
    assert!(String::from_utf8(failure.stderr)?.contains("refuses a symlink"));
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o755);
    assert_eq!(fs::read_dir(&target)?.count(), 0);

    fs::remove_file(&state)?;
    fs::create_dir(&state)?;
    let key = state.join("ssh_host_ed25519_key");
    for exists in [false, true] {
        let unrelated = target.join("unrelated-file");
        if exists {
            fs::write(&unrelated, b"unchanged")?;
        }
        symlink(&unrelated, &key)?;
        let failure = proxy()?;
        assert!(!failure.status.success());
        assert!(String::from_utf8(failure.stderr)?.contains("refuses a symlink"));
        assert_eq!(fs::read_link(&key)?, unrelated);
        if exists {
            assert_eq!(fs::read(unrelated)?, b"unchanged");
        } else {
            assert!(!unrelated.exists());
        }
        fs::remove_file(&key)?;
    }
    Ok(())
}

#[test]
fn stdio_forwards_safe_workspace_identity_markers_via_setenv() -> Result<()> {
    let f = fixture()?;
    script(&f.0.join("sshd"), "#!/bin/sh\nprintf '%s\\0' \"$@\"\n")?;
    let state = f.0.join(".local/state/sshpod-sshd");
    fs::create_dir_all(&state)?;
    fs::write(state.join("ssh_host_ed25519_key"), b"placeholder-key")?;
    let plain_dir = f.0.join("plain-folder");
    fs::create_dir_all(&plain_dir)?;
    let output = succeeded(
        command(&f, "local", "ssh-proxy")
            .current_dir(&plain_dir)
            .env("SSHPOD", "1")
            .env("SSHPOD_WORKSPACE_ID", "infra")
            .env("SSHPOD_WORKSPACE_UID", "deadbeef")
            .env("REMOTE_CONTAINERS", "true")
            .output()?,
    )?;
    let expected_plain = format!(
        "SetEnv=SSHPOD=1 SSHPOD_WORKSPACE_ID=infra SSHPOD_WORKSPACE_UID=deadbeef REMOTE_CONTAINERS=true SSHPOD_WORKSPACE_FOLDER={}",
        plain_dir.display()
    );
    let args: Vec<_> = std::str::from_utf8(&output)?.split('\0').collect();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["-o", expected_plain.as_str()]),
        "{args:?}"
    );
    // Unsafe identity values are dropped, and workspace folders with spaces are quoted.
    let spaced_dir = f.0.join("work tree");
    fs::create_dir_all(&spaced_dir)?;
    let hostile = succeeded(
        command(&f, "local", "ssh-proxy")
            .current_dir(&spaced_dir)
            .env("SSHPOD", "1")
            .env("SSHPOD_WORKSPACE_ID", "bad value")
            .env_remove("SSHPOD_WORKSPACE_UID")
            .env("REMOTE_CONTAINERS", "true")
            .output()?,
    )?;
    let expected_spaced = format!(
        "SetEnv=SSHPOD=1 REMOTE_CONTAINERS=true \"SSHPOD_WORKSPACE_FOLDER={}\"",
        spaced_dir.display()
    );
    let args: Vec<_> = std::str::from_utf8(&hostile)?.split('\0').collect();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["-o", expected_spaced.as_str()]),
        "{args:?}"
    );
    // Paths containing double quotes or backslashes are omitted for OpenSSH < 8.7 safety.
    for tricky in ["has\"quote", "has\\slash"] {
        let dir = f.0.join(tricky);
        fs::create_dir_all(&dir)?;
        let out = succeeded(
            command(&f, "local", "ssh-proxy")
                .current_dir(&dir)
                .env("SSHPOD", "1")
                .env("REMOTE_CONTAINERS", "true")
                .output()?,
        )?;
        let args: Vec<_> = std::str::from_utf8(&out)?.split('\0').collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "SetEnv=SSHPOD=1 REMOTE_CONTAINERS=true"]),
            "{tricky}: {args:?}"
        );
    }
    Ok(())
}

#[test]
fn verification_never_creates_or_chmods_managed_stdio_host_keys() -> Result<()> {
    let f = fixture()?;
    let podman = f.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?.patch(
        "case \"$1 $2\" in",
        r#"case "$*" in
    *sshpod-ssh-check-keys*) exit 0 ;;
    *sshpod-stage-ssh-environment*|*sshpod-ssh-authorize*) exit 91 ;;
esac
case "$1 $2" in"#,
    );
    script(&podman, &shim)?;
    script(
        &f.0.join("sshd"),
        "#!/bin/sh\nprintf 'SSH-2.0-fixture\\r\\n'\n",
    )?;
    succeeded(
        f.command("local")
            .args(["ssh-config", "demo", "--provider", "local"])
            .output()?,
    )?;
    let verify = || {
        f.command("local")
            .env_remove("XDG_STATE_HOME")
            .args(["ssh-config", "--verify", "demo", "--provider", "local"])
            .output()
    };
    let output = verify()?;
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr)?;
    assert!(
        error.contains("host key has not been initialized"),
        "{error}"
    );
    let state = f.0.join(".local/state/sshpod-sshd");
    assert!(!state.exists());
    fs::create_dir_all(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755))?;
    let key = state.join("ssh_host_ed25519_key");
    fs::write(&key, "fixture key")?;
    assert!(String::from_utf8(succeeded(verify()?)?)?.contains("received SSH banner"));
    assert_eq!(fs::metadata(&state)?.mode() & 0o777, 0o755);
    assert_eq!(fs::read_to_string(key)?, "fixture key");
    Ok(())
}

#[test]
fn up_warns_about_multiline_remote_env_without_showing_values() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","userEnvProbe":"none","remoteEnv":{"UF":"${localEnv:FIXTURE_LINES}"}}"#,
    )?;
    script(
        &f.0.join("custom podman"),
        include_str!("../../fixtures/podman-rebuild.sh"),
    )?;
    let output = f
        .command("local")
        .env("FIXTURE_LINES", "hidden-first\nhidden-last")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    let stderr = String::from_utf8(output.stderr.clone())?;
    succeeded(output)?;
    assert!(
        stderr.contains("[openssh-stdio-multiline] remoteEnv.\"UF\"")
            && stderr.contains("line break"),
        "{stderr}"
    );
    assert!(!stderr.contains("hidden-first") && !stderr.contains("hidden-last"));
    Ok(())
}

#[test]
fn stdio_warns_when_the_environment_is_staged_on_the_container_disk() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"FIXTURE_TOKEN":"fixture-staged-value"}}"#,
    )?;
    script(&f.0.join("sshd"), "#!/bin/sh\nprintf '%s\\n' \"$3\"\n")?;
    // A full or absent /dev/shm: only the fallback can hold the directory.
    script(
        &f.0.join("mktemp"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in */dev/shm/*) exit 1 ;; esac\nexec '{}' \"$@\"\n",
            provider_fixture::host_tool("mktemp")?.display()
        ),
    )?;
    let warning = "staged on the container's disk under /tmp because /dev/shm is not writable";
    for (filesystem, warned) in [("ext2/ext3", true), ("overlayfs", true), ("tmpfs", false)] {
        let output = command(&f, "local", "ssh-proxy")
            .env("STAGE_FILESYSTEM", filesystem)
            .output()?;
        let stderr = String::from_utf8(output.stderr.clone())?;
        let staged = String::from_utf8(succeeded(output)?)?;
        assert!(staged.starts_with("/tmp/sshpod-stdio."), "{staged}");
        assert_eq!(stderr.contains(warning), warned, "{filesystem}: {stderr}");
        assert!(!stderr.contains("fixture-staged-value"), "{stderr}");
        // The session still ran, and its private directory is gone.
        let directory = Path::new(staged.trim_end())
            .parent()
            .ok_or_else(|| anyhow::anyhow!("test fixture missing staging directory"))?;
        assert!(!directory.exists());
    }
    Ok(())
}

#[test]
fn stdio_falls_back_when_shared_memory_cannot_hold_the_environment() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"FIXTURE_TOKEN":"fixture-staged-value"}}"#,
    )?;
    script(
        &f.0.join("sshd"),
        "#!/bin/sh\nprintf '%s\\n' \"$3\"\ncat \"${3%/*}/environment\"\n",
    )?;
    // A full tmpfs still lets mktemp create the directory; only writing the
    // file fails. The shared-memory directory is simulated inside the
    // fixture, so the case is the same on a host without /dev/shm.
    let full = f.0.join("full-shm");
    script(
        &f.0.join("mktemp"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in */dev/shm/*) mkdir '{full}' && printf '%s\\n' '{full}'; exit ;; esac\nexec '{}' \"$@\"\n",
            provider_fixture::host_tool("mktemp")?.display(),
            full = full.display()
        ),
    )?;
    let refused = f.0.join("refused-reservation");
    script(
        &f.0.join("dd"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in *'of={}/'*) printf '%s\\n' \"$*\" >'{}'; exit 1 ;; esac\nexec '{}' \"$@\"\n",
            full.display(),
            refused.display(),
            provider_fixture::host_tool("dd")?.display()
        ),
    )?;
    let output = command(&f, "local", "ssh-proxy").output()?;
    let stderr = String::from_utf8(output.stderr.clone())?;
    let session = String::from_utf8(succeeded(output)?)?;
    let (staged, environment) = session
        .split_once('\n')
        .context("the session prints its staging path and environment")?;
    assert!(staged.starts_with("/tmp/sshpod-stdio."), "{staged}");
    // The session received the complete environment from the fallback.
    assert!(
        environment.contains("\"FIXTURE_TOKEN=fixture-staged-value\""),
        "{environment:?}"
    );
    assert!(!environment.contains('\0'), "{environment:?}");
    assert!(!stderr.contains("fixture-staged-value"), "{stderr}");
    // The directory that could not hold the file was given up while only
    // the reservation had been tried: no value was read into it.
    let attempt = fs::read_to_string(&refused)?;
    assert!(attempt.contains("if=/dev/zero"), "{attempt}");
    assert!(!full.exists());
    Ok(())
}

#[test]
fn staging_removes_the_environment_when_the_client_is_gone() -> Result<()> {
    use std::io::Write;

    let f = Fixture::new()?;
    let tools = f.0.join("staging-tools");
    fs::create_dir(&tools)?;
    let created = f.0.join("staging-directories");
    script(
        &tools.join("mktemp"),
        &format!(
            "#!/bin/sh\ndirectory=$('{}' \"$@\") || exit\nprintf '%s\\n' \"$directory\" >>'{}'\nprintf '%s\\n' \"$directory\"\n",
            provider_fixture::host_tool("mktemp")?.display(),
            created.display()
        ),
    )?;
    let mut search = vec![tools];
    search.extend(std::env::split_paths(
        &std::env::var_os("PATH").context("missing PATH")?,
    ));
    let payload = b"\n\n\n\"FIXTURE_TOKEN=fixture-staged-value\" \n";
    // Nobody reads the reply: the script meets a closed pipe when it reports
    // its directory, after the values are already staged.
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let mut stager = Command::new("/bin/sh")
        .args([
            "-c",
            include_str!("../../../src/podman/ssh_environment.sh"),
            "sshpod-stage-ssh-environment",
            &payload.len().to_string(),
        ])
        .env("PATH", std::env::join_paths(search)?)
        .stdin(Stdio::piped())
        .stdout(writer)
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = stager.stdin.take().context("staging stdin")?;
    input.write_all(payload)?;
    let status = stager.wait()?;
    drop(input);
    assert!(!status.success());
    let created = fs::read_to_string(created)?;
    let leftover: Vec<_> = created
        .lines()
        .filter(|directory| Path::new(directory).exists())
        .collect();
    for directory in &leftover {
        fs::remove_dir_all(directory)?;
    }
    assert_ne!(created, "");
    assert!(leftover.is_empty(), "{leftover:?}");
    Ok(())
}

#[test]
fn the_session_launcher_refuses_a_stage_it_cannot_trust_or_finish_reading() -> Result<()> {
    let f = Fixture::new()?;
    let launch = |stage: &Path| -> Result<String> {
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                include_str!("../../../src/cli/actions/ssh_stdio.sh"),
                "sshpod-stdio",
                "",
            ])
            .arg(stage)
            .stdin(Stdio::null())
            .output()?;
        assert!(!output.status.success());
        Ok(String::from_utf8(output.stderr)?)
    };
    let unreadable = "Cannot read the private OpenSSH stdio environment";
    assert!(launch(&f.0.join("missing-stage"))?.contains(unreadable));
    let stage = f.0.join("stage");
    fs::create_dir(&stage)?;
    assert!(launch(&stage)?.contains(unreadable));
    // Neither the directory nor the file may be reached through a link.
    fs::write(f.0.join("elsewhere"), "+/home/dev\n\n\n\n")?;
    std::os::unix::fs::symlink(f.0.join("elsewhere"), stage.join("environment"))?;
    assert!(launch(&stage)?.contains(unreadable));
    let linked = f.0.join("linked-stage");
    std::os::unix::fs::symlink(&stage, &linked)?;
    assert!(launch(&linked)?.contains(unreadable));
    // A payload cut short is not started with what arrived.
    fs::remove_file(stage.join("environment"))?;
    fs::write(stage.join("environment"), "+/home/dev\n\n")?;
    assert!(launch(&stage)?.contains("Incomplete private OpenSSH stdio environment"));
    Ok(())
}
