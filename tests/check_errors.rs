//! Public callers of `check` downcast its configuration errors. This binary
//! holds a single test because `check` reads the process working directory.

use std::{fs, path::PathBuf, process::Command};

use anyhow::{Context, Result, ensure};
use sshpod::{
    cli::actions::check,
    devcontainer::{DevContainerError, ValidationErrors},
};

struct Checkout(PathBuf);

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn check_keeps_typed_configuration_errors() -> Result<()> {
    let out = Command::new("mktemp").arg("-d").output()?;
    ensure!(out.status.success(), "mktemp failed");
    let checkout = Checkout(PathBuf::from(String::from_utf8(out.stdout)?.trim()));
    std::env::set_current_dir(&checkout.0)?;
    let config = checkout.0.join(".devcontainer.json");

    fs::write(
        &config,
        "{\n  \"image\": \"alpine\",\n  \"remoteEnv\": {\"A\" \"B\"}\n}",
    )?;
    let error = check::execute(None)
        .err()
        .context("an unparsable configuration must fail")?;
    assert!(
        matches!(
            error.downcast_ref::<DevContainerError>(),
            Some(DevContainerError::Parse { .. })
        ),
        "{error:#}"
    );
    assert_eq!(error.chain().count(), 1, "{error:#}");

    fs::write(&config, r#"{"image":"alpine","forwardPorts":[70000]}"#)?;
    let error = check::execute(None)
        .err()
        .context("an invalid configuration must fail")?;
    let errors = error
        .downcast_ref::<ValidationErrors>()
        .with_context(|| format!("{error:#}"))?;
    assert_eq!(
        errors
            .issues
            .iter()
            .map(|issue| issue.path.as_str())
            .collect::<Vec<_>>(),
        ["/forwardPorts/0"]
    );
    Ok(())
}
