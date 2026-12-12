//! Capture provisioning progress without retaining subprocess output.

use std::{
    cell::RefCell,
    collections::VecDeque,
    fmt,
    io::{self, Write},
};

use anyhow::Result;
use jiff::Timestamp;

use super::Level;

pub(crate) const MAX_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub(crate) struct Timeline {
    lines: VecDeque<String>,
    bytes: usize,
}

impl Timeline {
    fn push(&mut self, line: String) {
        if line.len() > MAX_BYTES {
            return;
        }
        while self.bytes + line.len() > MAX_BYTES {
            if let Some(oldest) = self.lines.pop_front() {
                self.bytes -= oldest.len();
            }
        }
        self.bytes += line.len();
        self.lines.push_back(line);
    }
}

thread_local! {
    // Workspace operations run synchronously. Subprocess output is deliberately
    // kept out of the journal because repository hooks can print arbitrary data.
    static ACTIVE: RefCell<Option<Timeline>> = const { RefCell::new(None) };
}

pub(crate) fn record_progress(level: Level, message: fmt::Arguments<'_>) {
    let label = match level {
        Level::Info => "info",
        Level::Done => "done",
        Level::Error => "error",
        _ => return,
    };
    ACTIVE.with_borrow_mut(|active| {
        if let Some(timeline) = active {
            timeline.push(format!("[{:.0}] {label} {message}\n", Timestamp::now()));
        }
    });
}

impl Timeline {
    pub(crate) fn notice(&mut self, message: &str) {
        self.push(format!("[{:.0}] notice {message}\n", Timestamp::now()));
    }

    pub(crate) fn write_to(&self, out: &mut impl Write) -> io::Result<()> {
        for line in &self.lines {
            out.write_all(line.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) fn capture_attempt<T>(
    workspace: &str,
    provider: &str,
    operation: &str,
    run: impl FnOnce() -> Result<T>,
) -> (Result<T>, Timeline) {
    let previous = ACTIVE.replace(Some(Timeline::default()));
    record_progress(
        Level::Info,
        format_args!("{operation} began for {workspace}/{provider}"),
    );
    let result = run();
    if result.is_ok() {
        record_progress(Level::Done, format_args!("{operation} completed"));
    } else {
        record_progress(Level::Error, format_args!("{operation} failed"));
    }
    let timeline = ACTIVE.replace(previous).unwrap_or_default();
    (result, timeline)
}

#[cfg(test)]
mod tests {
    use super::{MAX_BYTES, Timeline};

    #[test]
    fn keeps_the_newest_complete_entries_within_the_budget() {
        let mut timeline = Timeline::default();
        timeline.push("o".repeat(MAX_BYTES));
        timeline.push("new entry\n".into());
        assert_eq!(timeline.bytes, 10);
        assert_eq!(timeline.lines, ["new entry\n"]);
    }
}
