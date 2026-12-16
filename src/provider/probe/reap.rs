//! Keep an isolated leader's PID reserved until its whole group is stopped.

use std::{
    io,
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid},
};

use super::signals;
use crate::provider::Deadline;

#[derive(Clone, Copy)]
pub(crate) enum ProcessGroup {
    /// A new group, killed as a whole even if the leader exits successfully.
    Isolated,
    /// A child that may prompt on the controlling terminal, such as SSH,
    /// must stay in the foreground group or the prompt stops it with SIGTTIN.
    /// Only the child itself is killed when the probe ends early.
    Inherited,
}

impl ProcessGroup {
    pub(in crate::provider) fn try_wait(self, child: &mut Child) -> io::Result<Option<ExitStatus>> {
        if matches!(self, Self::Isolated) {
            let pid = Pid::from_child(child);
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
            match waitid(WaitId::Pid(pid), options) {
                Ok(None) | Err(Errno::INTR) => return Ok(None),
                Err(error) => return Err(error.into()),
                Ok(Some(_)) => {}
            }
            // Even with both pipes closed a descendant may be running. Signal
            // it before try_wait frees the PID, whether or not we saw a signal.
            // Best effort: the group may already have no live members.
            let _ = kill_process_group(pid, Signal::KILL);
        }
        child.try_wait()
    }
}

pub(super) struct Reap {
    child: Option<Child>,
    group: ProcessGroup,
}

impl Reap {
    pub(super) fn new(child: Child, group: ProcessGroup) -> Self {
        Self {
            child: Some(child),
            group,
        }
    }

    pub(super) fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        let child = self.child.as_mut().context("probe is missing")?;
        let status = self.group.try_wait(child)?;
        if status.is_some() {
            self.child = None;
        }
        Ok(status)
    }

    pub(super) fn shutdown_input(
        &mut self,
        grace: Option<Duration>,
        deadline: Deadline<'_>,
    ) -> Result<()> {
        let Some(grace) = grace else { return Ok(()) };
        let child = self.child.as_mut().context("probe is missing")?;
        drop(child.stdin.take());
        let until = (Instant::now() + grace).min(deadline.until);
        while !deadline.interrupted() && self.try_wait()?.is_none() {
            let Some(remaining) = super::time_left(until) else {
                break;
            };
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
        Ok(())
    }
}

impl Drop for Reap {
    fn drop(&mut self) {
        let Some(child) = &mut self.child else { return };
        // Best effort on early return: the child may already have exited.
        if matches!(self.group, ProcessGroup::Isolated) {
            let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
        }
        let _ = child.kill();
        if matches!(self.group, ProcessGroup::Isolated) {
            reap_isolated(
                || matches!(child.try_wait(), Ok(None)),
                signals::interrupted,
            );
        } else {
            let _ = child.wait();
        }
    }
}

const TERMINATION_GRACE: Duration = Duration::from_millis(500);

fn reap_isolated(mut pending: impl FnMut() -> bool, interrupted: impl Fn() -> bool) {
    // SIGKILL need not wake a child stuck in kernel I/O. A CLI signal can
    // arrive at any point in cleanup, including after a probe timeout.
    let mut until = None;
    while pending() {
        if until.is_none() && interrupted() {
            until = Some(Instant::now() + TERMINATION_GRACE);
        }
        let interval = Duration::from_millis(10);
        if let Some(deadline) = until {
            let Some(remaining) = super::time_left(deadline) else {
                break;
            };
            thread::sleep(interval.min(remaining));
        } else {
            thread::sleep(interval);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn cancellation_during_cleanup_starts_a_bounded_grace_period() {
        let polls = Cell::new(0);
        let start = Instant::now();
        reap_isolated(
            || {
                polls.set(polls.get() + 1);
                assert!(start.elapsed() < Duration::from_secs(3), "cleanup hung");
                true
            },
            || polls.get() >= 2,
        );
        assert!(start.elapsed() >= TERMINATION_GRACE);
    }

    #[test]
    fn uninterrupted_cleanup_waits_for_reaping() {
        let mut polls = 0;
        reap_isolated(
            || {
                polls += 1;
                polls < 3
            },
            || false,
        );
        assert_eq!(polls, 3);
    }
}
