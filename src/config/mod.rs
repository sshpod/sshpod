//! The on-disk provider configuration and workspace lifecycle state.

mod extensions;
mod model;
mod store;

pub(crate) use model::{ComposeState, Config, Dotfiles, Hook, RebuildJournal, WorkspaceTarget};
pub(crate) use store::Store;

#[cfg(test)]
mod tests;
