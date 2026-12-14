use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{ENTRY_LIMIT, ImageMetadata, ImageMetadataError, valid_user};
use crate::devcontainer::UserEnvProbe;

#[derive(Default)]
pub(crate) struct ImageDefaults {
    pub(crate) user: Option<String>,
    pub(crate) container: BTreeMap<String, String>,
    pub(crate) remote: BTreeMap<String, Option<String>>,
    pub(crate) probe: Option<UserEnvProbe>,
}

impl ImageDefaults {
    pub(super) fn apply(
        &mut self,
        index: usize,
        key: &str,
        value: &Value,
    ) -> Result<bool, ImageMetadataError> {
        let invalid = |property| ImageMetadataError::InvalidProperty { index, property };
        match key {
            "containerUser" => {
                self.user = Some(
                    value
                        .as_str()
                        .filter(|user| valid_user(user))
                        .ok_or_else(|| invalid("containerUser"))?
                        .to_owned(),
                );
            }
            "containerEnv" => {
                let values = value.as_object().ok_or_else(|| invalid("containerEnv"))?;
                for (name, value) in values {
                    let value = value
                        .as_str()
                        .filter(|value| !value.contains('\0'))
                        .ok_or_else(|| invalid("containerEnv"))?;
                    check_name(name).map_err(|()| invalid("containerEnv"))?;
                    self.container.insert(name.clone(), value.to_owned());
                }
            }
            "remoteEnv" => {
                let values = value.as_object().ok_or_else(|| invalid("remoteEnv"))?;
                for (name, value) in values {
                    check_name(name).map_err(|()| invalid("remoteEnv"))?;
                    let value = match value {
                        Value::Null => None,
                        Value::String(value) if !value.contains('\0') => Some(value.clone()),
                        _ => return Err(invalid("remoteEnv")),
                    };
                    self.remote.insert(name.clone(), value);
                }
            }
            "userEnvProbe" => {
                self.probe = Some(
                    serde_json::from_value(value.clone()).map_err(|_| invalid("userEnvProbe"))?,
                );
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn properties(&self) -> Vec<&'static str> {
        [
            (self.user.is_some(), "containerUser"),
            (!self.container.is_empty(), "containerEnv"),
            (!self.remote.is_empty(), "remoteEnv"),
            (self.probe.is_some(), "userEnvProbe"),
        ]
        .into_iter()
        .filter_map(|(applies, property)| applies.then_some(property))
        .collect()
    }

    fn digest(&self) -> Result<String> {
        use std::fmt::Write;
        let bytes = serde_json::to_vec(&(
            &self.user,
            &self.container,
            &self.remote,
            self.probe.map(UserEnvProbe::as_str),
        ))?;
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(&mut digest, "{byte:02x}")?;
        }
        Ok(digest)
    }

    pub(super) fn record(&self, entries: usize) -> Result<Option<DefaultsRecord>> {
        if self.properties().is_empty() {
            return Ok(None);
        }
        Ok(Some(DefaultsRecord {
            entries,
            digest: self.digest()?,
            user: self.user.clone(),
        }))
    }
}

fn check_name(name: &str) -> Result<(), ()> {
    if name.is_empty() || name.contains(['=', '\0', '\n', '\r']) {
        return Err(());
    }
    Ok(())
}

/// The digest binds the defaults to the base prefix inherited by the
/// container. No environment values are copied into sshpod's record.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DefaultsRecord {
    entries: usize,
    digest: String,
    pub(crate) user: Option<String>,
}

impl DefaultsRecord {
    pub(crate) fn encode(&self, fingerprint: &str, remote_user: Option<&str>) -> String {
        format!(
            "v2:{fingerprint}:{}/{}/{}/{}",
            self.entries,
            self.digest,
            self.user.as_deref().unwrap_or_default(),
            remote_user.unwrap_or_default()
        )
    }

    pub(crate) fn read(&self, label: &[u8]) -> Result<ImageDefaults> {
        let metadata = ImageMetadata::parse_prefix(Some(label), Some(self.entries))?;
        ensure!(
            metadata.defaults.digest()? == self.digest && metadata.defaults.user == self.user,
            "container image metadata defaults changed since creation"
        );
        Ok(metadata.defaults)
    }
}

pub(crate) fn recorded_defaults<'a>(
    label: &'a str,
    fingerprint: &str,
) -> Option<(DefaultsRecord, &'a str)> {
    if label.len() > 1024 || fingerprint.is_empty() {
        return None;
    }
    let mut fields = label
        .strip_prefix("v2:")?
        .strip_prefix(fingerprint)?
        .strip_prefix(':')?
        .split('/');
    let entries = fields.next()?.parse().ok()?;
    let digest = fields.next()?;
    let user = fields.next()?;
    let remote = fields.next()?;
    if !(1..=ENTRY_LIMIT).contains(&entries)
        || fields.next().is_some()
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || (!user.is_empty() && !valid_user(user))
        || (!remote.is_empty() && !valid_user(remote))
    {
        return None;
    }
    Some((
        DefaultsRecord {
            entries,
            digest: digest.to_owned(),
            user: (!user.is_empty()).then(|| user.to_owned()),
        },
        remote,
    ))
}
