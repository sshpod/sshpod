//! Optional, pinned sshpod-agent release acquisition and staging.

pub(crate) mod cache;
pub(crate) mod container_stage;
pub(crate) mod herdr;
pub(crate) mod provider_stage;
pub(crate) mod release;
pub(crate) mod telemetry;

use std::{error::Error, fmt};

const BINARY: &str = "sshpod-agent";

#[derive(Debug)]
pub(crate) struct CompanionError {
    operation: &'static str,
    source: anyhow::Error,
}

impl CompanionError {
    fn during(operation: &'static str) -> impl FnOnce(anyhow::Error) -> Self {
        move |source| Self { operation, source }
    }
}

impl fmt::Display for CompanionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.operation)
    }
}

impl Error for CompanionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}
