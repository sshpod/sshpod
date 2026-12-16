//! Library components behind the sshpod command-line tool.
//!
//! The CLI routes workspace requests through provider selection and lifecycle
//! planning. The Dev Container API parses and validates project data without
//! executing it. Workspace orchestration, persistent state, and the SSH
//! transport remain internal to keep that boundary explicit.

pub mod cli;
mod companion;
mod config;
pub mod devcontainer;
mod diagnostics;
mod file_manifest;
mod identity;
mod naming;
pub mod podman;
mod progress;
mod provider;
mod workspace;

#[cfg(test)]
#[path = "../tests/workspace_session/ssh_config/companion_runtime.rs"]
mod companion_runtime_tests;
