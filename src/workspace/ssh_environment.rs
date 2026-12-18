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
) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::stdio;

    fn session(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn an_empty_session_stages_nothing() {
        assert_eq!(stdio(&BTreeMap::new()).ok().as_deref(), Some(""));
    }

    #[test]
    fn values_are_quoted_for_sshd_and_launcher_inputs_come_first() {
        let payload = stdio(&session(&[
            ("HOME", Some("/home/dev")),
            ("PATH", None),
            ("QUOTED", Some(r#"a"b\c $(id) 'x'"#)),
            ("UNSET", None),
        ]));
        // HOME is restored, XDG_STATE_HOME untouched, PATH removed. Only the
        // two characters sshd's own quoting reads are escaped.
        assert_eq!(
            payload.ok().as_deref(),
            Some(concat!(
                "+/home/dev\n\n-\n",
                r#""HOME=/home/dev" "QUOTED=a\"b\\c $(id) 'x'" "#,
                "\n"
            ))
        );
    }

    #[test]
    fn names_and_values_sshd_cannot_hold_are_refused_without_their_value() {
        for (name, value) in [("BAD=NAME", "v"), ("", "v"), ("NUL", "fixture\0value")] {
            let error = stdio(&session(&[(name, Some(value))]))
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(
                error.contains("cannot represent remoteEnv variable"),
                "{error}"
            );
            assert!(!error.contains("fixture"), "{error}");
        }
    }

    #[test]
    fn the_payload_is_bounded() {
        let large = "x".repeat(121 * 1024);
        let error = stdio(&session(&[("LARGE", Some(&large))]))
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains("exceeds the 120 KiB"), "{error}");
        assert!(
            error.contains("LARGE") && !error.contains("xxxx"),
            "{error}"
        );
        let fits = "x".repeat(100 * 1024);
        assert!(stdio(&session(&[("LARGE", Some(&fits))])).is_ok());
    }
}
