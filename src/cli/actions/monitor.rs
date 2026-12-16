//! Run the companion's monitor in the selected workspace session.

use anyhow::{Result, ensure};

use crate::{config::Store, workspace};

/// Options forwarded to the companion monitor when explicitly selected.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Options {
    /// Sample once and exit.
    pub once: bool,
    /// Write one JSON object per sample.
    pub json: bool,
    /// Seconds between samples.
    pub interval: Option<u64>,
    /// Memory alert threshold in percent.
    pub memory_threshold: Option<u8>,
    /// CPU alert threshold in percent.
    pub cpu_threshold: Option<u8>,
    /// Workspace disk alert threshold in percent.
    pub disk_threshold: Option<u8>,
    /// Workspace inode alert threshold in percent.
    pub inode_threshold: Option<u8>,
    /// Herdr machine ID or label.
    pub herdr_machine: Option<String>,
    /// Herdr workspace ID.
    pub herdr_workspace: Option<String>,
}

impl Options {
    pub(crate) fn arguments(&self) -> Result<Vec<String>> {
        let mut args = vec!["monitor".to_owned()];
        if self.once {
            args.push("--once".into());
        }
        if self.json {
            args.push("--json".into());
        }
        if let Some(interval) = self.interval {
            ensure!(
                (1..=3600).contains(&interval),
                "--interval must be 1–3600 seconds"
            );
            args.extend(["--interval".into(), interval.to_string()]);
        }
        for (flag, value) in [
            ("--memory-threshold", self.memory_threshold),
            ("--cpu-threshold", self.cpu_threshold),
            ("--disk-threshold", self.disk_threshold),
            ("--inode-threshold", self.inode_threshold),
        ] {
            if let Some(value) = value {
                ensure!((1..=100).contains(&value), "{flag} must be 1–100 percent");
                args.extend([flag.into(), value.to_string()]);
            }
        }
        if let Some(machine) = &self.herdr_machine {
            args.extend([
                "--herdr-machine".into(),
                herdr_machine(machine).map_err(anyhow::Error::msg)?,
            ]);
        }
        if let Some(workspace) = &self.herdr_workspace {
            args.extend([
                "--herdr-workspace".into(),
                herdr_workspace(workspace).map_err(anyhow::Error::msg)?,
            ]);
        }
        Ok(args)
    }
}

pub(crate) fn herdr_machine(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" ._-".contains(&byte))
    {
        return Err("expected a Herdr machine ID or label using ASCII letters, digits, spaces, dots, underscores, or hyphens".into());
    }
    Ok(value.to_owned())
}

pub(crate) fn herdr_workspace(value: &str) -> Result<String, String> {
    if value.len() > 128
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err("expected a Herdr workspace ID using ASCII letters, digits, dots, underscores, or hyphens".into());
    }
    Ok(value.to_owned())
}

/// Stream workspace telemetry using the companion inside the running container.
///
/// # Errors
///
/// Returns an error if the options are invalid or the monitoring session cannot
/// be opened.
pub fn execute(workspace: &str, provider: Option<&str>, options: &Options) -> Result<()> {
    let args = options.arguments()?;
    workspace::enter_monitor(&Store::discover()?, workspace, provider, &args)
}
