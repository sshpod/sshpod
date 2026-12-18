//! Build data for the default OpenSSH stdio launcher, independently of Podman.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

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
    for (name, value) in crate::podman::assigned_environment(session) {
        ensure!(
            !name.is_empty() && !name.contains(['=', '\0', '\r', '\n']) && !value.contains('\0'),
            "remoteEnv contains a name or value that OpenSSH stdio cannot represent"
        );
        ensure!(
            !value.contains('\n'),
            "OpenSSH stdio cannot deliver a multiline remoteEnv value privately; use --sshpod-agent with non-sensitive values, or use a workspace secret file for sensitive data"
        );
    }
    let mut payload = String::new();
    // Restore the pre-authentication launcher's prior inputs without exposing
    // them in argv or interpreting them as shell code.
    for name in ["HOME", "XDG_STATE_HOME", "PATH"] {
        match session.get(name) {
            Some(Some(value)) => {
                payload.push('+');
                payload.push_str(value);
            }
            Some(None) => payload.push('-'),
            None => (),
        }
        payload.push('\n');
    }
    for (name, value) in crate::podman::assigned_environment(session) {
        // sshd_config uses OpenSSH argv quoting, independently of the shell.
        payload.push('"');
        for character in name.chars().chain(['=']).chain(value.chars()) {
            if matches!(character, '"' | '\\') {
                payload.push('\\');
            }
            payload.push(character);
        }
        payload.push_str("\" ");
    }
    payload.push('\n');
    ensure!(
        payload.len() <= 120 * 1024,
        "remoteEnv exceeds the 120 KiB OpenSSH stdio environment limit"
    );
    Ok(payload)
}
