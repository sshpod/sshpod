mod journal;
pub(crate) use journal::{MAX_BYTES, Timeline, capture_attempt, record_progress};

use std::{
    env, fmt,
    io::{self, IsTerminal, Write},
    sync::OnceLock,
    time::Instant,
};

use anstream::AutoStream;
use anyhow::Result;
use clap::builder::styling::AnsiColor;
use jiff::Timestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Emergency,
    Alert,
    Critical,
    Error,
    Warn,
    Notice,
    Done,
    Info,
    Debug,
}

impl Level {
    /// Use the RFC 5424 severity order. Successful operations count as notices.
    const fn severity(self) -> u8 {
        match self {
            Self::Emergency => 0,
            Self::Alert => 1,
            Self::Critical => 2,
            Self::Error => 3,
            Self::Warn => 4,
            Self::Notice | Self::Done => 5,
            Self::Info => 6,
            Self::Debug => 7,
        }
    }

    fn from_setting(setting: &str) -> Self {
        match setting.trim().to_ascii_lowercase().as_str() {
            "emerg" | "emergency" | "0" => Self::Emergency,
            "alert" | "1" => Self::Alert,
            "crit" | "critical" | "2" => Self::Critical,
            "err" | "error" | "3" => Self::Error,
            "warn" | "warning" | "4" => Self::Warn,
            "notice" | "5" => Self::Notice,
            "debug" | "7" => Self::Debug,
            _ => Self::Info,
        }
    }
}

static THRESHOLD: OnceLock<Level> = OnceLock::new();

/// Report sshpod progress without making a closed stderr fail the operation.
pub(crate) fn emit(level: Level, message: fmt::Arguments<'_>) {
    journal::record_progress(level, message);
    let threshold = THRESHOLD
        .get_or_init(|| Level::from_setting(&env::var("SSHPOD_LOG_LEVEL").unwrap_or_default()));
    if level.severity() > threshold.severity() {
        return;
    }
    write_stderr(level, message);
}

/// Report a notice that every log level shows, because the operation is
/// not the one the user's configuration describes. Callers pass escaped,
/// bounded text.
pub(crate) fn announce(message: fmt::Arguments<'_>) {
    journal::record_progress(Level::Notice, message);
    write_stderr(Level::Notice, message);
}

fn write_stderr(level: Level, message: fmt::Arguments<'_>) {
    let stderr = io::stderr();
    let mut out = if stderr.is_terminal() {
        AutoStream::auto(stderr.lock())
    } else {
        AutoStream::never(stderr.lock())
    };
    let _ = write_line(&mut out, Timestamp::now(), level, message);
}

fn write_line(
    out: &mut impl Write,
    timestamp: Timestamp,
    level: Level,
    message: fmt::Arguments<'_>,
) -> io::Result<()> {
    let (label, color) = match level {
        Level::Emergency => ("emerg", AnsiColor::Red),
        Level::Alert => ("alert", AnsiColor::Red),
        Level::Critical => ("crit", AnsiColor::Red),
        Level::Error => ("error", AnsiColor::Red),
        Level::Warn => ("warn", AnsiColor::Yellow),
        Level::Notice => ("notice", AnsiColor::Blue),
        Level::Done => ("done", AnsiColor::Green),
        Level::Info => ("info", AnsiColor::Cyan),
        Level::Debug => ("debug", AnsiColor::BrightBlack),
    };
    let style = color.on_default();
    writeln!(out, "[{timestamp:.0}] {style}{label}{style:#} {message}")
}

pub(crate) fn timed<T>(
    action: &str,
    workspace: &str,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    emit(
        Level::Info,
        format_args!("{action} workspace {workspace:?}"),
    );

    let result = run();
    let elapsed = started.elapsed().as_secs_f64();
    let (level, outcome) = if result.is_ok() {
        (Level::Done, "Finished")
    } else {
        (Level::Error, "Failed")
    };
    emit(
        level,
        format_args!(
            "{outcome} {action_lower} workspace {workspace:?} ({elapsed:.2}s)",
            action_lower = action.to_ascii_lowercase(),
        ),
    );
    result
}

#[cfg(test)]
mod tests {
    use super::{AnsiColor, AutoStream, Level, Timestamp, write_line};

    #[test]
    fn labels_only_the_severity_in_color() -> anyhow::Result<()> {
        for (level, label, color) in [
            (Level::Emergency, "emerg", AnsiColor::Red),
            (Level::Alert, "alert", AnsiColor::Red),
            (Level::Critical, "crit", AnsiColor::Red),
            (Level::Notice, "notice", AnsiColor::Blue),
            (Level::Info, "info", AnsiColor::Cyan),
            (Level::Done, "done", AnsiColor::Green),
            (Level::Warn, "warn", AnsiColor::Yellow),
            (Level::Error, "error", AnsiColor::Red),
            (Level::Debug, "debug", AnsiColor::BrightBlack),
        ] {
            let time = Timestamp::UNIX_EPOCH;
            let message = format_args!("Starting test");
            let style = color.on_default();
            let mut styled = Vec::new();
            write_line(&mut styled, time, level, message)?;
            assert_eq!(
                String::from_utf8(styled)?,
                format!("[{time:.0}] {style}{label}{style:#} Starting test\n")
            );
            let mut plain = Vec::new();
            write_line(&mut AutoStream::never(&mut plain), time, level, message)?;
            assert_eq!(
                String::from_utf8(plain)?,
                format!("[{time:.0}] {label} Starting test\n")
            );
        }
        Ok(())
    }

    #[test]
    fn maps_the_standard_syslog_thresholds() {
        for (number, name) in [
            "emergency",
            "alert",
            "critical",
            "error",
            "warning",
            "notice",
            "info",
            "debug",
        ]
        .into_iter()
        .enumerate()
        {
            let level = Level::from_setting(name);
            assert_eq!(level, Level::from_setting(&number.to_string()));
            assert_eq!(usize::from(level.severity()), number);
        }
        assert_eq!(Level::Done.severity(), Level::Notice.severity());
        assert_eq!(Level::from_setting("unknown"), Level::Info);
    }
}
