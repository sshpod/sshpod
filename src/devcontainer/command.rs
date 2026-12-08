use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// A command that is executed either through a shell or directly.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Command {
    /// Script text interpreted by the execution environment’s shell.
    Shell(String),
    /// Executable and arguments passed directly to the process runner.
    Exec(Vec<String>),
}

/// A Dev Container lifecycle command in any schema-supported representation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LifecycleCommand {
    /// Script text interpreted by the execution environment’s shell.
    Shell(String),
    /// Executable and arguments passed directly to the process runner.
    Exec(Vec<String>),
    /// Named commands that can run concurrently within the same lifecycle stage.
    Parallel(IndexMap<String, Command>),
}
