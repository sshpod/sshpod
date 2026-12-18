//! `exec --recover` and `ssh --recover`: a running container whose
//! configuration no longer parses or validates, without Podman.

use crate::Patch as _;
use std::{
    fs,
    io::Write,
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, ensure};

use super::{Fixture, ID, script};

#[path = "config_recovery/agent.rs"]
mod agent;
#[path = "config_recovery/d109.rs"]
mod d109;

#[path = "config_recovery/persistent.rs"]
mod persistent;
#[path = "config_recovery/reads.rs"]
mod reads;
#[path = "config_recovery/round_two.rs"]
mod round_two;
#[path = "config_recovery/subdir.rs"]
mod subdir;

const FINGERPRINT: &str = "v1:fixture";
const FOLDER: &str = "/saved folder";
const SESSION: &str = "1001:1002";
const NOTICE: &str = "Recovery session: the Dev Container configuration";
const UNKNOWN_USER: &str = "cannot recover: the session user of this container is unknown; repair the configuration from the provider or rebuild";
const UNKNOWN_FOLDER: &str = "cannot recover: the workspace folder of this container is unknown";
/// Where [`UNPARSABLE`] stops being UTF-8.
const UNPARSABLE_AT: &str = "could not be parsed at byte 47 (not UTF-8)";
/// The parser's own text, which only an ordinary session shows.
const PARSER_TEXT: &str = "configuration is not UTF-8";

/// Not UTF-8 inside a quoted field, with a value and terminal controls that
/// must never reach stderr.
const UNPARSABLE: &[u8] =
    b"{\"image\":\"alpine\",\"remoteEnv\":{\"MODE\":\"SENTINEL\xff\x1b[31m\"},\"postAttachCommand\":\"echo SENTINEL > \\\"$HOME/attached\\\"\"}";

/// Valid JSONC, rejected by validation at `/remoteEnv/MODE`.
const INVALID: &str = r#"{"image":"alpine","remoteUser":"dev","remoteEnv":{"MODE":"SENTINEL\u0000\u001b[31m"},"postAttachCommand":"echo SENTINEL > \"$HOME/attached\""}"#;

const VALID: &str = r#"{"image":"alpine","remoteUser":"dev","remoteEnv":{"MODE":"from-config"},"postAttachCommand":"echo attached > \"$HOME/attached\""}"#;

/// Logs every call, answers inspection with `$LABELS`, records session
/// arguments, counts probes and hooks, and runs a session's command locally
/// with its explicit environment. `CLIENT_ONLY` is not a container variable.
/// After the first inspection, the managed name refers to `$REPLACED` when it
/// is set; the original stays reachable by its full ID. `$HOOK_FAIL` fails
/// the attach hook.
const PODMAN: &str = r#"#!/bin/sh
unset CLIENT_ONLY
printf '%s\n' "$*" >> "$HOME/podman-calls"
case " $* " in *' sshpod-user-env-probe '*)
    echo probe >> "$HOME/probes"
    printf 'SSHPOD_USER_ENV_BEGIN\000SSHPOD_USER_ENV_END\000'
    exit 0 ;;
esac
case "$1 $2" in
'container exists') [ "$STATE" != missing ];;
'container inspect')
    [ "$STATE" != missing ] || exit 125
    id="$CID"
    case " $* " in *" $CID "*) ;; *)
        if [ -e "$HOME/inspected" ] && [ -n "${REPLACED-}" ]; then id="$REPLACED"; fi;;
    esac
    : > "$HOME/inspected"
    printf '[{"Id":"%s","Image":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"%s"%s}}}]' "$id" "$CID" "$STATE" "$TARGET" "$LABELS";;
 'image inspect') printf '["%s",%s]' "$CID" "${INHERITED_LABELS:-false}";;
'exec -i'|'exec -it')
    echo session >> "$HOME/sessions"
    printf '%s\n' "$@" > "$HOME/session-args"
    shift 2
    [ "$1" = --workdir ] || exit 93
    shift 2
    if [ "$1" = --user ]; then shift 2; fi
    while :; do
        case "$1" in
        --env) export "$2";;
        --env-file) while IFS= read -r line; do export "$line"; done < "$2";;
        *) break;;
        esac
        shift 2
    done
    [ "$1" = "$CID" ] || exit 93
    shift
    exec "$@";;
'exec --workdir') echo hook >> "$HOME/hooks"; [ -z "${HOOK_FAIL-}" ];;
*) exit 99;;
esac
"#;

type Setup = Box<dyn Fn(&Fixture) -> Result<()>>;

struct Labels<'a> {
    folder: Option<&'a str>,
    fingerprint: Option<&'a str>,
    mapping: Option<String>,
}

impl Default for Labels<'_> {
    fn default() -> Self {
        Self {
            folder: Some(FOLDER),
            fingerprint: Some(FINGERPRINT),
            mapping: Some(format!(
                "v1:{FINGERPRINT}:auto:{SESSION}:0:0:remoteUser=dev"
            )),
        }
    }
}

impl Labels<'_> {
    fn json(&self) -> Result<String> {
        let mut json = String::new();
        for (key, value) in [
            ("sshpod.folder", self.folder),
            ("sshpod.fingerprint", self.fingerprint),
            ("sshpod.user-mapping", self.mapping.as_deref()),
        ] {
            if let Some(value) = value {
                json.push(',');
                json.push_str(&serde_json::to_string(key)?);
                json.push(':');
                json.push_str(&serde_json::to_string(value)?);
            }
        }
        Ok(json)
    }
}

fn fixture(config: &[u8]) -> Result<Fixture> {
    let f = Fixture::new()?;
    script(&f.0.join("custom podman"), PODMAN)?;
    fs::create_dir(f.0.join("runtime"))?;
    fs::set_permissions(
        f.0.join("runtime"),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    fs::write(f.0.join("project/.devcontainer.json"), config)?;
    Ok(f)
}

/// `action` on the demo workspace, with `labels` on its container.
fn command(
    f: &Fixture,
    target: &str,
    labels: &Labels<'_>,
    action: &str,
    args: &[&str],
) -> Result<Command> {
    let mut command = f.command(target);
    command
        .env("XDG_RUNTIME_DIR", f.0.join("runtime"))
        .env("LABELS", labels.json()?)
        .env("SSHPOD_LOG_LEVEL", "error")
        .args([action, "demo", "--provider", target])
        .args(args);
    Ok(command)
}

fn run(
    f: &Fixture,
    target: &str,
    labels: &Labels<'_>,
    action: &str,
    args: &[&str],
) -> Result<Output> {
    Ok(command(f, target, labels, action, args)?.output()?)
}

/// Run `prelude` in the SSH shim before it runs the remote command `$6`.
fn ssh_prelude(f: &Fixture, prelude: &str) -> Result<()> {
    let ssh = f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?;
    let changed = shim.patch(
        "exec /bin/sh -c \"$6\"",
        &format!("{prelude}\nexec /bin/sh -c \"$6\""),
    );
    ensure!(changed != shim, "SSH fixture changed");
    script(&ssh, &changed)
}

/// Fail remote commands that match the shell `pattern` with `code`.
fn ssh_failure(f: &Fixture, pattern: &str, code: u8) -> Result<()> {
    ssh_prelude(f, &format!("case \"$6\" in {pattern}) exit {code};; esac"))
}

/// Record `path` as the configuration every target selected at creation.
fn save_selection(f: &Fixture, path: &str) -> Result<()> {
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    let saved = contents.patch(
        "/project'\n",
        &format!("/project'\n        devcontainer: '{path}'\n"),
    );
    ensure!(saved.matches("devcontainer:").count() == 2, "{saved}");
    fs::write(settings, saved)?;
    Ok(())
}

/// A failure that is reported as usual: no recovery notice or refusal, and
/// no hook or session.
fn assert_unrecovered(f: &Fixture, output: &Output, expected: &str, case: &str) -> Result<()> {
    let stderr = clean_stderr(output)?;
    assert!(!output.status.success(), "{case}: {stderr}");
    assert!(stderr.contains(expected), "{case}: {stderr}");
    assert!(!stderr.contains(NOTICE), "{case}: {stderr}");
    assert!(!stderr.contains("cannot recover"), "{case}: {stderr}");
    assert_eq!(count(f, "sessions")?, 0, "{case}");
    assert_eq!(count(f, "hooks")?, 0, "{case}");
    Ok(())
}

fn count(f: &Fixture, name: &str) -> Result<usize> {
    match fs::read_to_string(f.0.join(name)) {
        Ok(text) => Ok(text.lines().count()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

fn session_args(f: &Fixture) -> Result<Vec<String>> {
    Ok(fs::read_to_string(f.0.join("session-args"))?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// stderr carries neither configuration values nor terminal controls.
fn clean_stderr(output: &Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr.clone())?;
    ensure!(!stderr.contains("SENTINEL"), "{stderr}");
    ensure!(!stderr.contains('\x1b'), "{stderr:?}");
    Ok(stderr)
}

/// The session argument after `flag`.
fn session_arg(f: &Fixture, flag: &str) -> Result<Option<String>> {
    let args = session_args(f)?;
    Ok(args
        .iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned())
}

fn assert_identity(f: &Fixture) -> Result<()> {
    assert_eq!(session_arg(f, "--workdir")?.as_deref(), Some(FOLDER));
    assert_eq!(session_arg(f, "--user")?.as_deref(), Some(SESSION));
    Ok(())
}

#[test]
fn recovers_identical_unparsable_bytes_on_both_transports() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(UNPARSABLE)?;
        let labels = Labels::default();
        for (action, args) in [("exec", ["--", "true"].as_slice()), ("ssh", &[])] {
            let strict = run(&f, target, &labels, action, args)?;
            let case = format!("strict {action} on {target}");
            assert_unrecovered(&f, &strict, "failed to parse", &case)?;
            let stderr = clean_stderr(&strict)?;
            assert!(stderr.contains(PARSER_TEXT), "{case}: {stderr}");
            assert_eq!(count(&f, "probes")?, 0, "{case}");
        }

        let mut child = f
            .command(target)
            .env("XDG_RUNTIME_DIR", f.0.join("runtime"))
            .env("LABELS", labels.json()?)
            .env("SSHPOD_LOG_LEVEL", "error")
            .args(["exec", "demo", "--provider", target, "--recover", "--"])
            .args(["sh", "-c", "cat; exit 37"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing pipe")?
            .write_all(b"\0\xff\n")?;
        let output = child.wait_with_output()?;
        let stderr = clean_stderr(&output)?;
        assert_eq!(output.status.code(), Some(37), "{target}: {stderr}");
        assert_eq!(output.stdout, b"\0\xff\n", "{target}");
        // Shown at SSHPOD_LOG_LEVEL=error, once, with no parser text.
        let notice = format!(
            "{NOTICE} \".devcontainer.json\" {UNPARSABLE_AT}; running as {SESSION} in the recorded workspace folder without remoteUser, remoteEnv, userEnvProbe, or postAttachCommand"
        );
        assert_eq!(stderr.matches(&notice).count(), 1, "{target}: {stderr}");
        assert!(!stderr.contains(PARSER_TEXT), "{target}: {stderr}");
        assert_identity(&f)?;
        assert_eq!(count(&f, "sessions")?, 1, "{target}");
        assert_eq!(count(&f, "probes")?, 0, "{target}");
        assert_eq!(count(&f, "hooks")?, 0, "{target}");
    }
    Ok(())
}

#[test]
fn ssh_recovery_skips_the_attach_hook_and_the_probe() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(INVALID.as_bytes())?;
        let output = run(&f, target, &Labels::default(), "ssh", &["--recover"])?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "{NOTICE} \".devcontainer.json\" failed validation at \"/remoteEnv\";"
            )),
            "{target}: {stderr}"
        );
        assert_identity(&f)?;
        // The preferred-shell script ends the arguments: no probe-selected
        // startup flags follow it.
        assert_eq!(
            session_args(&f)?.last().map(String::as_str),
            Some("sh"),
            "{target}"
        );
        assert!(!f.0.join("attached").exists(), "{target}");
        assert_eq!(count(&f, "hooks")?, 0, "{target}");
        assert_eq!(count(&f, "probes")?, 0, "{target}");
        assert_eq!(count(&f, "sessions")?, 1, "{target}");
    }
    Ok(())
}

#[test]
fn recovery_requires_the_recorded_session_identity_and_folder() -> Result<()> {
    let stale = format!("v1:v1:previous:auto:{SESSION}:0:0:remoteUser=dev");
    let mapped = |state: &str| Labels {
        mapping: Some(format!("v1:{FINGERPRINT}:{state}")),
        ..Labels::default()
    };
    let mut refusals = vec![
        // Each numeric selector component is checked on its own against the
        // recorded session UID:GID (1001:1002).
        (mapped("auto:1001:1002:0:0:remoteUser=1003"), UNKNOWN_USER),
        (
            mapped("auto:1001:1002:0:0:remoteUser=dev:1003"),
            UNKNOWN_USER,
        ),
        (
            mapped("auto:1001:1002:0:0:remoteUser=1003:1002"),
            UNKNOWN_USER,
        ),
        (mapped("auto:1001:1002:0:0:containerUser=dev"), UNKNOWN_USER),
        (mapped("auto:1001:1002:0:0:imageUser=dev"), UNKNOWN_USER),
        (mapped("explicit"), UNKNOWN_USER),
        (mapped("disabled"), UNKNOWN_USER),
        (mapped("root"), UNKNOWN_USER),
        (mapped("rootful"), UNKNOWN_USER),
    ];
    refusals.extend([
        (
            Labels {
                mapping: None,
                ..Labels::default()
            },
            UNKNOWN_USER,
        ),
        (
            Labels {
                mapping: Some(stale),
                ..Labels::default()
            },
            UNKNOWN_USER,
        ),
        (
            Labels {
                fingerprint: None,
                ..Labels::default()
            },
            UNKNOWN_USER,
        ),
        (
            Labels {
                folder: None,
                ..Labels::default()
            },
            UNKNOWN_FOLDER,
        ),
        (
            Labels {
                folder: Some("saved folder"),
                ..Labels::default()
            },
            UNKNOWN_FOLDER,
        ),
        (
            Labels {
                folder: Some("/saved\nfolder"),
                ..Labels::default()
            },
            UNKNOWN_FOLDER,
        ),
        (
            Labels {
                folder: Some("/saved\0folder"),
                ..Labels::default()
            },
            UNKNOWN_FOLDER,
        ),
    ]);
    for target in ["local", "remote"] {
        for (labels, expected) in &refusals {
            for (action, args) in [
                ("exec", ["--recover", "--", "true"].as_slice()),
                ("ssh", &["--recover"]),
            ] {
                let f = fixture(UNPARSABLE)?;
                let case = format!("{action} {args:?} on {target} with {:?}", labels.mapping);
                let output = run(&f, target, labels, action, args)?;
                assert!(!output.status.success(), "{case}");
                let stderr = clean_stderr(&output)?;
                assert!(
                    stderr.contains(&format!(
                        "the Dev Container configuration \".devcontainer.json\" {UNPARSABLE_AT}; {expected}"
                    )),
                    "{case}: {stderr}"
                );
                // The refusal carries the safe summary, not the parser's text.
                assert!(!stderr.contains(PARSER_TEXT), "{case}: {stderr}");
                assert!(!stderr.contains(NOTICE), "{case}: {stderr}");
                assert_eq!(count(&f, "sessions")?, 0, "{case}");
                assert_eq!(count(&f, "hooks")?, 0, "{case}");
                assert_eq!(count(&f, "probes")?, 0, "{case}");
            }
        }
    }
    Ok(())
}

#[test]
fn recovery_keeps_explicit_overrides_and_drops_workspace_markers() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(INVALID.as_bytes())?;
        let file = f.0.join("session.env");
        fs::write(&file, "FROM_FILE=file value\n")?;
        let file = file.display().to_string();
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &[
                "--recover",
                "--env",
                "OVERRIDE=explicit",
                "--env",
                "SSHPOD_WORKSPACE_ID=forged",
                "--env-file",
                &file,
                "--",
                "/bin/sh",
                "-c",
                r#"printf '%s|%s|%s|%s\n' "$OVERRIDE" "$FROM_FILE" "${SSHPOD_WORKSPACE_ID-unset}" "${MODE-unset}""#,
            ],
        )?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            "explicit|file value|unset|unset\n",
            "{target}"
        );
        let args = session_args(&f)?;
        assert!(!args.iter().any(|arg| arg.contains("forged")), "{target}");
        assert!(!args.iter().any(|arg| arg.starts_with("MODE=")), "{target}");
    }
    Ok(())
}

#[test]
fn recover_with_a_loadable_configuration_is_an_ordinary_session() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(VALID.as_bytes())?;
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &[
                "--recover",
                "--",
                "/bin/sh",
                "-c",
                r#"printf '%s\n' "$MODE""#,
            ],
        )?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert_eq!(output.stdout, b"from-config\n", "{target}");
        assert!(!stderr.contains(NOTICE), "{target}: {stderr}");
        assert_identity(&f)?;
        // Local exec applies the probe; SSH exec never runs it.
        assert_eq!(count(&f, "probes")?, usize::from(target == "local"));

        // A later failure is reported as usual, never retried as recovery.
        let changed = Labels {
            mapping: Some(format!(
                "v1:{FINGERPRINT}:auto:{SESSION}:0:0:remoteUser=other"
            )),
            ..Labels::default()
        };
        let output = run(&f, target, &changed, "exec", &["--recover", "--", "true"])?;
        assert!(!output.status.success(), "{target}");
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains("remoteUser changed since creation"),
            "{target}: {stderr}"
        );
        assert!(!stderr.contains(NOTICE), "{target}: {stderr}");
        assert_eq!(count(&f, "sessions")?, 1, "{target}");
    }
    Ok(())
}

#[test]
fn only_a_read_configuration_that_fails_to_load_is_recoverable() -> Result<()> {
    let nested = |f: &Fixture| -> Result<()> {
        fs::remove_file(f.0.join("project/.devcontainer.json"))?;
        for name in ["one", "two"] {
            let directory = f.0.join("project/.devcontainer").join(name);
            fs::create_dir_all(&directory)?;
            fs::write(directory.join("devcontainer.json"), UNPARSABLE)?;
        }
        Ok(())
    };
    let cases: Vec<(&str, &[&str], Setup, &str)> = vec![
        (
            "missing",
            &["local", "remote"],
            Box::new(|f: &Fixture| Ok(fs::remove_file(f.0.join("project/.devcontainer.json"))?)),
            "no Dev Container configuration found",
        ),
        (
            "ambiguous",
            &["local", "remote"],
            Box::new(nested),
            "multiple Dev Container configurations found",
        ),
        (
            "selected configuration disappeared",
            &["local", "remote"],
            Box::new(|f: &Fixture| save_selection(f, ".devcontainer/gone/devcontainer.json")),
            ".devcontainer/gone/devcontainer.json",
        ),
        (
            "unreachable during discovery",
            &["remote"],
            Box::new(|f: &Fixture| ssh_failure(f, "*'test -f'*", 255)),
            "Dev Container discovery",
        ),
        (
            "provider variable",
            &["remote"],
            Box::new(|f: &Fixture| {
                fs::write(
                    f.0.join("project/.devcontainer.json"),
                    r#"{"image":"alpine","containerEnv":{"A":"${localEnv:IDENT}"}}"#,
                )?;
                ssh_failure(f, "*IDENT*", 42)
            }),
            "reading variables on provider \"remote\" failed",
        ),
    ];
    for (case, targets, setup, expected) in &cases {
        for target in *targets {
            let f = fixture(UNPARSABLE)?;
            setup(&f)?;
            let output = run(
                &f,
                target,
                &Labels::default(),
                "exec",
                &["--recover", "--", "true"],
            )?;
            assert_unrecovered(&f, &output, expected, &format!("{case} on {target}"))?;
        }
    }
    Ok(())
}

#[test]
fn a_local_substitution_failure_is_not_recoverable() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = fixture(br#"{"image":"alpine","remoteUser":"dev","name":"${localEnv:IDENT}"}"#)?;
    let output = command(
        &f,
        "local",
        &Labels::default(),
        "exec",
        &["--recover", "--", "true"],
    )?
    .env("IDENT", OsStr::from_bytes(b"SENTINEL\xff"))
    .output()?;
    assert_unrecovered(
        &f,
        &output,
        "host variable is not valid UTF-8",
        "local substitution",
    )
}

/// An interrupted rebuild has not settled which container the workspace
/// runs, so it blocks recovery like every other session.
#[test]
fn an_interrupted_rebuild_blocks_recovery() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(UNPARSABLE)?;
        let settings = f.0.join("sshpod/config.yaml");
        let contents = fs::read_to_string(&settings)?;
        let journal = format!(
            "\n      {target}:\n        rebuild:\n          token: 0123456789abcdef0123456789abcdef\n          original: {ID}\n          wasRunning: true\n          replacement: null\n          committed: false"
        );
        let interrupted = contents.replacen(&format!("\n      {target}:"), &journal, 1);
        ensure!(interrupted != contents, "journal recorded");
        fs::write(&settings, interrupted)?;
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        assert_unrecovered(
            &f,
            &output,
            &format!("interrupted rebuild; run sshpod rebuild demo --provider {target}"),
            target,
        )?;
        assert_eq!(count(&f, "podman-calls")?, 0, "{target}");
    }
    Ok(())
}

#[test]
fn recovery_targets_the_inspected_container_by_its_full_id() -> Result<()> {
    let replaced = "b".repeat(64);
    for target in ["local", "remote"] {
        let f = fixture(INVALID.as_bytes())?;
        let output = command(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?
        .env("REPLACED", &replaced)
        .output()?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert!(f.0.join("inspected").exists(), "{target}");
        let args = session_args(&f)?;
        assert!(args.contains(&ID.to_owned()), "{target}: {args:?}");
        assert!(!args.contains(&replaced), "{target}: {args:?}");
    }
    Ok(())
}

/// `--recover` with a configuration that loads attaches once: one probe, one
/// postAttachCommand, and a failing hook is reported, never retried as a
/// recovery session.
#[test]
fn ssh_recover_with_a_valid_configuration_attaches_once() -> Result<()> {
    for target in ["local", "remote"] {
        for failing in [false, true] {
            let f = fixture(VALID.as_bytes())?;
            let case = format!("{target}, failing hook: {failing}");
            let mut ssh = command(&f, target, &Labels::default(), "ssh", &["--recover"])?;
            if failing {
                ssh.env("HOOK_FAIL", "1");
            }
            let output = ssh.output()?;
            let stderr = String::from_utf8(output.stderr)?;
            assert_eq!(output.status.success(), !failing, "{case}: {stderr}");
            assert!(!stderr.contains(NOTICE), "{case}: {stderr}");
            assert_eq!(count(&f, "probes")?, 1, "{case}");
            assert_eq!(count(&f, "hooks")?, 1, "{case}");
            assert_eq!(count(&f, "sessions")?, usize::from(!failing), "{case}");
        }
    }
    Ok(())
}

#[test]
fn recovery_inherits_what_remote_env_null_removes() -> Result<()> {
    let print = r#"printf '%s\n' "${INHERITED-unset}""#;
    let removing = VALID.patch(r#""MODE":"from-config""#, r#""INHERITED":null"#);
    let invalid = INVALID.patch(r#""MODE""#, r#""INHERITED":null,"MODE""#);
    for target in ["local", "remote"] {
        for (config, args, expected) in [
            (&removing, [].as_slice(), "unset\n"),
            (&invalid, &["--recover"], "from-container\n"),
            (
                &invalid,
                &["--recover", "--env", "INHERITED=explicit"],
                "explicit\n",
            ),
        ] {
            let f = fixture(config.as_bytes())?;
            let mut args = args.to_vec();
            args.extend(["--", "/bin/sh", "-c", print]);
            let output = command(&f, target, &Labels::default(), "exec", &args)?
                .env("INHERITED", "from-container")
                .output()?;
            let stderr = clean_stderr(&output)?;
            assert!(output.status.success(), "{target} {args:?}: {stderr}");
            assert_eq!(
                String::from_utf8(output.stdout)?,
                expected,
                "{target} {args:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn recovery_reads_an_inherited_override_from_the_client() -> Result<()> {
    let args = [
        "--recover",
        "--env",
        "CLIENT_ONLY",
        "--",
        "/bin/sh",
        "-c",
        r#"printf '%s\n' "${CLIENT_ONLY-unset}""#,
    ];
    for target in ["local", "remote"] {
        let f = fixture(INVALID.as_bytes())?;
        let output = command(&f, target, &Labels::default(), "exec", &args)?
            .env("CLIENT_ONLY", "client value")
            .output()?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert_eq!(output.stdout, b"client value\n", "{target}");

        let f = fixture(INVALID.as_bytes())?;
        let output = command(&f, target, &Labels::default(), "exec", &args)?
            .env_remove("CLIENT_ONLY")
            .output()?;
        assert_unrecovered(
            &f,
            &output,
            "client environment variable CLIENT_ONLY is not available",
            target,
        )?;
        assert_eq!(count(&f, "podman-calls")?, 0, "{target}");
    }
    Ok(())
}

/// A recorded folder is used verbatim: bidirectional controls are neither
/// control characters nor printed, so they do not invalidate the label.
#[test]
fn a_recorded_folder_with_bidirectional_controls_is_used_verbatim() -> Result<()> {
    let folder = "/saved\u{202e}folder";
    for target in ["local", "remote"] {
        let f = fixture(INVALID.as_bytes())?;
        let labels = Labels {
            folder: Some(folder),
            ..Labels::default()
        };
        let output = run(&f, target, &labels, "exec", &["--recover", "--", "true"])?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{target}: {stderr}");
        assert!(!stderr.contains('\u{202e}'), "{target}: {stderr:?}");
        assert_eq!(
            session_arg(&f, "--workdir")?.as_deref(),
            Some(folder),
            "{target}"
        );
    }
    Ok(())
}

/// A repository-chosen key may itself be a secret: neither the notice, the
/// refusal, nor the saved log names it, and the log keeps only the kind of
/// failure, written before the session replaces the process.
#[test]
fn failed_loads_are_logged_without_repository_data() -> Result<()> {
    let secret_key = r#"{"image":"alpine","secrets":{"API_TOKEN=SENTINEL":{}}}"#;
    let configs = [
        (
            secret_key.as_bytes(),
            "failed validation at \"/secrets\"",
            "The Dev Container configuration failed validation",
        ),
        (
            UNPARSABLE,
            UNPARSABLE_AT,
            "Could not parse the Dev Container configuration",
        ),
    ];
    for target in ["local", "remote"] {
        for (config, summary, kind) in configs {
            for recorded in [true, false] {
                let f = fixture(config)?;
                let labels = Labels {
                    mapping: recorded.then(|| Labels::default().mapping).flatten(),
                    ..Labels::default()
                };
                let case = format!("{kind} on {target}, recorded identity: {recorded}");
                let output = run(&f, target, &labels, "exec", &["--recover", "--", "true"])?;
                assert_eq!(output.status.success(), recorded, "{case}");
                let stderr = clean_stderr(&output)?;
                assert!(
                    stderr.contains(&format!(
                        "the Dev Container configuration \".devcontainer.json\" {summary};"
                    )),
                    "{case}: {stderr}"
                );
                assert_eq!(count(&f, "sessions")?, usize::from(recorded), "{case}");

                let logs = run(&f, target, &labels, "logs", &[])?;
                let log = String::from_utf8(logs.stdout)?;
                assert!(logs.status.success(), "{case}");
                for line in [
                    format!("Configuration load for --recover began for demo/{target}"),
                    kind.to_owned(),
                    "Configuration load for --recover failed".to_owned(),
                ] {
                    assert!(log.contains(&line), "{case}: {log}");
                }
                assert_eq!(log.contains(NOTICE), recorded, "{log}");
                assert!(!log.contains("SENTINEL"), "{case}: {log}");
                assert!(!log.contains("API_TOKEN"), "{case}: {log}");
            }
        }
    }
    Ok(())
}

#[test]
fn a_rebuild_that_fails_to_load_the_configuration_leaves_recovery_available() -> Result<()> {
    for target in ["local", "remote"] {
        let f = fixture(UNPARSABLE)?;
        let settings = f.0.join("sshpod/config.yaml");
        let before = fs::read(&settings)?;
        let rebuild = run(&f, target, &Labels::default(), "rebuild", &[])?;
        assert!(!rebuild.status.success());
        let stderr = clean_stderr(&rebuild)?;
        assert!(stderr.contains("failed to parse"), "{stderr}");
        // No journal: the configuration loads before the rebuild records one.
        assert_eq!(fs::read(&settings)?, before);
        let output = run(
            &f,
            target,
            &Labels::default(),
            "exec",
            &["--recover", "--", "true"],
        )?;
        let stderr = clean_stderr(&output)?;
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.contains(NOTICE), "{stderr}");
        assert_eq!(
            fs::read_to_string(f.0.join("podman-calls"))?
                .lines()
                .filter(|call| call.starts_with("exec -i"))
                .count(),
            1
        );
        assert!(session_args(&f)?.contains(&ID.to_owned()));
    }
    Ok(())
}
