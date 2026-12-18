//! Start or resume workspace setup and show how to open a shell.

use std::{
    env,
    io::{self, IsTerminal, Write},
};

use anstream::AutoStream;
use anyhow::{Context, Result, ensure};

use crate::{
    cli::commands::OPTION_STYLE,
    config::{Store, WorkspaceSubdir},
    progress::{self, Level},
    workspace,
};

/// Start a workspace on one provider.
///
/// # Errors
///
/// Returns an error when configuration, source preparation, or Podman execution fails.
pub fn execute(
    workspace_name: &str,
    provider: Option<&str>,
    devcontainer: Option<&str>,
    repo: Option<&str>,
) -> Result<()> {
    execute_with_ref(workspace_name, provider, devcontainer, repo, None)
}

/// Start a workspace, optionally selecting the initial managed checkout ref.
/// # Errors
///
/// Returns an error if the ref, configuration, checkout, or runtime fails.
pub fn execute_with_ref(
    workspace_name: &str,
    provider: Option<&str>,
    devcontainer: Option<&str>,
    repo: Option<&str>,
    git_ref: Option<&str>,
) -> Result<()> {
    execute_with_allow(workspace_name, provider, devcontainer, repo, git_ref, &[])
}

/// Start a workspace with temporary grants for an explicitly selected provider.
///
/// # Errors
///
/// Returns an error for invalid grants or when workspace startup fails.
pub fn execute_with_allow(
    workspace_name: &str,
    provider: Option<&str>,
    devcontainer: Option<&str>,
    repo: Option<&str>,
    git_ref: Option<&str>,
    allow: &[String],
) -> Result<()> {
    execute_with_subdir(
        workspace_name,
        provider,
        devcontainer,
        repo,
        git_ref,
        None,
        allow,
    )
}

/// Start a workspace, optionally using a subdirectory of a new managed Git
/// checkout as the workspace root.
///
/// # Errors
///
/// Returns an error for an invalid subdirectory or grants, or when workspace
/// startup fails.
pub fn execute_with_subdir(
    workspace_name: &str,
    provider: Option<&str>,
    devcontainer: Option<&str>,
    repo: Option<&str>,
    git_ref: Option<&str>,
    subdir: Option<&str>,
    allow: &[String],
) -> Result<()> {
    execute_with_options(
        workspace_name,
        provider,
        &UpOptions {
            devcontainer,
            repo,
            git_ref,
            subdir,
            allow,
            forward_agent: None,
        },
    )
}

/// Options for one `sshpod up` invocation.
#[derive(Clone, Copy, Debug, Default)]
pub struct UpOptions<'a> {
    /// Dev Container configuration path relative to the workspace root.
    pub devcontainer: Option<&'a str>,
    /// Repository to clone instead of inferring the source.
    pub repo: Option<&'a str>,
    /// Git ref for a new managed Git checkout.
    pub git_ref: Option<&'a str>,
    /// Subdirectory of a new managed Git checkout to use as the workspace root.
    pub subdir: Option<&'a str>,
    /// Temporary runtime grants for an explicitly selected provider.
    pub allow: &'a [String],
    /// Override the provider's agent forwarding preference.
    pub forward_agent: Option<bool>,
}

/// Start a workspace with every invocation option.
///
/// # Errors
///
/// Returns an error for an invalid subdirectory or grants, or when workspace
/// startup fails.
pub fn execute_with_options(
    workspace_name: &str,
    provider: Option<&str>,
    options: &UpOptions<'_>,
) -> Result<()> {
    let &UpOptions {
        devcontainer,
        repo,
        git_ref,
        subdir,
        allow,
        forward_agent,
    } = options;
    ensure!(
        allow.is_empty() || provider.is_some(),
        "--allow requires --provider"
    );
    let subdir = subdir
        .map(|value| {
            WorkspaceSubdir::from_argument(value)
                .with_context(|| format!("invalid --subdir {value:?}"))
        })
        .transpose()?;
    let allow = crate::config::parse_allow(allow)?;
    let result = progress::timed("Starting", workspace_name, || {
        let store = Store::discover()?;
        let current_directory =
            env::current_dir().context("failed to read the current directory")?;
        workspace::up(
            &store,
            workspace::UpRequest {
                forward_agent,
                workspace: workspace_name,
                provider,
                devcontainer,
                repo,
                git_ref,
                subdir: subdir.as_ref(),
                current_directory: &current_directory,
                allow: &allow,
            },
        )
    })?;
    if result.operation == "created and started" {
        super::ssh_config::warn_missing_authorization(&result.workspace, &result.provider);
    }
    report(&result)?;
    let stderr = io::stderr();
    if stderr.is_terminal() {
        let _ = write_attach_hint(
            &mut AutoStream::auto(stderr.lock()),
            &result.workspace,
            &result.provider,
        );
    }
    Ok(())
}

fn write_attach_hint(out: &mut impl Write, workspace: &str, provider: &str) -> io::Result<()> {
    writeln!(
        out,
        "Open a shell: {OPTION_STYLE}sshpod ssh {workspace} --provider {provider}{OPTION_STYLE:#}"
    )
}

pub(super) fn report(result: &workspace::UpResult) -> Result<()> {
    emit_diagnostics(result);
    writeln!(
        io::stdout().lock(),
        "Workspace {:?} {} on provider {:?} ({})",
        result.workspace,
        result.operation,
        result.provider,
        result.container
    )
    .context("failed to write workspace result")
}

pub(super) fn emit_diagnostics(result: &workspace::UpResult) {
    if result.legacy {
        progress::emit(
            Level::Warn,
            format_args!(
                "Legacy managed container has no creation fingerprint; compatibility could not be verified."
            ),
        );
    }
    for diagnostic in &result.diagnostics {
        progress::emit(
            Level::Warn,
            format_args!(
                "[{}] {}: {}",
                diagnostic.code, diagnostic.path, diagnostic.message
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{OPTION_STYLE, write_attach_hint};

    #[test]
    fn highlights_the_attach_command_for_the_selected_provider() -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_attach_hint(&mut out, "demo", "remote")?;
        let command = format!(
            "Open a shell: {OPTION_STYLE}sshpod ssh demo --provider remote{OPTION_STYLE:#}\n"
        );
        assert_eq!(String::from_utf8(out)?, command);
        Ok(())
    }
}
