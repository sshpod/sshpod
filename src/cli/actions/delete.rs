//! Remove a managed workspace container and forget its provider binding.

use std::io::{self, Write};

use anyhow::{Context, Result};

use crate::{config::Store, progress, workspace};

/// Delete a configured workspace target.
///
/// # Errors
///
/// Returns an error if the target cannot be inspected, removed, or forgotten.
pub fn execute(name: &str, provider: Option<&str>) -> Result<()> {
    let store = Store::discover()?;
    let selected = progress::timed("Deleting", name, || {
        workspace::delete(&store, name, provider)
    })?;
    super::ssh_config::cleanup_managed(&store, name, &selected);
    print_result(format_args!(
        "Deleted workspace {name:?} on provider {selected:?}"
    ))
}

/// Delete a target and request removal of its exclusively owned checkout.
///
/// # Errors
///
/// Returns an error when consent, provider verification, deletion or saving fails.
pub fn purge(name: &str, provider: Option<&str>, force: bool) -> Result<()> {
    let store = Store::discover()?;
    let (report, selected) = progress::timed("Deleting", name, || {
        workspace::delete_with_purge(&store, name, provider, force, confirm)
    })?;
    if let Some(selected) = selected {
        super::ssh_config::cleanup_managed(&store, name, &selected);
    }
    print_result(report)
}

// The binding change is already committed. Let the CLI report the write
// failure on stderr together with the result that stdout could not deliver.
fn print_result(report: impl std::fmt::Display) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{report}")
        .and_then(|()| out.flush())
        .with_context(|| format!(
            "Delete completed, but could not print the report:\n{report}\nDo not retry without --provider: another target could be selected."
        ))
}

const CONSENT: &str = "Checkout may contain unpublished or uncommitted work; save it, confirm interactively, or use --purge --force.";

fn confirm(workspace: &str, provider: &str, checkout: &str) -> Result<()> {
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context(CONSENT)?;
    writeln!(
        tty,
        "{CONSENT}\nIrreversibly delete checkout {checkout:?} for workspace {workspace:?} on provider {provider:?}? Type yes to confirm."
    )?;
    tty.flush()?;
    affirmative(tty)
}

fn affirmative(input: impl io::Read) -> Result<()> {
    use std::io::BufRead;
    let mut answer = String::new();
    io::BufReader::new(input.take(16)).read_line(&mut answer)?;
    anyhow::ensure!(answer == "yes\n" || answer == "yes\r\n", "{CONSENT}");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn confirmation_requires_an_explicit_complete_answer() {
        for answer in ["", "\n", "no\n", "yes", "y\n"] {
            assert!(super::affirmative(answer.as_bytes()).is_err());
        }
        assert!(super::affirmative("yes\n".as_bytes()).is_ok());
    }
}
