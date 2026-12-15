//! Command-line parsing, dispatch, and output for the sshpod binary.
//!
//! Argument definitions produce an action. The binary invokes that action,
//! directs diagnostics to stderr, and preserves stdout for command results.

pub mod actions;
pub mod commands;
pub mod dispatch;

mod start;
pub use self::start::{start, start_invocation};
pub use crate::provider::probe::signals::{enable_probe_signals, handoff};
