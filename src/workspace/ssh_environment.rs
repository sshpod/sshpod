//! Build data for the default OpenSSH stdio launcher, independently of Podman.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use crate::{
    devcontainer::{Diagnostic, Variables},
    diagnostics::bounded_quote,
    progress::{self, Level},
};

const MULTILINE: &str = "OpenSSH stdio skips remoteEnv values with a line break";

fn multiline(value: &str) -> bool {
    value.contains(['\n', '\r'])
}

pub(super) fn multiline_diagnostics<'a>(
    environment: &'a BTreeMap<String, Option<String>>,
    variables: &'a Variables<'a>,
    host_env: impl Fn(&str) -> Result<Option<String>> + 'a,
) -> impl Iterator<Item = Diagnostic> + 'a {
    environment.iter().filter_map(move |(name, value)| {
        let value = value.as_deref()?;
        let multiline = multiline(value)
            || variables
                .substitute(value, &host_env, Some(&[]))
                .is_ok_and(|value| multiline(&value));
        multiline.then(|| {
            Diagnostic::warning(
                format!("remoteEnv.{}", bounded_quote(name)),
                "openssh-stdio-multiline",
                MULTILINE,
            )
        })
    })
}

#[derive(Clone, Copy)]
pub(super) enum Launch {
    Session,
    Verify,
}

pub(super) fn run(
    target: &super::user_env::ProbeTarget<'_>,
    folder: &str,
    session: &BTreeMap<String, Option<String>>,
    command: &[String],
    launch: Launch,
) -> Result<()> {
    if matches!(launch, Launch::Verify) {
        return crate::podman::session(
            target.executor,
            target.container,
            folder,
            target.user,
            &BTreeMap::new(),
            command,
            crate::podman::SessionIo::Binary,
        );
    }
    let payload = stdio(session)?;
    crate::podman::session_with_ssh_environment(
        target.executor,
        target.container,
        folder,
        target.user,
        command,
        payload.as_bytes(),
    )
}

fn stdio(session: &BTreeMap<String, Option<String>>) -> Result<String> {
    if session.is_empty() {
        return Ok(String::new());
    }
    let mut payload = String::new();
    // Restore the pre-authentication launcher's prior inputs without exposing
    // them in argv or interpreting them as shell code.
    for name in ["HOME", "XDG_STATE_HOME", "PATH"] {
        match session.get(name) {
            Some(Some(value)) if !multiline(value) => {
                payload.push('+');
                payload.push_str(value);
            }
            Some(None) => payload.push('-'),
            Some(Some(_)) | None => (),
        }
        payload.push('\n');
    }
    for (name, value) in crate::podman::assigned_environment(session) {
        ensure!(
            !name.is_empty() && !name.contains(['=', '\0', '\r', '\n']) && !value.contains('\0'),
            "OpenSSH stdio cannot represent remoteEnv variable {} (invalid name or NUL)",
            bounded_quote(name)
        );
        if multiline(value) {
            progress::emit(
                Level::Warn,
                format_args!("{MULTILINE}: {}", bounded_quote(name)),
            );
            continue;
        }
        // sshd_config uses OpenSSH argv quoting, independently of the shell.
        payload.push('"');
        for character in name.chars().chain(['=']).chain(value.chars()) {
            if matches!(character, '"' | '\\') {
                payload.push('\\');
            }
            payload.push(character);
        }
        payload.push_str("\" ");
        ensure!(
            payload.len() < 120 * 1024,
            "remoteEnv exceeds the 120 KiB OpenSSH stdio environment limit at {}",
            bounded_quote(name)
        );
    }
    payload.push('\n');
    Ok(payload)
}
