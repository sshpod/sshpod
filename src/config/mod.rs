//! The on-disk provider configuration and workspace lifecycle state.

mod approval;
mod commit;
mod extensions;
mod lock;
mod model;
mod provider;
pub(crate) use provider::{ProviderConfig, RestartPolicy};
mod receipts;
mod store;
mod subdir;

pub(crate) use approval::{AllowList, AllowSetting, parse_allow};
pub(crate) use commit::{ComposeRetention, TargetWrite};
pub(crate) use lock::{LockError, LockGuard};
pub(crate) use model::{
    AgentGeneration, CheckoutToken, CompanionConfig, ComposeAgent, ComposeRecovery,
    ComposeSecretMount, ComposeState, Config, Dotfiles, Hook, PostStartRecord, RebuildJournal,
    SecretMapping, WorkspaceTarget,
};
pub(crate) use receipts::ReceiptProblem;
pub(crate) use store::{ReceiptCleanupError, Store, UnsyncedSaveError};
pub(crate) use subdir::{InvalidSubdir, WorkspaceSubdir};

#[cfg(test)]
pub(crate) use lock::tests::TempDir;

#[cfg(test)]
mod tests;
