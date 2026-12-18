//! Run the companion's monitor in the selected workspace session.

use anyhow::Result;

use crate::{config::Store, workspace};

pub use crate::companion::telemetry::monitor::Options;
pub(crate) use crate::companion::telemetry::monitor::{herdr_machine, herdr_workspace};

/// Stream workspace telemetry using the companion inside the running container.
///
/// # Errors
///
/// Returns an error if the options are invalid or the monitoring session cannot
/// be opened.
pub fn execute(workspace: &str, provider: Option<&str>, options: &Options) -> Result<()> {
    workspace::enter_monitor(&Store::discover()?, workspace, provider, options)
}
