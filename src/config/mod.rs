//! The on-disk provider configuration and workspace lifecycle state.

mod approval;
mod commit;
mod extensions;
mod lock;
mod model;
mod provider;
mod store;
mod subdir;

pub(crate) use approval::{AllowList, AllowSetting, parse_allow};
pub(crate) use commit::{ComposeRetention, TargetWrite};
pub(crate) use lock::{LockError, LockGuard};
pub(crate) use model::{
    AgentGeneration, ComposeState, Config, Dotfiles, Hook, RebuildJournal, WorkspaceTarget,
};
pub(crate) use store::Store;
pub(crate) use subdir::{InvalidSubdir, WorkspaceSubdir};

#[cfg(test)]
pub(crate) use lock::tests::TempDir;

#[cfg(test)]
mod tests;
