//! Host capacity facts read by a fixed POSIX snippet appended to existing
//! provider invocations, so collecting them never adds a round trip. Facts are
//! advisory: a missing or malformed fact is unknown and never an error. The
//! readiness probe also frames its runtime facts here for `doctor`.

use std::fmt;

const MARKER: &str = "sshpod-fact:";
const BEGIN: &str = "sshpod-fact:begin";
const VALUE_DIGITS: usize = 20;

/// `"$1" --version`, keeping its status, then the facts for `$2` and `$3`.
const VERSION_SCRIPT: &str = concat!(
    include_str!("facts.sh"),
    "\"$1\" --version || exit\nsshpod_facts \"$2\" \"$3\"\nexit 0\n"
);

/// The readiness checks, then the facts for `$4` and `$5` and the runtime
/// facts projected with the `podman info` format in `$6`, then the optional
/// restart service checks requested by `$7`.
/// The readiness exit status is preserved.
pub(crate) const READINESS_SCRIPT: &str = concat!(
    include_str!("health.sh"),
    "sshpod_status=$?\n",
    include_str!("facts.sh"),
    include_str!("restart.sh"),
    "sshpod_facts \"$4\" \"$5\"\nsshpod_runtime_facts\n",
    "if [ \"${7:-}\" = restart ]; then sshpod_restart \"$1\"; fi\nexit \"$sshpod_status\"\n"
);

const RUNTIME_INFO: &str = "sshpod-runtime:info=";
const SELINUX_ENFORCE: &str = "sshpod-runtime:selinux-enforce=";

/// How the provider enforces mandatory access control labels.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SelinuxMode {
    Enforcing,
    Permissive,
    Disabled,
}

/// The framed runtime lines of a completed readiness probe.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct RuntimeProbe<'a> {
    /// The one-line `podman info` projection, when it was captured.
    pub(crate) info: Option<&'a str>,
    /// What `/sys/fs/selinux/enforce` reported; never `Disabled`.
    pub(crate) enforcement: Option<SelinuxMode>,
}

impl<'a> RuntimeProbe<'a> {
    /// Read the framed lines. A missing or repeated line is unknown.
    pub(crate) fn parse(output: &'a str) -> Self {
        let enforcement = match single(output, SELINUX_ENFORCE) {
            Some("1") => Some(SelinuxMode::Enforcing),
            Some("0") => Some(SelinuxMode::Permissive),
            _ => None,
        };
        Self {
            info: single(output, RUNTIME_INFO).filter(|info| *info != "unknown"),
            enforcement,
        }
    }
}

fn single<'a>(output: &'a str, prefix: &str) -> Option<&'a str> {
    let mut values = output.lines().filter_map(|line| line.strip_prefix(prefix));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

/// Where available storage is measured. Only paths sshpod computed are
/// measured; repository text never selects one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StorageTarget {
    /// An absolute checkout path on the provider.
    Path(String),
    /// A directory relative to the SSH session's physical start directory.
    Estimate(&'static str),
    /// Storage is not measured.
    Unmeasured,
}

impl StorageTarget {
    /// Accept only absolute paths without `.` or `..` components, so the
    /// nearest existing ancestor is always a lexical prefix of the path.
    pub(crate) fn path(path: &str) -> Self {
        let normal = path.starts_with('/')
            && !path.contains('\0')
            && !path
                .split('/')
                .any(|component| matches!(component, "." | ".."));
        if normal {
            Self::Path(path.to_owned())
        } else {
            Self::Unmeasured
        }
    }

    /// Positional parameters for `sshpod_facts`; never part of a script body.
    pub(crate) fn arguments(&self) -> [String; 2] {
        match self {
            Self::Path(path) => ["path".to_owned(), path.clone()],
            Self::Estimate(relative) => ["estimate".to_owned(), (*relative).to_owned()],
            Self::Unmeasured => ["none".to_owned(), String::new()],
        }
    }
}

/// The location phrase used after "available storage".
impl fmt::Display for StorageTarget {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => {
                out.write_str("at ")?;
                for ch in path.chars() {
                    if disrupts_text(ch) {
                        write!(out, "{}", ch.escape_default())?;
                    } else {
                        write!(out, "{ch}")?;
                    }
                }
                Ok(())
            }
            Self::Estimate(relative) => write!(
                out,
                "for new checkouts (estimate: <SSH login directory>/{relative})"
            ),
            Self::Unmeasured => out.write_str("(no location measured)"),
        }
    }
}

/// Characters that reorder, hide, or break the surrounding text in a
/// terminal: controls, bidi controls, zero-width and other invisible format
/// characters, and the Unicode line and paragraph separators.
fn disrupts_text(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
        )
}

/// Read capacity on the provider, outside the workspace's cgroup.
pub(crate) fn host_capacity(executor: &super::Executor) -> HostFacts {
    use std::time::Duration;
    const SCRIPT: &str = concat!(include_str!("facts.sh"), "\nsshpod_facts unmeasured ''\n");
    let args = ["-c", SCRIPT, "sshpod-host-capacity"].map(str::to_owned);
    match executor.bounded_probe(
        "/bin/sh",
        &args,
        "read provider host capacity",
        1024,
        Duration::from_secs(12),
    ) {
        Ok(super::Bounded::Completed(output)) if output.status.success() => {
            HostFacts::parse(&output.stdout)
        }
        _ => HostFacts::default(),
    }
}

/// Provider capacity. `None` means unknown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HostFacts {
    pub(crate) cpus: Option<u64>,
    pub(crate) memory_bytes: Option<u64>,
    pub(crate) storage_bytes: Option<u64>,
}

impl HostFacts {
    /// Read marker lines and ignore everything else. A missing, repeated, or
    /// malformed fact, or one that overflows when converted to bytes, is unknown.
    pub(crate) fn parse(output: &str) -> Self {
        let kib = |name| read(output, name).and_then(|value| value.checked_mul(1024));
        Self {
            cpus: read(output, "cpus").filter(|count| *count > 0),
            memory_bytes: kib("memory-kib"),
            storage_bytes: kib("storage-kib"),
        }
    }
}

fn read(output: &str, name: &str) -> Option<u64> {
    let mut values = output.lines().filter_map(|line| {
        line.strip_prefix(MARKER)?
            .strip_prefix(name)?
            .strip_prefix('=')
    });
    let value = values.next()?;
    let valid = values.next().is_none()
        && !value.is_empty()
        && value.len() <= VALUE_DIGITS
        && value.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| value.parse().ok()).flatten()
}

/// Whether the facts tail started, which means every readiness token before it
/// was already printed.
pub(crate) fn started(output: &str) -> bool {
    output.lines().any(|line| line == BEGIN)
}

/// Arguments for `/bin/sh` that check the Podman version and append facts.
pub(crate) fn version_arguments(podman: &str, storage: &StorageTarget) -> Vec<String> {
    let [mode, value] = storage.arguments();
    vec![
        "-c".to_owned(),
        VERSION_SCRIPT.to_owned(),
        "sshpod-facts".to_owned(),
        podman.to_owned(),
        mode,
        value,
    ]
}

/// Separate the Podman version from the facts that follow it.
pub(crate) fn split_version(stdout: &str) -> (String, HostFacts) {
    let version = stdout
        .lines()
        .filter(|line| !line.starts_with(MARKER))
        .collect::<Vec<_>>()
        .join("\n");
    (version, HostFacts::parse(stdout))
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::PathBuf,
        process::Command,
    };

    #[cfg(target_os = "linux")]
    use anyhow::{Context, Result, ensure};

    #[cfg(target_os = "linux")]
    use crate::podman::RuntimeInfo;

    use super::{HostFacts, RuntimeProbe, SelinuxMode, StorageTarget, split_version};

    #[cfg(target_os = "linux")]
    use super::{READINESS_SCRIPT, version_arguments};

    #[cfg(target_os = "linux")]
    struct Scratch(PathBuf);

    #[cfg(target_os = "linux")]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(target_os = "linux")]
    impl Scratch {
        fn fake(&self, name: &str, body: &str) -> Result<()> {
            let path = self.0.join("bin").join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            Ok(())
        }

        fn podman(&self) -> Result<String> {
            self.fake("podman", "echo \"podman $1\"")?;
            let podman = self.0.join("bin/podman");
            Ok(podman
                .to_str()
                .context("scratch path is not UTF-8")?
                .to_owned())
        }

        fn path(&self, relative: &str) -> Result<StorageTarget> {
            let path = self.0.join(relative);
            let path = path.to_str().context("scratch path is not UTF-8")?;
            Ok(StorageTarget::path(path))
        }

        fn run(&self, arguments: &[String]) -> Result<(i32, String)> {
            let path = std::env::var("PATH").unwrap_or_default();
            let output = Command::new("/bin/sh")
                .args(arguments)
                .current_dir(&self.0)
                .env("PATH", format!("{}:{path}", self.0.join("bin").display()))
                .output()?;
            Ok((
                output.status.code().context("terminated by a signal")?,
                String::from_utf8(output.stdout)?,
            ))
        }

        /// Run the readiness probe locally with a fake `podman` built from `info`,
        /// the body run for `podman info`.
        fn readiness(&self, info: &str) -> Result<String> {
            self.fake(
                "podman",
                &format!(
                    "case \"$1\" in --version) exit 0 ;; esac\nprintf '%s\\n' \"$*\" >> info-calls\n{info}"
                ),
            )?;
            let _ = fs::remove_file(self.0.join("info-calls"));
            let [mode, value] = StorageTarget::Unmeasured.arguments();
            let (status, stdout) = self.run(&[
                "-c".to_owned(),
                READINESS_SCRIPT.to_owned(),
                "sshpod-doctor".to_owned(),
                self.podman_path()?,
                "local".to_owned(),
                String::new(),
                mode,
                value,
                FORMAT.to_owned(),
            ])?;
            ensure!(status == 0, "readiness script failed: {stdout}");
            Ok(stdout)
        }

        fn podman_path(&self) -> Result<String> {
            let podman = self.0.join("bin/podman");
            Ok(podman
                .to_str()
                .context("scratch path is not UTF-8")?
                .to_owned())
        }

        fn info_calls(&self) -> Result<Vec<String>> {
            Ok(fs::read_to_string(self.0.join("info-calls"))?
                .lines()
                .map(str::to_owned)
                .collect())
        }

        fn facts(&self, storage: &StorageTarget) -> Result<HostFacts> {
            let (status, stdout) = self.run(&version_arguments("/bin/true", storage))?;
            ensure!(status == 0, "facts script failed: {stdout}");
            Ok(HostFacts::parse(&stdout))
        }
    }

    #[cfg(target_os = "linux")]
    fn scratch() -> Result<Scratch> {
        let output = Command::new("mktemp").arg("-d").output()?;
        ensure!(output.status.success(), "mktemp failed");
        let path = PathBuf::from(String::from_utf8(output.stdout)?.trim());
        // Compare physical paths: the temporary directory may sit under a symlink.
        let scratch = Scratch(path.canonicalize()?);
        fs::create_dir(scratch.0.join("bin"))?;
        // Keep the provider OS deterministic when testing storage facts.
        scratch.fake("uname", "echo Linux")?;
        Ok(scratch)
    }

    #[test]
    fn parses_valid_facts_and_converts_kib() {
        let facts = HostFacts::parse(
            "podman version 5\nsshpod-fact:begin\nsshpod-fact:cpus=8\nsshpod-fact:memory-kib=2048\nsshpod-fact:storage-kib=0\n",
        );
        assert_eq!(
            facts,
            HostFacts {
                cpus: Some(8),
                memory_bytes: Some(2_097_152),
                storage_bytes: Some(0),
            }
        );
    }

    #[test]
    fn malformed_repeated_and_oversized_facts_are_unknown() {
        for output in [
            "",
            "sshpod-fact:cpus=unknown\nsshpod-fact:memory-kib=unknown\nsshpod-fact:storage-kib=unknown\n",
            "sshpod-fact:cpus=0\nsshpod-fact:memory-kib=-1\nsshpod-fact:storage-kib=1.5\n",
            "sshpod-fact:cpus= 4\nsshpod-fact:memory-kib=4 \nsshpod-fact:storage-kib=\n",
            "sshpod-fact:cpus=4\nsshpod-fact:cpus=4\nsshpod-fact:memory-kib=18014398509481984\n",
            "sshpod-fact:cpus=123456789012345678901\nsshpod-fact:storage-kib=99999999999999999999\n",
            "cpus=4\n sshpod-fact:memory-kib=4\nsshpod-fact:storagekib=4\nsshpod-fact:cpus4\n",
        ] {
            assert_eq!(HostFacts::parse(output), HostFacts::default(), "{output:?}");
        }
    }

    #[test]
    fn fact_lines_never_collide_with_readiness_tokens() {
        let readiness = [
            "connected",
            "podman",
            "runtime-started",
            "runtime",
            "compose",
            "devcontainer-failed",
        ];
        let tail = "sshpod-fact:begin\nsshpod-fact:cpus=4\nsshpod-fact:memory-kib=unknown\n";
        assert!(
            tail.lines()
                .all(|line| !readiness.contains(&line) && line.contains(':'))
        );
        // Readiness tokens contain no marker, so they never become facts.
        let output = format!("{}\n", readiness.join("\n"));
        assert_eq!(HostFacts::parse(&output), HostFacts::default());
        assert!(!super::started(&output));
        assert!(super::started(&format!("{output}{tail}")));
    }

    #[test]
    fn version_keeps_non_fact_lines_only() {
        let (version, facts) =
            split_version("podman version 5.4.2\nsshpod-fact:begin\nsshpod-fact:cpus=2\n");
        assert_eq!(version, "podman version 5.4.2");
        assert_eq!(facts.cpus, Some(2));
    }

    #[test]
    fn storage_paths_must_be_absolute_and_normal() {
        for path in ["", "relative", "./x", "/a/../b", "/a/./b", "/a/..", "/a\0b"] {
            assert_eq!(
                StorageTarget::path(path),
                StorageTarget::Unmeasured,
                "{path:?}"
            );
        }
        assert_eq!(
            StorageTarget::path("/home/me/project"),
            StorageTarget::Path("/home/me/project".to_owned())
        );
        assert_eq!(
            StorageTarget::path("/tmp/a\nb").to_string(),
            "at /tmp/a\\nb"
        );
    }

    #[test]
    fn storage_paths_escape_invisible_and_reordering_characters() {
        let path = "/srv/\u{202e}a\u{200b}b\u{2028}c\u{2029}d\u{feff}e\u{2066}f\u{200e}g\u{7f}h";
        assert_eq!(
            StorageTarget::path(path).to_string(),
            "at /srv/\\u{202e}a\\u{200b}b\\u{2028}c\\u{2029}d\\u{feff}e\\u{2066}f\\u{200e}g\\u{7f}h"
        );
        // Printable Unicode, including right-to-left letters, is kept as is.
        assert_eq!(
            StorageTarget::path("/srv/caf\u{e9}/\u{5d0}").to_string(),
            "at /srv/caf\u{e9}/\u{5d0}"
        );
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn hostile_paths_are_positional_and_never_executed() -> Result<()> {
        let scratch = scratch()?;
        let sentinel = scratch.0.join("sentinel");
        let hostile = format!(
            "{}/x'$(touch {0}/sentinel)`touch {0}/sentinel`;\"\n$HOME",
            scratch.0.display()
        );
        let arguments = version_arguments(&scratch.podman()?, &StorageTarget::path(&hostile));
        let body = arguments.get(1).context("missing script body")?;
        assert!(!body.contains("sentinel"));
        assert_eq!(arguments.get(5), Some(&hostile));
        let (status, stdout) = scratch.run(&arguments)?;
        assert_eq!(status, 0);
        assert!(!sentinel.exists());
        let (version, facts) = split_version(&stdout);
        assert_eq!(version, "podman --version");
        // The nearest existing ancestor is the scratch directory itself.
        assert!(facts.storage_bytes.is_some(), "{stdout}");
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn version_failure_keeps_its_status_without_facts() -> Result<()> {
        let scratch = scratch()?;
        let missing = scratch.0.join("podman");
        let missing = missing.to_str().context("scratch path is not UTF-8")?;
        let (status, stdout) =
            scratch.run(&version_arguments(missing, &StorageTarget::Unmeasured))?;
        assert_eq!(status, 127);
        assert_eq!(stdout, "");
        let (status, _) =
            scratch.run(&version_arguments("/bin/false", &StorageTarget::Unmeasured))?;
        assert_eq!(status, 1);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn storage_through_a_symlink_that_leaves_the_requested_path_is_unknown() -> Result<()> {
        let scratch = scratch()?;
        fs::create_dir(scratch.0.join("real"))?;
        symlink(scratch.0.join("real"), scratch.0.join("link"))?;
        let measure = |relative| scratch.facts(&scratch.path(relative)?);
        assert!(measure("real/missing/checkout")?.storage_bytes.is_some());
        assert_eq!(measure("link/missing/checkout")?.storage_bytes, None);
        assert_eq!(measure("link")?.storage_bytes, None);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn paths_with_spaces_and_newlines_are_measured_and_prefix_checked() -> Result<()> {
        let scratch = scratch()?;
        for directory in ["a b", "a\nb"] {
            fs::create_dir(scratch.0.join(directory))?;
            let facts = scratch.facts(&scratch.path(&format!("{directory}/missing"))?)?;
            assert!(facts.storage_bytes.is_some(), "{directory:?}");
        }
        symlink(scratch.0.join("a b"), scratch.0.join("l n\nk"))?;
        let facts = scratch.facts(&scratch.path("l n\nk/missing")?)?;
        assert_eq!(facts.storage_bytes, None);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn storage_is_the_field_before_the_capacity_field() -> Result<()> {
        let scratch = scratch()?;
        let header = "Filesystem 1024-blocks Used Available Capacity Mounted on";
        let target = scratch.path("checkout")?;
        for (row, expected) in [
            ("/dev/sda1 100 40 60 40% /", Some(60 * 1024)),
            // A "%" field with fewer than three fields before it is not a group.
            ("my 5% 100 40 60 40% /mnt", Some(60 * 1024)),
            ("my fs 100 40 60 - /mnt", None),
            ("my fs 100 40 x 40% /mnt", None),
            // Groups are counted by shape, so a second field ending in "%" after
            // three fields makes the row ambiguous wherever it sits, and an
            // invalid real group never lets a later one stand in for it.
            ("my fs 5% name 100 40 60 40% /mnt 9%", None),
            ("/dev/sda1 100 40 60 40% /data 7 8%", None),
            (
                "/dev/x 100 91 -1 102% /srv/cache 67108864 33554432 33554432 50%",
                None,
            ),
            (
                "/dev/x 100 40 - 40% /srv/cache 67108864 33554432 33554432 50%",
                None,
            ),
            (
                "backup 999999999 0 999999999 1% vol 100 90 10 90% /small",
                None,
            ),
            (
                "volume 10000000 1000000 9000000 10% 1000 900 100 90% /checkout",
                None,
            ),
            ("/dev/sda1 100 40 60 40% /srv/a 1 2 3 4%", None),
        ] {
            scratch.fake("df", &format!("printf '%s\\n' '{header}' '{row}'"))?;
            assert_eq!(scratch.facts(&target)?.storage_bytes, expected, "{row}");
        }
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn values_from_failed_commands_are_unknown() -> Result<()> {
        let scratch = scratch()?;
        scratch.fake("nproc", "echo 4; exit 1")?;
        scratch.fake("getconf", "echo 4; exit 124")?;
        scratch.fake("awk", "echo 4096; exit 1")?;
        scratch.fake(
            "df",
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/x 100 40 60 40% /\\n'; exit 1",
        )?;
        assert_eq!(
            scratch.facts(&scratch.path("checkout")?)?,
            HostFacts::default()
        );
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_values_are_unknown_before_they_leave_the_provider() -> Result<()> {
        let scratch = scratch()?;
        scratch.fake("nproc", "printf '%05000d\\n' 7")?;
        let (_, stdout) = scratch.run(&version_arguments(
            &scratch.podman()?,
            &StorageTarget::Unmeasured,
        ))?;
        assert!(stdout.contains("sshpod-fact:cpus=unknown\n"), "{stdout}");
        assert!(stdout.len() < 256, "{stdout}");
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn non_linux_providers_report_every_fact_unknown() -> Result<()> {
        let scratch = scratch()?;
        scratch.fake("uname", "echo Darwin")?;
        let (_, stdout) = scratch.run(&version_arguments(
            &scratch.podman()?,
            &scratch.path("checkout")?,
        ))?;
        assert_eq!(
            stdout,
            "podman --version\nsshpod-fact:begin\nsshpod-fact:cpus=unknown\nsshpod-fact:memory-kib=unknown\nsshpod-fact:storage-kib=unknown\n"
        );
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hung_storage_lookup_is_unknown_within_the_bound() -> Result<()> {
        let scratch = scratch()?;
        scratch.fake("df", "sleep 30")?;
        let started = std::time::Instant::now();
        let (status, stdout) = scratch.run(&version_arguments(
            &scratch.podman()?,
            &scratch.path("checkout")?,
        ))?;
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        assert_eq!(status, 0);
        let (version, facts) = split_version(&stdout);
        assert_eq!(version, "podman --version");
        assert_eq!(facts.storage_bytes, None);
        assert!(
            stdout.contains("sshpod-fact:storage-kib=unknown\n"),
            "{stdout}"
        );
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hung_or_failed_uname_leaves_every_fact_unknown_within_the_bound() -> Result<()> {
        let scratch = scratch()?;
        for body in ["sleep 30", "echo Linux; exit 1"] {
            scratch.fake("uname", body)?;
            let started = std::time::Instant::now();
            let (status, stdout) = scratch.run(&version_arguments(
                &scratch.podman()?,
                &scratch.path("checkout")?,
            ))?;
            assert!(
                started.elapsed() < std::time::Duration::from_secs(15),
                "{body}"
            );
            assert_eq!(status, 0, "{body}");
            assert_eq!(
                stdout,
                "podman --version\nsshpod-fact:begin\nsshpod-fact:cpus=unknown\nsshpod-fact:memory-kib=unknown\nsshpod-fact:storage-kib=unknown\n",
                "{body}"
            );
        }
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn estimate_measures_under_the_physical_start_directory() -> Result<()> {
        let scratch = scratch()?;
        let facts = scratch.facts(&StorageTarget::Estimate(".local/share/x"))?;
        assert!(facts.storage_bytes.is_some());
        let (_, stdout) =
            scratch.run(&version_arguments("/bin/true", &StorageTarget::Unmeasured))?;
        assert!(
            stdout.contains("sshpod-fact:storage-kib=unknown\n"),
            "{stdout}"
        );
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_tail_preserves_the_readiness_status() -> Result<()> {
        let scratch = scratch()?;
        let [mode, value] = StorageTarget::Unmeasured.arguments();
        let arguments = [
            "-c".to_owned(),
            READINESS_SCRIPT.to_owned(),
            "sshpod-doctor".to_owned(),
            "/bin/true".to_owned(),
            "local".to_owned(),
            String::new(),
            mode,
            value,
        ];
        let (status, stdout) = scratch.run(&arguments)?;
        assert_eq!(status, 0);
        let (tokens, tail) = stdout
            .split_once("sshpod-fact:begin\n")
            .context("missing facts tail")?;
        assert!(
            tokens.ends_with("podman\nruntime-started\nruntime\n"),
            "{tokens}"
        );
        let mut tail = tail.lines();
        assert_eq!(
            tail.by_ref()
                .take_while(|line| line.starts_with("sshpod-fact:"))
                .count(),
            3
        );
        // `/bin/true` prints no projection, so the runtime facts are unknown.
        assert_eq!(tail.next(), Some("sshpod-runtime:info=unknown"));
        assert_eq!(tail.next(), None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    const FORMAT: &str = "[{{json .Host.Security.Rootless}}]";
    #[cfg(target_os = "linux")]
    const PAYLOAD: &str = "[true,false,false,null,null]";

    #[cfg(target_os = "linux")]
    fn tokens(stdout: &str) -> Result<&str> {
        Ok(stdout
            .split_once("sshpod-fact:begin\n")
            .context("missing facts tail")?
            .0)
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn one_info_call_checks_readiness_and_frames_the_projection_last() -> Result<()> {
        let scratch = scratch()?;
        let stdout = scratch.readiness(&format!(
            "[ \"$2\" = --format ] && [ \"$3\" = '{FORMAT}' ] || exit 1\nprintf '%s\\n' '{PAYLOAD}'"
        ))?;
        assert!(
            tokens(&stdout)?.ends_with("podman\nruntime-started\nruntime\n"),
            "{stdout}"
        );
        assert!(
            stdout.ends_with(&format!("\nsshpod-runtime:info={PAYLOAD}\n")),
            "{stdout}"
        );
        assert_eq!(RuntimeProbe::parse(&stdout).info, Some(PAYLOAD));
        assert_eq!(scratch.info_calls()?, [format!("info --format {FORMAT}")]);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_projection_falls_back_to_a_bare_info_for_readiness() -> Result<()> {
        let scratch = scratch()?;
        // Short bodies that look like a status or a valid projection.
        for body in ["0", PAYLOAD] {
            for (bare, token) in [(0, "runtime\n"), (1, "runtime-failed\n")] {
                let stdout = scratch.readiness(&format!(
                    "if [ \"$2\" = --format ]; then printf '%s\\n' '{body}'; exit 125; fi\nexit {bare}"
                ))?;
                assert!(
                    tokens(&stdout)?.ends_with(&format!("runtime-started\n{token}")),
                    "{body}: {stdout}"
                );
                assert_eq!(RuntimeProbe::parse(&stdout), RuntimeProbe::default());
                assert_eq!(
                    scratch.info_calls()?,
                    [format!("info --format {FORMAT}"), "info".to_owned()]
                );
            }
        }
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_engine_never_reaches_the_status_descriptor() -> Result<()> {
        let scratch = scratch()?;
        let stdout = scratch.readiness(
            "if [ \"$2\" = --format ]; then\nif { printf 0 >&3; } 2>/dev/null; then : > fd3-open; fi\nexit 125\nfi\nexit 0",
        )?;
        assert!(
            tokens(&stdout)?.ends_with("runtime-started\nruntime\n"),
            "{stdout}"
        );
        assert_eq!(RuntimeProbe::parse(&stdout), RuntimeProbe::default());
        assert_eq!(scratch.info_calls()?.len(), 2);
        assert!(!scratch.0.join("fd3-open").exists());
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn nul_bytes_count_towards_the_cut_and_never_decode() -> Result<()> {
        let scratch = scratch()?;
        // Shells drop NUL bytes from a substitution, which would hide both.
        let stdout = scratch.readiness(&format!(
            "[ \"$2\" = --format ] || exit 1\nprintf '%s\\000\\n' '{PAYLOAD}'"
        ))?;
        assert!(tokens(&stdout)?.ends_with("\nruntime\n"), "{stdout}");
        let info = RuntimeProbe::parse(&stdout).info;
        assert_eq!(info, Some(format!("{PAYLOAD}\u{1}").as_str()));
        assert_eq!(info.map(RuntimeInfo::decode), Some(RuntimeInfo::default()));
        assert_eq!(scratch.info_calls()?.len(), 1);
        for (bare, token) in [(0, "runtime\n"), (1, "runtime-failed\n")] {
            let stdout = scratch.readiness(&format!(
                "if [ \"$2\" = --format ]; then printf '%s' '{PAYLOAD}'; head -c 3000 /dev/zero; exit 0; fi\nexit {bare}"
            ))?;
            assert!(
                tokens(&stdout)?.ends_with(&format!("runtime-started\n{token}")),
                "{stdout}"
            );
            assert_eq!(RuntimeProbe::parse(&stdout), RuntimeProbe::default());
            assert_eq!(scratch.info_calls()?.len(), 2);
        }
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn oversized_or_multiline_projections_are_unknown_and_never_tokens() -> Result<()> {
        let scratch = scratch()?;
        // A cut capture is unknown, so readiness falls back to a bare info.
        let stdout = scratch.readiness("[ \"$2\" = --format ] || exit 0\nprintf '%03000d\\n' 0")?;
        assert!(tokens(&stdout)?.ends_with("\nruntime\n"), "{stdout}");
        assert!(
            stdout.ends_with("\nsshpod-runtime:info=unknown\n"),
            "{stdout}"
        );
        assert!(stdout.len() < 1024, "{stdout}");
        assert_eq!(scratch.info_calls()?.len(), 2);

        let stdout = scratch.readiness(
            "printf '%s\\n' runtime-failed sshpod-fact:begin sshpod-fact:cpus=99 'sshpod-runtime:info=[]'",
        )?;
        assert!(tokens(&stdout)?.ends_with("\nruntime\n"), "{stdout}");
        assert!(!stdout.contains("runtime-failed"), "{stdout}");
        assert!(!stdout.contains("cpus=99"), "{stdout}");
        assert_eq!(stdout.matches("sshpod-fact:begin").count(), 1, "{stdout}");
        assert_eq!(RuntimeProbe::parse(&stdout).info, None);
        assert_eq!(scratch.info_calls()?.len(), 1);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn engine_bytes_never_pose_as_the_projection_status() -> Result<()> {
        let scratch = scratch()?;
        // The 2 KiB capture ends exactly on a forged success sentinel.
        for (bare, token) in [(1, "runtime-failed\n"), (0, "runtime\n")] {
            let stdout = scratch.readiness(&format!(
                "if [ \"$2\" = --format ]; then printf '%-2042s\\n0:endextra' '{PAYLOAD}'; exit 125; fi\nexit {bare}"
            ))?;
            assert!(
                tokens(&stdout)?.ends_with(&format!("runtime-started\n{token}")),
                "{stdout}"
            );
            assert_eq!(RuntimeProbe::parse(&stdout).info, None, "{stdout}");
            assert_eq!(
                scratch.info_calls()?,
                [format!("info --format {FORMAT}"), "info".to_owned()]
            );
        }
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_capture_that_reaches_the_limit_is_unknown() -> Result<()> {
        let scratch = scratch()?;
        // Widths count the payload line without its newline; the cut is 2048 bytes.
        for (width, known) in [(2046, true), (2047, false), (2048, false)] {
            let stdout = scratch.readiness(&format!(
                "[ \"$2\" = --format ] || exit 0\nprintf '%-{width}s\\n' '{PAYLOAD}'"
            ))?;
            assert!(tokens(&stdout)?.ends_with("\nruntime\n"), "{width}");
            let info = RuntimeProbe::parse(&stdout).info;
            assert_eq!(info.map(str::trim_end), known.then_some(PAYLOAD), "{width}");
            assert_eq!(
                scratch.info_calls()?.len(),
                if known { 1 } else { 2 },
                "{width}"
            );
        }
        // Trailing newlines count towards the limit too.
        let stdout = scratch.readiness(&format!(
            "[ \"$2\" = --format ] || exit 0\nprintf '%s' '{PAYLOAD}'\nprintf '\\n%.0s' $(seq 2100)"
        ))?;
        assert_eq!(RuntimeProbe::parse(&stdout).info, None, "{stdout}");
        assert_eq!(scratch.info_calls()?.len(), 2);
        Ok(())
    }

    // Executes Linux provider scripts with GNU utilities and procfs.
    #[cfg(target_os = "linux")]
    #[test]
    fn reads_the_enforcement_file_only_after_a_projection() -> Result<()> {
        let scratch = scratch()?;
        let projection = format!("printf '%s\\n' '{PAYLOAD}'");
        for (file, info, expected) in [
            ("printf 1", projection.as_str(), "1"),
            ("printf '0\\n'", &projection, "0"),
            ("printf enforcing", &projection, "unknown"),
            ("exit 1", &projection, "unknown"),
            ("printf 1", "exit 125", "unknown"),
        ] {
            // Stand in for the kernel file; every other use reaches the real head.
            scratch.fake(
                "head",
                &format!(
                    "if [ \"$3\" = /sys/fs/selinux/enforce ]; then {file}; else PATH=${{PATH#*:}} exec head \"$@\"; fi"
                ),
            )?;
            let stdout = scratch.readiness(info)?;
            assert!(
                stdout.contains(&format!("\nsshpod-runtime:selinux-enforce={expected}\n")),
                "{file}: {stdout}"
            );
        }
        Ok(())
    }

    #[test]
    fn runtime_lines_must_appear_once() {
        for (output, info, enforcement) in [
            (
                "sshpod-runtime:selinux-enforce=1\nsshpod-runtime:info=[]\n",
                Some("[]"),
                Some(SelinuxMode::Enforcing),
            ),
            (
                "sshpod-runtime:selinux-enforce=0\nsshpod-runtime:info=unknown\n",
                None,
                Some(SelinuxMode::Permissive),
            ),
            (
                "sshpod-runtime:selinux-enforce=1\nsshpod-runtime:selinux-enforce=1\nsshpod-runtime:info=[]\nsshpod-runtime:info=[]\n",
                None,
                None,
            ),
            (
                "sshpod-runtime:selinux-enforce=10\n runtime:info=[]\n",
                None,
                None,
            ),
        ] {
            assert_eq!(
                RuntimeProbe::parse(output),
                RuntimeProbe { info, enforcement },
                "{output}"
            );
        }
    }
}
