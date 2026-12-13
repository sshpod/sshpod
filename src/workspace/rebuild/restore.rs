//! Confirm the original instance and restore its ephemeral files before
//! handing the remaining hook checkpoint back to `up`.
use std::time::Instant;

use anyhow::Result;

use super::super::secrets::{self, Inputs, SecretError};
use super::Replacement;
use crate::podman::{Liveness, Logs, ManagedContainer, Outcome, Sample, StartupError};

pub(super) enum Restored {
    /// Running when the rebuild started with it running, otherwise untouched.
    Confirmed,
    /// The original is running, but its mapped secrets are unavailable.
    Unprovisioned(anyhow::Error),
    Stopped(StartupError),
    Restarted(StartupError),
    Unknown(StartupError),
    /// Left stopped because published ports could not be verified.
    Held(anyhow::Error),
    /// The canonical name no longer refers to the original.
    Displaced,
}

impl Replacement<'_> {
    pub(super) fn restored(
        &mut self,
        original: &ManagedContainer,
        inspected: Instant,
        start: bool,
    ) -> Result<Restored> {
        let outcome = self.journal.was_running.then(|| {
            // The original's command mode is unknown. Confirm the same
            // instance through the restored canonical name and original ID.
            let liveness = Liveness::named(self.executor, &self.name, &original.id, Logs::Retained);
            if start {
                liveness.start()
            } else {
                let first = (original.status == "running")
                    .then(|| Sample::observed(original.started_at.as_deref(), inspected))
                    .flatten();
                liveness.confirm(first)
            }
        });
        let restored = match outcome {
            // Rollback checkpoints a pending hook before starting Podman.
            // A crash after that start leaves an already running original.
            Some(Ok(_))
                if self.journal.replacement.is_some() && self.target()?.pending_hook.is_some() =>
            {
                self.provision_original(original)?
            }
            None | Some(Ok(_)) => Restored::Confirmed,
            Some(Err(error)) => match error.outcome() {
                Outcome::Stopped => Restored::Stopped(error),
                Outcome::Restarted => Restored::Restarted(error),
                Outcome::Unknown => Restored::Unknown(error),
                Outcome::Gone => Restored::Displaced,
            },
        };
        // Keep the journal across delivery. A reported failure leaves the
        // hook checkpoint intact and the restored name usable by `up`.
        self.persist(true)?;
        Ok(restored)
    }

    fn provision_original(&mut self, original: &ManagedContainer) -> Result<Restored> {
        // The checkout may now describe the failed replacement.
        let (executor, workspace) = (self.executor, self.workspace);
        let user = original.secret_user.as_deref().filter(|s| *s != "@");
        let inputs = if self.payload.is_empty() {
            Inputs::Client(&self.target()?.secret_mappings)
        } else {
            Inputs::Loaded(&self.payload)
        };
        Ok(match secrets::provision(executor, workspace, original, user, inputs) {
            Ok(()) => Restored::Confirmed,
            Err(error) if matches!(error.downcast_ref::<SecretError>(), Some(SecretError::MissingMount)) => {
                Restored::Unprovisioned(error.context(format!(
                    "restored the original container without the required mount; fix the replacement failure and rebuild to keep the mappings, or unmap all secrets and {}",
                    self.up_advice("resume pending hooks")
                )))
            }
            Err(error) => Restored::Unprovisioned(error.context(format!(
                "restored the original container but could not provision mapped secrets; fix the secret mappings and {}",
                self.up_advice("retry delivery and resume pending hooks")
            ))),
        })
    }

    pub(super) fn up_advice(&self, purpose: &str) -> String {
        format!(
            "restore the original creation settings in the Dev Container configuration, then run sshpod up {} --provider {} to {purpose}",
            self.workspace,
            self.executor.provider_name()
        )
    }
}
