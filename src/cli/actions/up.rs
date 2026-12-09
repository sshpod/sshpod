//! Start or resume workspace setup and show how to open a shell.

use std::{
    env,
    io::{self, IsTerminal, Write},
};

use anstream::AutoStream;
use anyhow::{Context, Result};

use crate::{
    cli::commands::OPTION_STYLE,
    config::Store,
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

/// Start a workspace, optionally selecting the initial SSH checkout ref.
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
    let result = progress::timed("Starting", workspace_name, || {
        let store = Store::discover()?;
        let current_directory =
            env::current_dir().context("failed to read the current directory")?;
        workspace::up(
            &store,
            workspace_name,
            provider,
            devcontainer,
            repo,
            git_ref,
            &current_directory,
        )
    })?;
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
