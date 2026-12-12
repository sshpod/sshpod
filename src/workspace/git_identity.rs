//! Fill only the identity fields missing when the final session enters its workspace.
mod client;
pub(crate) use client::ClientConfigPaths;

use std::{collections::BTreeMap, fmt, os::unix::process::ExitStatusExt};

use crate::{
    podman,
    provider::{Executor, WithheldOutput},
};
use anyhow::{Context, Result};

type Environment = BTreeMap<String, Option<String>>;

pub(crate) struct ClientIdentity {
    name: Option<String>,
    email: Option<String>,
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClientIdentity(<redacted>)")
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeError {
    MissingGit,
    Unsupported,
    Read,
    ReadWithStack,
    Collision,
    Frame,
    Timeout,
    Disconnected,
    Execution,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            Self::MissingGit => "git is missing; install git",
            Self::Unsupported => "git does not support environment configuration; update git",
            Self::Read => {
                "cannot read container Git configuration; repair its contents or permissions"
            }
            Self::ReadWithStack => {
                "cannot read container Git configuration; check its contents, permissions, and existing Git configuration environment stack"
            }
            Self::Collision => {
                "Git configuration environment conflicts with injection; set user.name and user.email in the container instead"
            }
            Self::Frame => "invalid probe output; check the container and provider",
            Self::Timeout => "probe timed out; check the container and provider",
            Self::Disconnected => "provider disconnected; reconnect",
            Self::Execution => {
                "could not execute the probe; check the container shell, procfs, setsid, timeout, and provider"
            }
        };
        write!(f, "{reason} or omit --git-identity")
    }
}

impl std::error::Error for ProbeError {}

struct Observation {
    name_present: bool,
    email_present: bool,
    stack: bool,
}

impl Observation {
    fn from_capture(output: WithheldOutput) -> Result<Self, ProbeError> {
        match output {
            WithheldOutput::Completed(status, bytes) if status.success() => Self::parse(&bytes),
            WithheldOutput::Completed(status, _)
                if matches!(status.code(), Some(124 | 137)) || status.signal() == Some(9) =>
            {
                Err(ProbeError::Timeout)
            }
            WithheldOutput::Completed(..) => Err(ProbeError::Execution),
            WithheldOutput::Disconnected => Err(ProbeError::Disconnected),
            WithheldOutput::TimedOut => Err(ProbeError::Timeout),
            WithheldOutput::Exceeded => Err(ProbeError::Frame),
        }
    }

    fn parse(bytes: &[u8]) -> Result<Self, ProbeError> {
        let frame = bytes
            .strip_prefix(b"SSHPOD_GIT_BEGIN\n")
            .and_then(|s| s.strip_suffix(b"\nSSHPOD_GIT_END\n"))
            .ok_or(ProbeError::Frame)?;
        if frame == b"missing" {
            return Err(ProbeError::MissingGit);
        }
        let mut lines = frame.split(|&b| b == b'\n');
        // COUNT, any KEY, any VALUE, PARAMETERS, and GIT_CONFIG respectively.
        // The last redirects only git config. The probe unsets it for its reads.
        let flags = lines.next().ok_or(ProbeError::Frame)?;
        if flags.len() != 5 || !flags.iter().all(|flag| matches!(flag, b'0' | b'1')) {
            return Err(ProbeError::Frame);
        }
        let stack = flags.iter().take(4).any(|&flag| flag == b'1');
        let (name_present, email_present) = match lines.next() {
            Some(b"00") => (false, false),
            Some(b"10") => (true, false),
            Some(b"01") => (false, true),
            Some(b"11") => (true, true),
            Some(b"read-error") if stack => return Err(ProbeError::ReadWithStack),
            Some(b"inaccessible" | b"read-error") => return Err(ProbeError::Read),
            _ => return Err(ProbeError::Frame),
        };
        match (lines.next(), lines.next()) {
            (Some(b"supported"), None) => Ok(Self {
                name_present,
                email_present,
                stack,
            }),
            (Some(b"unsupported"), None) => Err(ProbeError::Unsupported),
            _ => Err(ProbeError::Frame),
        }
    }
}

fn config_stack(name: &str) -> bool {
    matches!(name, "GIT_CONFIG_COUNT" | "GIT_CONFIG_PARAMETERS")
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

fn overlay(
    client: &ClientIdentity,
    observed: &Observation,
    reserved: bool,
) -> Result<Environment, ProbeError> {
    let mut result = Environment::new();
    let mut count = 0;
    for (key, value, present) in [
        ("user.name", &client.name, observed.name_present),
        ("user.email", &client.email, observed.email_present),
    ] {
        if let Some(value) = value.as_ref().filter(|_| !present) {
            if observed.stack || reserved {
                return Err(ProbeError::Collision);
            }
            result.insert(format!("GIT_CONFIG_KEY_{count}"), Some(key.into()));
            result.insert(format!("GIT_CONFIG_VALUE_{count}"), Some(value.clone()));
            count += 1;
        }
    }
    if count > 0 {
        result.insert("GIT_CONFIG_COUNT".into(), Some(count.to_string()));
    }
    Ok(result)
}

impl ClientIdentity {
    pub(super) fn apply(
        &self,
        executor: &Executor,
        workspace: &str,
        container: &str,
        folder: &str,
        user: Option<&str>,
        environment: &mut Environment,
    ) -> Result<()> {
        // Inspect removals before env -u makes them invisible in the container.
        let reserved = environment.keys().any(|key| config_stack(key));
        // Even explicitly supplied or image-level sockets stay out of the probe.
        let socket = environment.insert("SSH_AUTH_SOCK".into(), None);
        let capture = podman::git_identity_probe(executor, container, folder, user, environment);
        if let Some(socket) = socket {
            environment.insert("SSH_AUTH_SOCK".into(), socket);
        } else {
            environment.remove("SSH_AUTH_SOCK");
        }
        let result = self.overlay_from_capture(capture, reserved);
        environment.extend(result.with_context(|| {
            format!(
                "Git identity probe for workspace {workspace:?} on provider {:?}",
                executor.provider_name()
            )
        })?);
        Ok(())
    }

    fn overlay_from_capture(
        &self,
        capture: Result<WithheldOutput>,
        reserved: bool,
    ) -> Result<Environment> {
        let observation = Observation::from_capture(capture.context(ProbeError::Execution)?)?;
        Ok(overlay(self, &observation, reserved)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_identity_private_file_error_keeps_its_os_cause() -> anyhow::Result<()> {
        use std::io::{Error, ErrorKind};
        let client = ClientIdentity {
            name: Some("private sentinel".into()),
            email: None,
        };
        let failure = Err(Error::from(ErrorKind::PermissionDenied))
            .context("cannot create a private environment file");
        let error = client
            .overlay_from_capture(failure, false)
            .err()
            .context("failed capture produced an overlay")?;
        assert_eq!(
            error.root_cause().downcast_ref::<Error>().map(Error::kind),
            Some(ErrorKind::PermissionDenied)
        );
        assert!(!format!("{error:#}").contains("private sentinel"));
        Ok(())
    }

    #[test]
    fn git_identity_rejects_diagnostics_and_incomplete_or_ambiguous_frames() {
        for (body, error) in [
            ("00000\nread-error\nsupported", ProbeError::Read),
            ("01000\nread-error\nsupported", ProbeError::ReadWithStack),
            ("01000\ninaccessible\nsupported", ProbeError::Read),
            ("00000\n10", ProbeError::Frame),
            ("00001\n01\nsupported\nsupported", ProbeError::Frame),
            ("00002\n01\nsupported", ProbeError::Frame),
            ("00000\n20\nsupported", ProbeError::Frame),
        ] {
            let bytes = format!("SSHPOD_GIT_BEGIN\n{body}\nSSHPOD_GIT_END\n");
            assert_eq!(Observation::parse(bytes.as_bytes()).err(), Some(error));
        }
    }

    #[test]
    fn git_identity_renders_contiguous_pairs_and_respects_reserved_names() -> anyhow::Result<()> {
        let client = ClientIdentity {
            name: Some("N".into()),
            email: Some("E".into()),
        };
        let expected = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|&(k, v)| (k.to_owned(), Some(v.to_owned())))
                .collect::<Environment>()
        };
        for (name_present, email_present, entries) in [
            (true, true, &[][..]),
            (
                true,
                false,
                &[
                    ("GIT_CONFIG_COUNT", "1"),
                    ("GIT_CONFIG_KEY_0", "user.email"),
                    ("GIT_CONFIG_VALUE_0", "E"),
                ],
            ),
            (
                false,
                true,
                &[
                    ("GIT_CONFIG_COUNT", "1"),
                    ("GIT_CONFIG_KEY_0", "user.name"),
                    ("GIT_CONFIG_VALUE_0", "N"),
                ],
            ),
            (
                false,
                false,
                &[
                    ("GIT_CONFIG_COUNT", "2"),
                    ("GIT_CONFIG_KEY_0", "user.name"),
                    ("GIT_CONFIG_VALUE_0", "N"),
                    ("GIT_CONFIG_KEY_1", "user.email"),
                    ("GIT_CONFIG_VALUE_1", "E"),
                ],
            ),
        ] {
            let observation = Observation {
                name_present,
                email_present,
                stack: false,
            };
            assert_eq!(overlay(&client, &observation, false)?, expected(entries));
            assert_eq!(
                overlay(&client, &observation, true).is_err(),
                !entries.is_empty()
            );
        }
        assert_eq!(format!("{client:?}"), "ClientIdentity(<redacted>)");
        Ok(())
    }
}
