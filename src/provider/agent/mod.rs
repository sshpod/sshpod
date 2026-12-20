//! Invocation-owned client-agent transport. No repository input selects it.

mod lease;
mod paths;
mod relay;

pub(crate) use lease::{Lease, hold_session};
pub(crate) use paths::{Generation, GenerationStorage, valid_hex as valid_generation};
pub(crate) use relay::run as relay;

pub(crate) const TARGET: &str = "/run/sshpod-agent";
