//! Capture a user's shell environment inside a workspace container.
//!
//! One `podman exec` runs a fixed script as the session user, with closed
//! stdin, no TTY, and only the container's own environment. Under one
//! in-container deadline, the script resolves the user's UID (a failure fails
//! the probe), looks up its login shell in `/etc/passwd` (absent, empty, or
//! relative falls back to `/bin/sh`), and runs it in the requested mode with
//! a fixed command that frames `env -0` between markers, so startup-file
//! output cannot corrupt the records. No caller value is interpolated into
//! any script. Neither output stream is ever shown, logged, or returned in an
//! error; only the parsed variables leave this module.

use std::{collections::BTreeMap, fmt, process::ExitStatus, time::Duration};

use crate::provider::{Executor, WithheldOutput};

/// The largest capture sshpod accepts.
pub(crate) const OUTPUT_LIMIT: usize = 1024 * 1024;

/// The client deadline. The guard also applies it inside the container when
/// `timeout` works there.
const TIMEOUT: Duration = Duration::from_secs(30);

const BEGIN: &[u8] = b"SSHPOD_USER_ENV_BEGIN\0";
/// The begin marker as a whole record, without its terminating NUL.
const BEGIN_RECORD: &[u8] = b"SSHPOD_USER_ENV_BEGIN";
const END: &[u8] = b"SSHPOD_USER_ENV_END";

/// The `$0` of both probe scripts, which also identifies the probe in process lists.
const PROBE_NAME: &str = "sshpod-user-env-probe";

/// The exit status of [`SCRIPT`] when the session user's UID is unknown.
const UNKNOWN_UID: i32 = 123;

// Runs under `/bin/sh` in the container. Positional parameters: SCRIPT, its
// `$0`, and SCRIPT's own parameters. It puts all of SCRIPT, the UID and
// passwd lookups included, under the deadline: `-k` follows TERM with KILL so
// a startup process that ignores TERM still ends; plain `timeout` is the
// fallback where `-k` is unsupported, and no limit where `timeout` fails.
// Like SCRIPT, it assigns no variable.
const GUARD: &str = r#"if timeout -k 5 30 true >/dev/null 2>&1; then
    exec timeout -k 5 30 /bin/sh -c "$@"
fi
if timeout 30 true >/dev/null 2>&1; then
    exec timeout 30 /bin/sh -c "$@"
fi
exec /bin/sh -c "$@"
"#;

// Positional parameters: the fixed shell flags, `-c`, and the capture
// command. This shell's environment is the one being measured, and assigning
// a name it inherited would change the exported value, so the script assigns
// no variable: the lookups run in a subshell and the login shell becomes the
// first positional parameter, a separate argument of `exec`, never part of a
// command string. A failed or empty `id -u` prints `:`, which no passwd
// field can hold, and exits with UNKNOWN_UID; only a known UID whose passwd
// shell is missing or relative falls back to `/bin/sh`.
const SCRIPT: &str = r#"set -- "$(
    uid=$(id -u 2>/dev/null) && [ -n "$uid" ] || { printf ':'; exit 0; }
    [ -r /etc/passwd ] || exit 0
    while IFS=: read -r _name _password id _group _gecos _home shell || [ -n "$_name" ]; do
        if [ "$id" = "$uid" ]; then printf '%s' "$shell"; exit 0; fi
    done < /etc/passwd
)" "$@"
case $1 in
    :) exit 123 ;;
    /*) ;;
    *) shift; set -- /bin/sh "$@" ;;
esac
exec "$@" 2>/dev/null
"#;

// Run by the user's shell, whatever its syntax: one command word plus one
// single-quoted argument parses the same in POSIX shells, csh, and fish.
const CAPTURE: &str = r#"/bin/sh -c 'printf "SSHPOD_USER_ENV_BEGIN\000"; env -0 && printf "SSHPOD_USER_ENV_END\000"'"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShellMode {
    Login,
    Interactive,
    LoginInteractive,
}

impl ShellMode {
    /// Fixed flags that select this startup in POSIX-style shells.
    pub(crate) const fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Login => &["-l"],
            Self::Interactive => &["-i"],
            Self::LoginInteractive => &["-l", "-i"],
        }
    }
}

/// Why a capture could not be parsed. Never carries output bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InvalidCapture {
    TooLarge,
    MissingBegin,
    /// More than one begin marker: the frame sshpod wrote cannot be told apart.
    Ambiguous,
    MissingEnd,
    Unterminated,
}

impl fmt::Display for InvalidCapture {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::TooLarge => "its output exceeded 1 MiB",
            Self::MissingBegin => "its output did not contain the environment",
            Self::Ambiguous => "its output contained more than one environment",
            Self::MissingEnd => "its output ended before the environment was complete",
            Self::Unterminated => "its output ended inside an environment record",
        })
    }
}

/// Why a probe failed. Never carries output bytes.
#[derive(Debug)]
pub(crate) enum CaptureFailure {
    Start(anyhow::Error),
    TimedOut(Duration),
    Disconnected,
    Exited(ExitStatus),
    Invalid(InvalidCapture),
}

impl fmt::Display for CaptureFailure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(error) => write!(out, "the probe could not run: {error:#}"),
            Self::TimedOut(after) => write!(out, "timed out after {} seconds", after.as_secs()),
            Self::Disconnected => out.write_str("the provider connection failed"),
            Self::Exited(status) => match status.code() {
                Some(126 | 127) => {
                    write!(out, "the login shell or env -0 could not be run ({status})")
                }
                Some(UNKNOWN_UID) => write!(
                    out,
                    "the session user's UID could not be determined with id -u ({status})"
                ),
                Some(124) => write!(out, "the in-container time limit stopped it ({status})"),
                Some(137) => write!(
                    out,
                    "it was killed, for example by the in-container time limit ({status})"
                ),
                _ => write!(out, "the shell exited unsuccessfully ({status})"),
            },
            Self::Invalid(invalid) => write!(out, "{invalid}"),
        }
    }
}

impl std::error::Error for CaptureFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

pub(crate) fn capture(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
    mode: ShellMode,
) -> Result<BTreeMap<String, String>, CaptureFailure> {
    // The CLI integration fixture runs a separate process. Its private switch
    // selects a fixed shorter bound; no environment value can extend or disable it.
    let timeout = if std::env::var("SSHPOD_TEST_SHORT_USER_ENV_PROBE_TIMEOUT").as_deref() == Ok("1")
    {
        Duration::from_secs(1)
    } else {
        TIMEOUT
    };
    capture_within(executor, container, user, mode, timeout)
}

fn capture_within(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
    mode: ShellMode,
    timeout: Duration,
) -> Result<BTreeMap<String, String>, CaptureFailure> {
    let output = executor
        .withheld_output(
            &executor.provider().podman(),
            &probe_args(container, user, mode),
            "userEnvProbe",
            OUTPUT_LIMIT,
            timeout,
        )
        .map_err(CaptureFailure::Start)?;
    match output {
        WithheldOutput::Completed(status, bytes) if status.success() => {
            parse(&bytes).map_err(CaptureFailure::Invalid)
        }
        WithheldOutput::Completed(status, _) => Err(CaptureFailure::Exited(status)),
        WithheldOutput::TimedOut => Err(CaptureFailure::TimedOut(timeout)),
        WithheldOutput::Exceeded => Err(CaptureFailure::Invalid(InvalidCapture::TooLarge)),
        WithheldOutput::Disconnected => Err(CaptureFailure::Disconnected),
    }
}

fn probe_args(container: &str, user: Option<&str>, mode: ShellMode) -> Vec<String> {
    let mut args = vec!["exec".to_owned()];
    if let Some(user) = user {
        args.extend(["--user".to_owned(), user.to_owned()]);
    }
    args.extend(
        [
            container, "/bin/sh", "-c", GUARD, PROBE_NAME, SCRIPT, PROBE_NAME,
        ]
        .map(str::to_owned),
    );
    args.extend(mode.flags().iter().map(|flag| (*flag).to_owned()));
    args.extend(["-c", CAPTURE].map(str::to_owned));
    args
}

/// Parse a framed `env -0` capture. Records split at NUL and their first `=`;
/// empty values, further `=`, and line breaks are kept. Records that are not
/// UTF-8 or whose name is not a shell identifier (such as exported
/// `BASH_FUNC_name%%` functions) are ignored, and a later duplicate wins.
/// Bytes before the first begin marker are startup-file output and are
/// ignored. Inside the frame only a whole record counts as a marker, so a
/// value that contains marker text is data; a begin record there, or a begin
/// marker in the output after the frame, is a second frame and makes the
/// capture ambiguous.
pub(crate) fn parse(output: &[u8]) -> Result<BTreeMap<String, String>, InvalidCapture> {
    if output.len() > OUTPUT_LIMIT {
        return Err(InvalidCapture::TooLarge);
    }
    let start = find(output, BEGIN).ok_or(InvalidCapture::MissingBegin)?;
    let mut rest = output
        .get(start + BEGIN.len()..)
        .ok_or(InvalidCapture::MissingBegin)?;
    let mut variables = BTreeMap::new();
    loop {
        let mut pieces = rest.splitn(2, |byte| *byte == 0);
        let record = pieces.next().unwrap_or_default();
        // A record without a terminating NUL ends the output.
        let Some(following) = pieces.next() else {
            return Err(if record.is_empty() {
                InvalidCapture::MissingEnd
            } else {
                InvalidCapture::Unterminated
            });
        };
        if record == BEGIN_RECORD {
            return Err(InvalidCapture::Ambiguous);
        }
        if record == END {
            // Only startup-file output follows the frame.
            return match find(following, BEGIN) {
                Some(_) => Err(InvalidCapture::Ambiguous),
                None => Ok(variables),
            };
        }
        if let Some((name, value)) = entry(record) {
            variables.insert(name.to_owned(), value.to_owned());
        }
        rest = following;
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn entry(record: &[u8]) -> Option<(&str, &str)> {
    let (name, value) = std::str::from_utf8(record).ok()?.split_once('=')?;
    is_identifier(name).then_some((name, value))
}

fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        os::unix::process::ExitStatusExt,
        path::{Path, PathBuf},
        process::{Command, ExitStatus, Stdio},
        time::Duration,
    };

    #[cfg(target_os = "linux")]
    use std::time::Instant;

    use anyhow::{Context, Result, ensure};

    use super::{
        BEGIN, CAPTURE, CaptureFailure, GUARD, InvalidCapture, OUTPUT_LIMIT, PROBE_NAME, SCRIPT,
        ShellMode, UNKNOWN_UID, capture_within, parse, probe_args,
    };

    /// The last line of SCRIPT: start the login shell.
    const EXEC_SHELL: &str = "exec \"$@\" 2>/dev/null\n";
    use crate::provider::{Executor, Provider};

    fn framed(records: &[u8]) -> Vec<u8> {
        let mut output = b"profile chatter\n".to_vec();
        output.extend_from_slice(BEGIN);
        output.extend_from_slice(records);
        output.extend_from_slice(b"SSHPOD_USER_ENV_END\0logout chatter");
        output
    }

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn keeps_values_verbatim_and_ignores_output_around_the_markers() -> Result<()> {
        let output = framed(
            "PATH=/opt/tool/bin:/usr/bin\0EMPTY=\0EQUALS=a=b=c\0LINES=one\ntwo\0\
             UNICODE=caf\u{e9} \u{2603}\0_UNDERSCORE1=x\0"
                .as_bytes(),
        );
        assert_eq!(
            parse(&output).map_err(|e| anyhow::anyhow!("{e}"))?,
            map(&[
                ("PATH", "/opt/tool/bin:/usr/bin"),
                ("EMPTY", ""),
                ("EQUALS", "a=b=c"),
                ("LINES", "one\ntwo"),
                ("UNICODE", "caf\u{e9} \u{2603}"),
                ("_UNDERSCORE1", "x"),
            ])
        );
        Ok(())
    }

    #[test]
    fn ignores_invalid_names_non_utf8_records_and_keeps_the_last_duplicate() -> Result<()> {
        let mut records = b"BASH_FUNC_greet%%=() {  echo hi\n}\0".to_vec();
        records.extend_from_slice(b"1DIGIT=x\0DASH-NAME=x\0=novalue\0NOEQUALS\0");
        records.extend_from_slice("N\u{e9}=x\0 SPACE=x\0".as_bytes());
        records.extend_from_slice(b"BINARY=\xff\xfe\0\xffNAME=x\0");
        records.extend_from_slice(b"DUP=first\0DUP=second\0");
        let output = framed(&records);
        assert_eq!(
            parse(&output).map_err(|e| anyhow::anyhow!("{e}"))?,
            map(&[("DUP", "second")])
        );
        Ok(())
    }

    #[test]
    fn rejects_missing_markers_and_terminators() {
        let unterminated = [BEGIN, b"A=1"].concat();
        let missing_end = [BEGIN, b"A=1\0"].concat();
        let end_without_nul = [BEGIN, b"A=1\0SSHPOD_USER_ENV_END"].concat();
        for (output, expected) in [
            (
                b"A=1\0SSHPOD_USER_ENV_END\0".to_vec(),
                InvalidCapture::MissingBegin,
            ),
            (Vec::new(), InvalidCapture::MissingBegin),
            (
                b"SSHPOD_USER_ENV_BEGIN".to_vec(),
                InvalidCapture::MissingBegin,
            ),
            (BEGIN.to_vec(), InvalidCapture::MissingEnd),
            (missing_end, InvalidCapture::MissingEnd),
            (unterminated, InvalidCapture::Unterminated),
            (end_without_nul, InvalidCapture::Unterminated),
        ] {
            assert_eq!(parse(&output).err(), Some(expected), "{output:?}");
        }
    }

    #[test]
    fn rejects_a_second_genuine_frame() {
        let first = framed(b"PATH=/first/bin\0");
        let second = framed(b"PATH=/second/bin\0");
        for output in [
            [first.as_slice(), second.as_slice()].concat(),
            // Back to back, without output between the frames.
            [
                BEGIN,
                b"PATH=/first/bin\0SSHPOD_USER_ENV_END\0",
                BEGIN,
                b"PATH=/second/bin\0SSHPOD_USER_ENV_END\0",
            ]
            .concat(),
            // A begin record inside an unfinished first frame.
            [
                BEGIN,
                b"PATH=/first/bin\0",
                BEGIN,
                b"PATH=/second/bin\0SSHPOD_USER_ENV_END\0",
            ]
            .concat(),
        ] {
            assert_eq!(parse(&output).err(), Some(InvalidCapture::Ambiguous));
        }
    }

    #[test]
    fn marker_text_inside_a_value_is_data() -> Result<()> {
        let output = framed(b"LABEL=SSHPOD_USER_ENV_BEGIN\0CLOSE=SSHPOD_USER_ENV_END\0NEXT=kept\0");
        assert_eq!(
            parse(&output).map_err(|e| anyhow::anyhow!("{e}"))?,
            map(&[
                ("CLOSE", "SSHPOD_USER_ENV_END"),
                ("LABEL", "SSHPOD_USER_ENV_BEGIN"),
                ("NEXT", "kept"),
            ])
        );
        Ok(())
    }

    #[test]
    fn enforces_the_size_limit_at_its_boundary() -> Result<()> {
        let fixed = framed(b"").len();
        let padding = |extra: usize| "x".repeat(OUTPUT_LIMIT - fixed - "V=\0".len() + extra);
        let fits = framed(format!("V={}\0", padding(0)).as_bytes());
        assert_eq!(fits.len(), OUTPUT_LIMIT);
        assert_eq!(
            parse(&fits)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .get("V")
                .map(String::len),
            Some(padding(0).len())
        );
        let over = framed(format!("V={}\0", padding(1)).as_bytes());
        assert_eq!(parse(&over).err(), Some(InvalidCapture::TooLarge));
        Ok(())
    }

    #[test]
    fn builds_a_fixed_command_with_the_user_and_mode_as_separate_arguments() {
        let args = probe_args("cid", Some("1000:1000"), ShellMode::LoginInteractive);
        assert_eq!(
            args,
            [
                "exec",
                "--user",
                "1000:1000",
                "cid",
                "/bin/sh",
                "-c",
                GUARD,
                PROBE_NAME,
                SCRIPT,
                PROBE_NAME,
                "-l",
                "-i",
                "-c",
                CAPTURE
            ]
        );
        for (mode, flag) in [(ShellMode::Login, "-l"), (ShellMode::Interactive, "-i")] {
            let args = probe_args("cid", None, mode);
            assert_eq!(args.get(..2).unwrap_or_default(), ["exec", "cid"]);
            assert_eq!(
                args.get(args.len() - 3..).unwrap_or_default(),
                [flag, "-c", CAPTURE]
            );
        }
    }

    /// Writes an executable script from a child process, so no descriptor
    /// open for writing can leak into another test's fork and make executing
    /// the script fail with ETXTBSY.
    fn install(path: &Path, body: &str) -> Result<()> {
        let written = Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
                "sh",
                body,
            ])
            .arg(path)
            .status()?;
        ensure!(written.success(), "could not write {}", path.display());
        Ok(())
    }

    struct FakePodman(PathBuf);

    impl FakePodman {
        fn new(body: &str) -> Result<Self> {
            let output = Command::new("mktemp").arg("-d").output()?;
            ensure!(output.status.success(), "mktemp failed");
            let root = PathBuf::from(String::from_utf8(output.stdout)?.trim());
            install(&root.join("podman"), &format!("#!/bin/sh\n{body}"))?;
            Ok(Self(root))
        }

        fn capture(&self, timeout: Duration) -> Result<BTreeMap<String, String>, CaptureFailure> {
            let executor = Executor::new(
                "local",
                &Provider::Local {
                    podman: self.0.join("podman"),
                },
            );
            capture_within(&executor, "cid", Some("dev"), ShellMode::Login, timeout)
        }
    }

    impl Drop for FakePodman {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The first program named `name` on the test's own `PATH`.
    #[cfg(target_os = "linux")]
    fn host_tool(name: &str) -> Result<PathBuf> {
        std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .map(|directory| directory.join(name))
            .find(|path| path.is_file())
            .with_context(|| format!("{name} is not installed"))
    }

    /// A directory with a fake `id` that evaluates `$FAKE_ID` and a fake
    /// `timeout` that records its limits in `limits` and runs the guarded
    /// command through `$DEADLINE`, or directly when that is empty. With
    /// `NO_KILL_AFTER` set it rejects `-k`, as older implementations do.
    struct Tools(PathBuf);

    impl Tools {
        fn new() -> Result<Self> {
            let output = Command::new("mktemp").arg("-d").output()?;
            ensure!(output.status.success(), "mktemp failed");
            let root = PathBuf::from(String::from_utf8(output.stdout)?.trim());
            for (name, body) in [
                ("id", "#!/bin/sh\neval \"$FAKE_ID\"\n"),
                (
                    "timeout",
                    r#"#!/bin/sh
[ "$1" = -k ] && [ -n "${NO_KILL_AFTER-}" ] && exit 125
case $1 in -k) limits="$1 $2 $3"; shift 3 ;; *) limits=$1; shift ;; esac
[ "$*" = true ] && exit 0
printf '%s\n' "$limits" >> "$TIMEOUT_RECORD"
exec $DEADLINE "$@"
"#,
                ),
            ] {
                install(&root.join(name), body)?;
            }
            Ok(Self(root))
        }

        /// The probe as `podman exec` runs it, in a clean environment, with
        /// `script` in place of SCRIPT and `fake_id` as the body of `id`.
        fn command(&self, script: &str, fake_id: &str, flags: &[&str]) -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", GUARD, PROBE_NAME, script, PROBE_NAME])
                .args(flags)
                .args(["-c", CAPTURE])
                .env_clear()
                .env("PATH", &self.0)
                .env("FAKE_ID", fake_id)
                .env("DEADLINE", "")
                .env("TIMEOUT_RECORD", self.0.join("limits"))
                .env("RECORD", self.0.join("record"))
                .stdin(Stdio::null());
            command
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.0.join(name)).unwrap_or_default()
        }

        /// A real `timeout` with short limits, for the guarded command.
        #[cfg(target_os = "linux")]
        fn short_deadline() -> Result<String> {
            Ok(format!("{} -k 1 1", host_tool("timeout")?.display()))
        }
    }

    impl Drop for Tools {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// SCRIPT with its final `exec` of the login shell replaced by `last`.
    fn script_ending(last: &str) -> Result<String> {
        let lookup = SCRIPT
            .strip_suffix(EXEC_SHELL)
            .context("SCRIPT must end by starting the login shell")?;
        Ok(format!("{lookup}{last}\n"))
    }

    fn current_uid() -> Result<String> {
        Ok(
            String::from_utf8(Command::new("id").arg("-u").output()?.stdout)?
                .trim()
                .to_owned(),
        )
    }

    #[test]
    fn runs_the_login_shell_of_the_numeric_exec_uid_with_fixed_flags() -> Result<()> {
        let tools = Tools::new()?;
        let script = script_ending(r#"printf '%s\n' "$@" > "$RECORD""#)?;
        let current = current_uid()?;
        let current = current.as_str();
        let passwd = fs::read_to_string("/etc/passwd")?;
        let listed = passwd
            .lines()
            .map(|line| line.split(':').collect::<Vec<_>>())
            .find(|fields| fields.get(2) == Some(&current))
            .and_then(|fields| fields.get(6).map(|shell| (*shell).to_owned()))
            .filter(|shell| shell.starts_with('/'))
            .unwrap_or_else(|| "/bin/sh".to_owned());
        for (uid, shell) in [(current, listed.as_str()), ("4294967290", "/bin/sh")] {
            let status = tools
                .command(&script, &format!("echo {uid}"), &["-l", "-i"])
                .status()?;
            ensure!(status.success(), "probe script failed for {uid:?}");
            assert_eq!(
                tools.read("record"),
                format!("{shell}\n-l\n-i\n-c\n{CAPTURE}\n"),
                "{uid:?}"
            );
        }
        // The lookup ran inside the guarded command, under the hard deadline.
        assert_eq!(tools.read("limits"), "-k 5 30\n-k 5 30\n");
        Ok(())
    }

    #[test]
    fn falls_back_to_a_plain_deadline_without_kill_after_support() -> Result<()> {
        let tools = Tools::new()?;
        let script = script_ending(r#"printf ran > "$RECORD""#)?;
        let status = tools
            .command(&script, "echo 4294967290", &["-l"])
            .env("NO_KILL_AFTER", "1")
            .status()?;
        ensure!(status.success(), "probe script failed: {status}");
        assert_eq!(tools.read("limits"), "30\n");
        assert_eq!(tools.read("record"), "ran");
        Ok(())
    }

    #[test]
    fn a_failed_or_empty_uid_fails_the_probe_instead_of_starting_sh() -> Result<()> {
        let tools = Tools::new()?;
        let script = script_ending(r#"printf ran > "$RECORD""#)?;
        for fake_id in ["exit 1", "printf ''", "echo"] {
            let status = tools.command(&script, fake_id, &["-l"]).status()?;
            assert_eq!(status.code(), Some(UNKNOWN_UID), "{fake_id}");
        }
        assert_eq!(tools.read("record"), "", "no shell may start");
        let failure = CaptureFailure::Exited(ExitStatus::from_raw(UNKNOWN_UID << 8));
        assert!(
            failure
                .to_string()
                .starts_with("the session user's UID could not be determined"),
            "{failure}"
        );
        Ok(())
    }

    // Executes the container deadline with Linux GNU timeout.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stalled_uid_lookup_ends_at_the_in_container_deadline() -> Result<()> {
        let tools = Tools::new()?;
        let sleep = host_tool("sleep")?;
        let started = Instant::now();
        let status = tools
            .command(SCRIPT, &format!("exec {} 30", sleep.display()), &["-l"])
            .env("DEADLINE", Tools::short_deadline()?)
            .status()?;
        assert_eq!(status.code(), Some(124), "{status}");
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(tools.read("limits"), "-k 5 30\n");
        Ok(())
    }

    // Executes the container deadline with Linux GNU timeout.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_startup_file_that_ignores_term_is_killed() -> Result<()> {
        let tools = Tools::new()?;
        // An unknown UID falls back to `/bin/sh`, whose login startup reads
        // `$HOME/.profile`.
        let home = tools.0.join("home");
        fs::create_dir(&home)?;
        fs::write(
            home.join(".profile"),
            format!("trap '' TERM\n{} 30\n", host_tool("sleep")?.display()),
        )?;
        let started = Instant::now();
        let status = tools
            .command(SCRIPT, "echo 4294967290", &["-l"])
            .env("HOME", &home)
            .env("DEADLINE", Tools::short_deadline()?)
            .status()?;
        // KILL also reaches `timeout` itself, so either form can report it.
        assert!(
            status.code() == Some(137) || status.signal() == Some(9),
            "{status}"
        );
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(tools.read("limits"), "-k 5 30\n");
        Ok(())
    }

    #[test]
    fn container_variables_named_like_script_internals_reach_the_shell_unchanged() -> Result<()> {
        // Every name the script or its passwd lookup uses.
        let names = [
            "capture",
            "login",
            "uid",
            "id",
            "shell",
            "_name",
            "_password",
            "_group",
            "_gecos",
            "_home",
        ];
        let tools = Tools::new()?;
        let script = script_ending(r#"command -p env > "$RECORD""#)?;
        let mut command = tools.command(&script, &format!("echo {}", current_uid()?), &["-l"]);
        for name in names {
            command.env(name, format!("container {name}"));
        }
        ensure!(command.status()?.success(), "probe script failed");
        let environment = tools.read("record");
        for name in names {
            assert!(
                environment
                    .lines()
                    .any(|line| line == format!("{name}=container {name}")),
                "{name}: {environment}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_capture_command_frames_a_real_env_listing() -> Result<()> {
        // ${13} is the capture command; run it as a login shell would, in a
        // clean environment, surrounded by startup-file output.
        let fake = FakePodman::new(
            "[ \"$4 $8 ${10}\" = 'cid sshpod-user-env-probe sshpod-user-env-probe' ] || exit 90\nprintf 'profile chatter\\n'\nenv -i PATH=/usr/bin:/bin 'SPACED=a b' 'LINES=one\ntwo' 'EQUALS=x=y' /bin/sh -c \"${13}\"\nstatus=$?\nprintf 'logout chatter'\nexit $status\n",
        )?;
        let captured = fake
            .capture(Duration::from_secs(5))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        for (name, value) in [
            ("PATH", "/usr/bin:/bin"),
            ("SPACED", "a b"),
            ("LINES", "one\ntwo"),
            ("EQUALS", "x=y"),
        ] {
            assert_eq!(
                captured.get(name).map(String::as_str),
                Some(value),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn failures_never_include_either_output_stream() -> Result<()> {
        let canary = "printf 'CANARY-STDOUT SSHPOD_USER_ENV_BEGIN\\000SECRET=CANARY-VALUE\\000'; printf 'CANARY-STDERR\\n' >&2";
        for (body, expected) in [
            (format!("{canary}; exit 1\n"), "exited unsuccessfully"),
            (format!("{canary}; exit 127\n"), "could not be run"),
            (
                format!("{canary}; exit 0\n"),
                "ended before the environment",
            ),
            (format!("{canary}; exec sleep 30\n"), "timed out"),
            (
                "while :; do printf 'CANARY-VALUE=CANARY-STDOUT\\000'; done\n".to_owned(),
                "exceeded 1 MiB",
            ),
        ] {
            let fake = FakePodman::new(&body)?;
            let error = fake
                .capture(Duration::from_millis(500))
                .err()
                .context("probe must fail")?;
            let message = format!("{error} {error:?}");
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("CANARY"), "{message}");
        }
        Ok(())
    }

    #[test]
    fn a_missing_podman_fails_without_output() -> Result<()> {
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "/nonexistent/podman".into(),
            },
        );
        let error = capture_within(
            &executor,
            "cid",
            None,
            ShellMode::Interactive,
            Duration::from_secs(1),
        )
        .err()
        .context("missing podman must fail")?;
        assert!(matches!(error, CaptureFailure::Start(_)));
        Ok(())
    }
}
