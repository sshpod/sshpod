pub(crate) mod agent;
mod conversation;
pub(crate) use conversation::{Conversation, Deadline};
mod diagnostics;
mod directory;
mod environment;
mod executor;
pub(crate) mod facts;
mod git_ref;
mod git_url;
mod private_file;
pub(crate) mod probe;
mod session;
pub(crate) use session::exit as exit_session;

use std::{borrow::Cow, path::PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub(crate) use directory::DirectoryContext;
pub(crate) use environment::{BoundEnvironment, VariableError};
pub(crate) use executor::{
    Bounded, CommandOutput, Executor, ProviderUnavailable, WithheldOutput, shell_quote,
};
pub(crate) use git_ref::{is_commit_id, validate_git_ref};
pub(crate) use git_url::{git_repository_path, is_git_source, validate_network_git_source};
pub(crate) use private_file::PrivateFile;
mod effective_ssh;
pub(crate) use effective_ssh::EffectiveSsh;

/// A concrete place where sshpod invokes Podman.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Provider {
    Local {
        #[serde(
            default = "default_local_podman",
            skip_serializing_if = "is_default_local_podman"
        )]
        podman: PathBuf,
    },
    Ssh {
        host: String,
        #[serde(
            default = "default_ssh_podman",
            skip_serializing_if = "is_default_ssh_podman"
        )]
        podman: String,
        #[serde(default, rename = "sshArgs", skip_serializing_if = "Vec::is_empty")]
        ssh_args: Vec<String>,
    },
}

impl Provider {
    pub(crate) fn ssh_args(&self) -> &[String] {
        match self {
            Self::Local { .. } => &[],
            Self::Ssh { ssh_args, .. } => ssh_args,
        }
    }
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::Local { .. } => "local",
            Self::Ssh { .. } => "ssh",
        }
    }

    pub(crate) fn host(&self) -> Option<&str> {
        match self {
            Self::Local { .. } => None,
            Self::Ssh { host, .. } => Some(host),
        }
    }

    pub(crate) fn podman(&self) -> Cow<'_, str> {
        match self {
            Self::Local { podman } => podman.to_string_lossy(),
            Self::Ssh { podman, .. } => Cow::Borrowed(podman),
        }
    }

    pub(crate) fn validate(&self, name: &str) -> Result<()> {
        match self {
            Self::Local { podman } => ensure!(
                !podman.as_os_str().is_empty(),
                "local provider {name:?} requires a non-empty podman command"
            ),
            Self::Ssh {
                host,
                podman,
                ssh_args,
            } => {
                ensure!(
                    !host.trim().is_empty(),
                    "SSH provider {name:?} requires \"host\""
                );
                ensure!(
                    !host.starts_with('-')
                        && host.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric()
                                || matches!(byte, b'.' | b'_' | b'-' | b'@')
                        }),
                    "SSH host {host:?} contains unsupported characters"
                );
                ensure!(
                    !podman.trim().is_empty(),
                    "SSH provider {name:?} requires a non-empty podman command"
                );
                validate_ssh_args(ssh_args)?;
            }
        }
        Ok(())
    }
}

/// Only connection options may precede the destination. Positional arguments
/// would change the host or become part of the remote shell command.
fn validate_ssh_args(args: &[String]) -> Result<()> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if matches!(
            arg.as_str(),
            "-4" | "-6" | "-A" | "-a" | "-C" | "-q" | "-v" | "-vv" | "-vvv"
        ) {
            continue;
        }
        let (flag, attached) = arg
            .split_at_checked(2)
            .ok_or_else(|| anyhow::anyhow!("expected an SSH connection option"))?;
        ensure!(
            matches!(flag, "-F" | "-i" | "-J" | "-l" | "-o" | "-p"),
            "unsupported SSH argument; use an identity, jump host, port, or connection option"
        );
        let value = if attached.is_empty() {
            args.next()
                .map(String::as_str)
                .context("missing SSH option value")?
        } else {
            attached
        };
        ensure!(
            !value.trim().is_empty()
                && !value.starts_with('-')
                && !value.chars().any(char::is_control),
            "invalid SSH connection option value"
        );
        if flag == "-o" {
            let key = value.split(['=', ' ']).next().unwrap_or_default();
            ensure!(
                [
                    "AddressFamily",
                    "BatchMode",
                    "ConnectTimeout",
                    "ConnectionAttempts",
                    "IdentitiesOnly",
                    "IdentityFile",
                    "IdentityAgent",
                    "ControlPath",
                    "HostKeyAlias",
                    "ProxyJump",
                    "StrictHostKeyChecking",
                    "UserKnownHostsFile",
                    "ServerAliveInterval",
                    "ServerAliveCountMax",
                    "ForwardAgent",
                    "LogLevel",
                    "Port",
                    "User"
                ]
                .iter()
                .any(|allowed| key.eq_ignore_ascii_case(allowed)),
                "unsupported sshArgs -o option; configure advanced connection settings in your OpenSSH host alias"
            );
        }
    }
    Ok(())
}

pub(crate) fn default_local_podman() -> PathBuf {
    PathBuf::from("podman")
}

pub(crate) fn default_ssh_podman() -> String {
    "podman".to_owned()
}

fn is_default_local_podman(value: &PathBuf) -> bool {
    value == &default_local_podman()
}

fn is_default_ssh_podman(value: &str) -> bool {
    value == "podman"
}

pub(crate) fn validate_name(name: &str, kind: &str) -> Result<()> {
    ensure!(
        (1..=48).contains(&name.len())
            && name
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && name.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'_' | b'-')),
        "{kind} name {name:?} must be 1-48 lowercase letters, digits, dots, underscores, or hyphens and start with a letter or digit"
    );
    Ok(())
}
