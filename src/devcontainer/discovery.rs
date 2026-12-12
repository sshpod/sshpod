use std::{fs, path::PathBuf};

use super::error::DevContainerError;

/// Maximum sum of UTF-8 workspace-relative candidate paths plus one NUL per
/// record, shared with SSH discovery. Absolute checkout prefixes do not count.
pub(crate) const DISCOVERY_LIMIT: usize = 64 * 1024;

/// Conventional project configuration inside the Dev Container directory.
pub const PRIMARY_CONFIG: &str = ".devcontainer/devcontainer.json";
/// Conventional project configuration at the workspace root.
pub const ROOT_CONFIG: &str = ".devcontainer.json";
/// Display pattern for configurations in direct subdirectories.
pub const NESTED_CONFIG_PATTERN: &str = ".devcontainer/<folder>/devcontainer.json";

/// A discovery location recognized by the Dev Container specification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigLocation {
    /// The configuration directly inside `.devcontainer`.
    Primary,
    /// The configuration at the project root.
    Root,
    /// A configuration for one profile under `.devcontainer`.
    Nested {
        /// Name of the direct subdirectory.
        folder: String,
    },
}

/// One existing file discovered for a project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigCandidate {
    /// Canonical workspace root used to discover the file.
    pub workspace_root: PathBuf,
    /// Workspace-relative name used for selection.
    pub relative_path: String,
    /// Path to the configuration under the canonical root.
    pub path: PathBuf,
    /// Discovery rule that found this file.
    pub location: ConfigLocation,
}

/// Find all Dev Container configuration locations defined for a workspace.
///
/// # Errors
///
/// Returns an error if the workspace cannot be resolved or its `.devcontainer`
/// directory cannot be inspected.
pub fn discover(
    workspace_root: &std::path::Path,
) -> Result<Vec<ConfigCandidate>, DevContainerError> {
    let root = workspace_root
        .canonicalize()
        .map_err(|source| DevContainerError::Io {
            path: workspace_root.to_path_buf(),
            source,
        })?;
    let mut candidates = Vec::new();
    let mut discovery_bytes = 0;
    for (relative_path, location) in [
        (PRIMARY_CONFIG, ConfigLocation::Primary),
        (ROOT_CONFIG, ConfigLocation::Root),
    ] {
        let path = root.join(relative_path);
        if path.is_file() {
            discovery_bytes += relative_path.len() + 1;
            candidates.push(ConfigCandidate {
                workspace_root: root.clone(),
                relative_path: relative_path.to_owned(),
                path,
                location,
            });
        }
    }

    let nested_root = root.join(".devcontainer");
    if !nested_root.is_dir() {
        return Ok(candidates);
    }
    let entries = fs::read_dir(&nested_root).map_err(|source| DevContainerError::Io {
        path: nested_root.clone(),
        source,
    })?;
    let mut nested = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| DevContainerError::Discovery {
            path: nested_root.clone(),
            message: error.to_string(),
        })?;
        if !entry.path().join("devcontainer.json").is_file() {
            continue;
        }
        let folder = entry
            .file_name()
            .into_string()
            .map_err(|_| DevContainerError::Discovery {
                path: nested_root.clone(),
                message: "configuration folder name is not valid UTF-8".to_owned(),
            })?;
        let relative_path = format!(".devcontainer/{folder}/devcontainer.json");
        discovery_bytes += relative_path.len() + 1;
        if discovery_bytes > DISCOVERY_LIMIT {
            return Err(DevContainerError::Discovery {
                path: nested_root,
                message: "Dev Container discovery exceeds the 64 KiB limit".into(),
            });
        }
        nested.push(ConfigCandidate {
            workspace_root: root.clone(),
            path: root.join(&relative_path),
            relative_path,
            location: ConfigLocation::Nested { folder },
        });
    }
    nested.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    candidates.extend(nested);
    Ok(candidates)
}
