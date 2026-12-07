pub mod customizations;
pub mod delete;
pub mod doctor;
pub mod down;
pub mod forward;
pub mod list;
pub mod provider;
pub mod rebuild;
pub mod session;
pub mod status;
pub mod sync;
pub mod up;

/// An operation selected through the command-line interface.
#[derive(Debug, Eq, PartialEq)]
pub enum Action {
    /// Show configured workspaces and their observed state.
    List,
    /// Start one workspace target.
    Up {
        workspace: String,
        provider: Option<String>,
        devcontainer: Option<String>,
    },
    /// Delete the selected container and forget its target binding.
    Delete {
        workspace: String,
        provider: Option<String>,
    },
    /// Replace a managed workspace container.
    Rebuild {
        workspace: String,
        provider: Option<String>,
    },
    /// Inspect one workspace target.
    Status {
        workspace: String,
        provider: Option<String>,
    },
    /// Stop one workspace target.
    Down {
        workspace: String,
        provider: Option<String>,
    },
    /// Run a command or open the preferred shell in an existing workspace.
    Exec {
        workspace: String,
        provider: Option<String>,
        command: Vec<String>,
    },
    /// Attach to the preferred shell and run the configured attach hook.
    Shell {
        workspace: String,
        provider: Option<String>,
    },
    /// Print tool-specific settings from the selected project.
    Customizations {
        workspace: String,
        provider: Option<String>,
        tool: Option<String>,
    },
    /// Forward container TCP streams on local loopback until interrupted.
    Forward {
        workspace: String,
        provider: Option<String>,
        mapping: Option<String>,
        close_wait: Option<u8>,
    },
    /// Synchronize the current project into an SSH workspace.
    Sync {
        workspace: String,
        provider: Option<String>,
    },
    /// Show configured providers.
    ProviderList,
    /// Add a local or SSH provider.
    ProviderAdd {
        name: String,
        provider_type: String,
        host: Option<String>,
        podman: Option<String>,
        ssh_args: Vec<String>,
    },
    /// Delete an unused provider.
    ProviderDelete { name: String },
    /// Check whether the local Podman CLI can be executed.
    Doctor,
}
