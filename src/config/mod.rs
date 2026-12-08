//! The on-disk provider configuration and workspace lifecycle state.

mod model;
mod store;

pub(crate) use model::{Config, Hook, RebuildJournal, WorkspaceTarget};
pub(crate) use store::Store;

#[cfg(test)]
mod tests;
