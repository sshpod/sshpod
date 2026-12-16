//! CLI termination while probes are outside the terminal's foreground group.
//! Only count owners: each probe already knows how to kill and reap its own
//! group safely. Never publish a PID that could go stale after `try_wait`.

use std::{
    io,
    os::unix::net::UnixStream,
    process::Command,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
    iterator::{backend::SignalDelivery, exfiltrator::SignalOnly},
};

use super::ProcessGroup;

struct Signals {
    ignored: Vec<i32>,
    default: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    code: Arc<AtomicUsize>,
    owners: Mutex<Owners>,
}

enum Owners {
    Probes(usize),
    HandedOff,
    Exiting,
}

static CLI_CANCELLED: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static SIGNALS: OnceLock<Signals> = OnceLock::new();

const TERMINATION: [(i32, usize); 3] = [(SIGINT, 130), (SIGTERM, 143), (SIGHUP, 129)];

fn inherited_ignores() -> io::Result<Vec<i32>> {
    #[cfg(test)]
    if std::env::var(tests::CHILD).as_deref() == Ok("offline") {
        return Err(io::ErrorKind::NotFound.into());
    }
    // Linux exposes the dispositions directly, one bit per signal starting at 1.
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(hex) = status.lines().find_map(|line| line.strip_prefix("SigIgn:"))
        && let Ok(mask) = u64::from_str_radix(hex.trim(), 16)
    {
        return Ok(TERMINATION
            .into_iter()
            .filter_map(|(signal, _)| (mask & (1 << (signal - 1)) != 0).then_some(signal))
            .collect());
    }
    shell_ignores()
}

// POSIX non-interactive shells cannot trap signals ignored on entry. Where
// procfs is unavailable, test delivery only in a disposable child. Use a
// fixed script and empty environment so no startup hooks or user input run.
fn shell_ignores() -> io::Result<Vec<i32>> {
    let output = Command::new("/bin/sh")
        .env_clear()
        .args([
            "-ec",
            r"
            trap 'echo H' HUP
            trap 'echo I' INT
            trap 'echo T' TERM
            kill -HUP $$
            kill -INT $$
            kill -TERM $$
        ",
        ])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(output.status.to_string()));
    }
    Ok([(SIGHUP, b'H'), (SIGINT, b'I'), (SIGTERM, b'T')]
        .into_iter()
        .filter_map(|(signal, marker)| (!output.stdout.contains(&marker)).then_some(signal))
        .collect())
}

// Don't let a later handoff replace SIG_IGN either: exec would reset a
// caught signal to its default disposition in the foreground client.
pub(crate) fn forwarding(signals: &[i32]) -> Result<signal_hook::iterator::Signals> {
    forward(signals, |watched| {
        signal_hook::iterator::Signals::new(watched)
    })
}

pub(in crate::provider) fn session_forwarding(
    signals: &[i32],
) -> Result<SignalDelivery<UnixStream, SignalOnly>> {
    forward(signals, |watched| {
        let (read, write) = UnixStream::pair()?;
        SignalDelivery::with_pipe(read, write, SignalOnly, watched)
    })
}

fn forward<T>(signals: &[i32], open: impl FnOnce(&[i32]) -> io::Result<T>) -> Result<T> {
    let installed = install()?;
    let watched: Vec<_> = signals
        .iter()
        .copied()
        .filter(|signal| !installed.is_some_and(|state| state.ignored.contains(signal)))
        .collect();
    let forwarding = open(&watched)?;
    // Keep default termination until the forwarding iterator is listening.
    if let Some(state) = installed {
        state.handoff();
    }
    Ok(forwarding)
}

impl Signals {
    fn owners(&self) -> MutexGuard<'_, Owners> {
        self.owners.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn handoff(&self) {
        let mut owners = self.owners();
        if matches!(*owners, Owners::Probes(_)) {
            *owners = Owners::HandedOff;
            self.default.store(false, Ordering::SeqCst);
        }
    }

    fn exit_code(&self) -> Option<i32> {
        match self.code.load(Ordering::SeqCst) {
            0 => None,
            code => Some(i32::try_from(code).unwrap_or(1)),
        }
    }

    fn leave(&self, owners: &mut Owners) -> Option<i32> {
        let Owners::Probes(count) = owners else {
            return None;
        };
        *count -= 1;
        if *count != 0 {
            return None;
        }
        self.default.store(true, Ordering::SeqCst);
        let code = self.exit_code()?;
        *owners = Owners::Exiting;
        Some(code)
    }
}

pub(super) fn interrupted() -> bool {
    SIGNALS
        .get()
        .is_some_and(|s| s.cancelled.load(Ordering::Relaxed))
}

/// Opt the CLI into signal handling without checking dispositions or installing
/// handlers. The returned flag also drives secret transfer cancellation.
#[must_use]
pub fn enable_probe_signals() -> &'static AtomicBool {
    CLI_CANCELLED.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

// Library callers that haven't opted in keep their own signal policy.
// A signal can be missed during the first handler registration; send it again.
// If the kernel stalls while loading an executable, cleanup cannot start
// until the load returns. SIGKILL still works.
fn install() -> Result<Option<&'static Signals>> {
    static INSTALL: Mutex<()> = Mutex::new(());
    let Some(cancelled) = CLI_CANCELLED.get() else {
        return Ok(None);
    };
    if let Some(signals) = SIGNALS.get() {
        return Ok(Some(signals));
    }
    // OnceLock alone would serialize publication but not the fallible
    // registrations that must precede it.
    let _install = INSTALL.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(signals) = SIGNALS.get() {
        return Ok(Some(signals));
    }
    let signals = Signals {
        ignored: inherited_ignores().context("check inherited signal dispositions")?,
        default: Arc::new(AtomicBool::new(true)),
        cancelled: Arc::clone(cancelled),
        code: Arc::new(AtomicUsize::new(0)),
        owners: Mutex::new(Owners::Probes(0)),
    };
    for (signal, code) in TERMINATION {
        if signals.ignored.contains(&signal) {
            continue;
        }
        // Keep default termination even between the individual registrations.
        flag::register_conditional_default(signal, Arc::clone(&signals.default))?;
        flag::register_usize(signal, Arc::clone(&signals.code), code)?;
        flag::register(signal, Arc::clone(&signals.cancelled))?;
        // Recheck after recording: the last owner could restore the default
        // and read the exit code between the first check and the store.
        flag::register_conditional_default(signal, Arc::clone(&signals.default))?;
    }
    Ok(Some(finish_install(signals)))
}

fn finish_install(signals: Signals) -> &'static Signals {
    if let Some(code) = signals.exit_code() {
        std::process::exit(code);
    }
    SIGNALS.get_or_init(|| signals)
}

/// Hand termination to cooperative secret transfer cancellation.
///
/// # Errors
/// Returns an error if checking dispositions or installing handlers fails.
pub fn handoff() -> Result<()> {
    if let Some(signals) = install()? {
        signals.handoff();
    }
    Ok(())
}

pub(super) struct Guard(&'static Signals);

impl Guard {
    pub(super) fn enter(group: ProcessGroup) -> Result<Option<Self>> {
        if matches!(group, ProcessGroup::Inherited) {
            return Ok(None);
        }
        let Some(signals) = install()? else {
            return Ok(None);
        };
        match &mut *signals.owners() {
            Owners::Probes(count) => {
                *count += 1;
                signals.default.store(false, Ordering::SeqCst);
            }
            Owners::Exiting => bail!("probe interrupted"),
            Owners::HandedOff => {}
        }
        Ok(Some(Self(signals)))
    }

    pub(super) fn cancelled(&self) -> &'static AtomicBool {
        &self.0.cancelled
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut owners = self.0.owners();
        if let Some(code) = self.0.leave(&mut owners) {
            // Keep admission locked through exit, including any concurrent handoff.
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        process::{Command, Stdio},
        time::Duration,
    };

    use super::*;
    use crate::provider::probe::quiet_status;

    pub(super) const CHILD: &str = "SSHPOD_TEST_PROBE_SIGNALS";

    fn subprocess(case: &str, expected: i32) -> Result<()> {
        let output = Command::new(env::current_exe()?)
            .args(["--exact", "provider::probe::signals::tests::signal_process"])
            .env(CHILD, case)
            .env(
                "XDG_CONFIG_HOME",
                env::current_exe()?.with_extension("empty-config"),
            )
            .stdin(Stdio::null())
            .output()?;
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
        Ok(())
    }

    #[test]
    fn shell_detects_inherited_ignores() -> Result<()> {
        let output = Command::new("/bin/sh")
            .args(["-c", r#"trap '' HUP TERM; exec "$@""#, "sh"])
            .arg(env::current_exe()?)
            .args(["--exact", "provider::probe::signals::tests::signal_process"])
            .env(CHILD, "ignored")
            .stdin(Stdio::null())
            .output()?;
        assert_eq!(output.status.code(), Some(42), "{output:?}");
        Ok(())
    }

    #[test]
    fn provider_list_skips_disposition_check_until_first_isolated_probe() -> Result<()> {
        subprocess("offline", 42)
    }

    #[test]
    fn recorded_signal_exits_before_dispatch() -> Result<()> {
        subprocess("install", 130)
    }

    #[test]
    fn last_owner_permanently_closes_admission() -> Result<()> {
        // A premature exit from Guard::drop would return 143.
        subprocess("owners", 42)
    }

    #[test]
    fn signal_process() -> Result<()> {
        let Ok(case) = env::var(CHILD) else {
            return Ok(());
        };
        if case == "ignored" {
            let ignored = shell_ignores()?;
            assert!(ignored.contains(&SIGHUP));
            assert!(ignored.contains(&SIGTERM));
            assert_eq!(
                ignored.contains(&SIGINT),
                inherited_ignores()?.contains(&SIGINT)
            );
            std::process::exit(42);
        }
        if case == "install" {
            finish_install(Signals {
                ignored: Vec::new(),
                default: Arc::new(AtomicBool::new(true)),
                cancelled: Arc::new(AtomicBool::new(true)),
                code: Arc::new(AtomicUsize::new(130)),
                owners: Mutex::new(Owners::Probes(0)),
            });
            bail!("dispatched after interrupted installation");
        }
        if case == "offline" {
            assert!(Guard::enter(ProcessGroup::Isolated)?.is_none());
            let _cancelled = crate::cli::enable_probe_signals();
            crate::cli::actions::provider::list()?;
            assert!(Guard::enter(ProcessGroup::Inherited)?.is_none());
            assert!(SIGNALS.get().is_none());
            let error = quiet_status(
                Command::new(""),
                ProcessGroup::Isolated,
                Duration::from_secs(1),
            )
            .err()
            .context("probe bypassed disposition check")?;
            assert_eq!(error.to_string(), "check inherited signal dispositions");
            std::process::exit(42);
        }
        let cancelled = enable_probe_signals();
        let outer = Guard::enter(ProcessGroup::Isolated)?.context("missing owner")?;
        let inner = Guard::enter(ProcessGroup::Isolated)?.context("missing nested owner")?;
        let signals = outer.0;
        signals.code.store(143, Ordering::SeqCst);
        cancelled.store(true, Ordering::SeqCst);
        drop(inner);
        assert!(!signals.default.load(Ordering::SeqCst));

        // A spawn attempt would fail with a different error.
        let attempt = || {
            quiet_status(
                Command::new(""),
                ProcessGroup::Isolated,
                Duration::from_secs(1),
            )
        };
        let error = attempt().err().context("started a cancelled image probe")?;
        assert_eq!(error.to_string(), "image presence probe interrupted");

        // Stop immediately before process::exit, deliberately releasing the
        // lock so a competing caller sees the committed state.
        assert_eq!(signals.leave(&mut signals.owners()), Some(143));
        handoff()?;
        let error = std::thread::spawn(attempt)
            .join()
            .map_err(|_| anyhow::anyhow!("competing probe failed"))?
            .err()
            .context("admitted a probe after shutdown")?;
        assert_eq!(error.to_string(), "probe interrupted");
        drop(outer);
        assert_eq!(signals.exit_code(), Some(143));
        std::process::exit(42);
    }
}
