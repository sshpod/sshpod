//! Strict provider persistence keeps approval policy outside transport.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::approval::{AllowList, deserialize_allow};
use crate::provider::{Provider, default_local_podman, default_ssh_podman};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "StoredProvider", into = "StoredProvider")]
pub(crate) struct ProviderConfig {
    pub(crate) transport: Provider,
    pub(crate) allow: AllowList,
    pub(crate) forward_agent: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum StoredProvider {
    Local {
        #[serde(
            default,
            rename = "forwardAgent",
            skip_serializing_if = "std::ops::Not::not"
        )]
        forward_agent: bool,
        #[serde(
            default = "default_local_podman",
            skip_serializing_if = "local_default"
        )]
        podman: PathBuf,
        #[serde(
            default,
            deserialize_with = "deserialize_allow",
            skip_serializing_if = "AllowList::is_empty"
        )]
        allow: AllowList,
    },
    Ssh {
        #[serde(
            default,
            rename = "forwardAgent",
            skip_serializing_if = "std::ops::Not::not"
        )]
        forward_agent: bool,
        host: String,
        #[serde(default = "default_ssh_podman", skip_serializing_if = "ssh_default")]
        podman: String,
        #[serde(default, rename = "sshArgs", skip_serializing_if = "Vec::is_empty")]
        ssh_args: Vec<String>,
        #[serde(
            default,
            deserialize_with = "deserialize_allow",
            skip_serializing_if = "AllowList::is_empty"
        )]
        allow: AllowList,
    },
}

fn local_default(value: &PathBuf) -> bool {
    value == &default_local_podman()
}

fn ssh_default(value: &str) -> bool {
    value == "podman"
}

impl From<StoredProvider> for ProviderConfig {
    fn from(value: StoredProvider) -> Self {
        match value {
            StoredProvider::Local {
                podman,
                allow,
                forward_agent,
            } => Self {
                forward_agent,
                transport: Provider::Local { podman },
                allow,
            },
            StoredProvider::Ssh {
                forward_agent,
                host,
                podman,
                ssh_args,
                allow,
            } => Self {
                forward_agent,
                transport: Provider::Ssh {
                    host,
                    podman,
                    ssh_args,
                },
                allow,
            },
        }
    }
}

impl From<ProviderConfig> for StoredProvider {
    fn from(value: ProviderConfig) -> Self {
        match value.transport {
            Provider::Local { podman } => Self::Local {
                forward_agent: value.forward_agent,
                podman,
                allow: value.allow,
            },
            Provider::Ssh {
                host,
                podman,
                ssh_args,
            } => Self::Ssh {
                forward_agent: value.forward_agent,
                host,
                podman,
                ssh_args,
                allow: value.allow,
            },
        }
    }
}
