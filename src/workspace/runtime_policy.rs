//! Runtime authorization, independent of parsing and container identity.

use std::{error::Error, fmt, path::PathBuf};

use anyhow::{Context, Result};

use crate::{
    config::{AllowList, AllowSetting, Config, Store},
    devcontainer::{
        NetworkMode, RuntimeOptions, RuntimeOptionsTemplate, SecurityOption,
        capability::GrantableCapability,
    },
};

/// Typed requests are separate from grants and fingerprinted runtime options.
/// Runtime support maps its normalized values into this boundary.
#[derive(Default)]
pub(super) struct RuntimeRequest {
    pub(super) settings: AllowList,
    pub(super) privileged: bool,
}

impl From<&RuntimeOptions> for RuntimeRequest {
    fn from(options: &RuntimeOptions) -> Self {
        let mut request = Self::from_options(
            options.security_options(),
            options.cap_add(),
            options.network_mode(),
        );
        if !options.raw_run_args().is_empty() {
            request.settings.insert(AllowSetting::RawRunArgs);
        }
        request
    }
}

impl From<&RuntimeOptionsTemplate> for RuntimeRequest {
    fn from(template: &RuntimeOptionsTemplate) -> Self {
        let mut request = Self::from_options(
            template.security_options(),
            template.cap_add(),
            template.network_mode(),
        );
        if !template.raw_run_args().is_empty() {
            request.settings.insert(AllowSetting::RawRunArgs);
        }
        request
    }
}

impl RuntimeRequest {
    fn from_options(
        options: &[SecurityOption],
        capabilities: &[GrantableCapability],
        network: Option<NetworkMode>,
    ) -> Self {
        Self {
            settings: options
                .iter()
                .filter_map(|option| match option {
                    SecurityOption::LabelDisable => Some(AllowSetting::SelinuxLabelDisable),
                    SecurityOption::SeccompUnconfined => Some(AllowSetting::SeccompUnconfined),
                    SecurityOption::ApparmorUnconfined => Some(AllowSetting::ApparmorUnconfined),
                    SecurityOption::NoNewPrivileges => None,
                })
                .chain(capabilities.iter().copied().map(AllowSetting::CapAdd))
                .chain(network.map(|NetworkMode::Host| AllowSetting::HostNetwork))
                .collect(),
            privileged: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ApprovalCommand {
    Create,
    Attach,
    Pull,
}

#[derive(Debug)]
pub(super) enum ApprovalError {
    Forbidden(&'static str),
    Missing {
        provider: String,
        config_path: PathBuf,
        command: ApprovalCommand,
        settings: AllowList,
    },
}

impl fmt::Display for ApprovalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden(setting) => write!(
                f,
                "runtime setting {setting:?} is always rejected; approval cannot enable it."
            ),
            Self::Missing {
                provider,
                config_path,
                command,
                settings,
            } => {
                writeln!(
                    f,
                    "elevated runtime settings are not approved for provider {provider:?}:"
                )?;
                for (index, setting) in settings.iter().enumerate() {
                    if index > 0 {
                        writeln!(f)?;
                    }
                    if matches!(command, ApprovalCommand::Pull) {
                        write!(
                            f,
                            "  {setting}: add \"{setting}\" to providers.{provider}.allow in {}; sshpod pull requires a provider grant.",
                            config_path.display()
                        )?;
                        continue;
                    }
                    let instruction = match command {
                        ApprovalCommand::Create | ApprovalCommand::Pull => "use",
                        ApprovalCommand::Attach => "rerun with sshpod up ...",
                    };
                    write!(
                        f,
                        "  {setting}: {instruction} --allow {setting} --provider {provider}, or add \"{setting}\" to providers.{provider}.allow in {}.",
                        config_path.display()
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl Error for ApprovalError {}

pub(super) fn classify(request: &RuntimeRequest) -> Result<AllowList, ApprovalError> {
    if request.privileged {
        return Err(ApprovalError::Forbidden("privileged"));
    }
    Ok(request.settings.clone())
}

/// An immutable snapshot of client grants made before source preparation.
pub(super) struct RuntimeApproval {
    provider: String,
    config_path: PathBuf,
    grants: AllowList,
    command: ApprovalCommand,
}

impl RuntimeApproval {
    pub(super) fn for_provider(
        config: &Config,
        store: &Store,
        provider: &str,
        temporary: &AllowList,
        command: ApprovalCommand,
    ) -> Result<Self> {
        let configured = config
            .provider_allow(provider)
            .context("selected provider disappeared")?;
        Ok(Self {
            provider: provider.to_owned(),
            config_path: store.path().to_owned(),
            grants: configured.union(temporary).copied().collect(),
            command,
        })
    }

    pub(super) fn check(&self, request: &RuntimeRequest) -> Result<AllowList, ApprovalError> {
        let required = classify(request)?;
        let missing: AllowList = required.difference(&self.grants).copied().collect();
        if missing.is_empty() {
            return Ok(required);
        }
        Err(ApprovalError::Missing {
            provider: self.provider.clone(),
            config_path: self.config_path.clone(),
            command: self.command,
            settings: missing,
        })
    }
}

#[cfg(test)]
mod tests;
