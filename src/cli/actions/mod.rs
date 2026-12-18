//! Present workspace operations and adapt their results to CLI output.

pub mod check;
pub mod customizations;
pub mod delete;
pub mod doctor;
pub mod down;
pub mod forward;
pub mod json;
pub mod list;
pub mod logs;
pub mod monitor;
pub mod provider;
pub mod provider_doctor;
pub mod pull;
pub mod rebuild;
pub mod secret;
pub mod session;
mod ssh_authorize;
pub mod ssh_config;
pub mod status;
mod table;
pub mod up;

/// An operation selected through the command-line interface.
#[derive(Debug, Eq, PartialEq)]
pub enum Action {
    /// Serve one invocation's filtered agent connections.
    #[doc(hidden)]
    AgentRelay(std::path::PathBuf, bool),
    /// Preserve the lifetime pipe for foreground clients that close inherited descriptors.
    #[doc(hidden)]
    AgentLifetime(u32),
    /// Show configured workspaces and their observed state.
    List,
    /// Check a Dev Container in the current checkout.
    Check {
        /// Explicit workspace-relative Dev Container configuration path.
        config: Option<String>,
        /// Configured provider to check for readiness as well.
        provider: Option<String>,
    },
    /// Write structured JSON for an inspection command.
    Json(json::Inspection),
    /// Start one workspace target.
    Up {
        /// Override the provider's agent forwarding preference.
        forward_agent: Option<bool>,
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Explicit workspace-relative Dev Container configuration path.
        devcontainer: Option<String>,
        /// Network Git URL for bootstrapping an SSH workspace.
        repo: Option<String>,
        /// Branch, tag, commit, or `refs/` name to check out when creating an SSH target.
        git_ref: Option<String>,
        /// Checkout-relative directory used as the workspace root of a new managed Git target.
        subdir: Option<String>,
        /// Temporary runtime grants for the explicitly selected provider.
        allow: Vec<String>,
    },
    /// Delete the selected container and forget its target binding.
    Delete {
        /// Request checkout removal.
        purge: bool,
        /// Skip the Git data-loss guard.
        force: bool,
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
    },
    /// Replace a managed workspace container.
    Rebuild {
        /// Override the provider's agent forwarding preference.
        forward_agent: Option<bool>,
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Temporary runtime grants for the explicitly selected provider.
        allow: Vec<String>,
    },
    /// Fetch and fast-forward the checkout in a running SSH workspace.
    Pull {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
    },
    /// Manage automatic delivery paths offline.
    SecretMapping {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Configuration operation.
        operation: secret::Mapping,
    },
    /// Manage files on the running container's tmpfs.
    Secret {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Absolute container path of the managed secret directory.
        to: String,
        /// Whether to publish files or remove the directory.
        operation: secret::Operation,
    },
    /// Inspect one workspace target.
    Status {
        /// Include session file metadata in this observation.
        secrets: bool,
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
    },
    /// Stop one workspace target.
    Down {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
    },
    /// Run a command or open the preferred shell in an existing workspace.
    Exec {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Executable followed by its arguments.
        command: Vec<String>,
        /// Environment overrides for this session.
        environment: session::Environment,
        /// How the session enters the workspace.
        entry: session::SessionEntry,
    },
    /// Attach to the preferred shell and run the configured attach hook.
    Shell {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Environment overrides for this session.
        environment: session::Environment,
        /// How the session enters the workspace.
        entry: session::SessionEntry,
    },
    /// Generate an OpenSSH configuration entry.
    SshConfig {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// SSH daemon port in the container.
        port: u16,
        /// SSH login user in the container.
        user: Option<String>,
        /// Opt in to forwarding the local OpenSSH agent to the session.
        forward_agent: bool,
        /// Verify the relay and SSH server before printing the entry.
        check: bool,
    },
    /// Relay OpenSSH protocol bytes to the container.
    SshProxy {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// SSH daemon port in the container.
        port: u16,
        /// Use non-interactive SSH when verifying a provider relay.
        check: bool,
    },
    /// Print tool-specific settings from the selected project.
    Customizations {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Tool key to select from the project’s customizations.
        tool: Option<String>,
    },
    /// Forward container TCP streams on local loopback until interrupted.
    Forward {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
        /// Optional mapping that overrides the project’s declared forwarding ports.
        mapping: Option<String>,
        /// Seconds to wait for relay peers to close.
        close_wait: Option<u8>,
    },
    /// Read the latest local provisioning log for a target.
    Logs {
        /// Logical workspace name.
        workspace: String,
        /// Explicit provider selection, when supplied.
        provider: Option<String>,
    },
    /// Show configured providers.
    ProviderList,
    /// Show settings and runtime observations for one provider.
    ProviderShow {
        /// Provider name in the local configuration.
        name: String,
        /// Print JSON output.
        json: bool,
        /// Run provider readiness checks.
        check: bool,
    },
    /// Add a local or SSH provider.
    ProviderAdd {
        /// Provider name in the local configuration.
        name: String,
        /// Transport requested by the CLI, local or SSH.
        provider_type: String,
        /// Host or alias passed to the system SSH client.
        host: Option<String>,
        /// Provider-specific Podman command override.
        podman: Option<String>,
        /// Additional connection arguments passed to the system SSH client.
        ssh_args: Vec<String>,
    },
    /// Delete an unused provider.
    ProviderDelete {
        /// Provider name in the local configuration.
        name: String,
    },
    /// Check whether the local Podman CLI can be executed.
    Doctor,
    /// Inspect a configured provider.
    ProviderDoctor {
        /// Configured provider name.
        provider: String,
        /// Print JSON output.
        json: bool,
    },
}
