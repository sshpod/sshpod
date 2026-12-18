//! Build data for the default OpenSSH stdio launcher, independently of Podman.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

pub(super) fn stdio(
    session: &BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, Option<String>>> {
    let mut set_env = String::new();
    for (name, value) in crate::podman::assigned_environment(session) {
        ensure!(
            !name.is_empty() && !name.contains(['=', '\0', '\r', '\n']) && !value.contains('\0'),
            "remoteEnv contains a name or value that OpenSSH stdio cannot represent"
        );
        if !set_env.is_empty() {
            set_env.push(' ');
        }
        // sshd_config uses OpenSSH argv quoting, independently of the shell.
        set_env.push('"');
        for character in name.chars().chain(['=']).chain(value.chars()) {
            if matches!(character, '"' | '\\') {
                set_env.push('\\');
            }
            set_env.push(character);
        }
        set_env.push('"');
    }
    ensure!(
        set_env.len() <= 120 * 1024,
        "remoteEnv exceeds the 120 KiB OpenSSH stdio environment limit"
    );
    Ok(BTreeMap::from([(
        "SSHPOD_SSHD_SETENV".into(),
        Some(set_env),
    )]))
}
