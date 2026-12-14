use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    ENTRY_LIMIT, ImageMetadata, ImageMetadataError, LABEL_LIMIT, valid_environment_name, valid_user,
};
use crate::devcontainer::{
    UserEnvProbe,
    feature_metadata::environment::{self, LocalPayload},
};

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
                    if !valid_environment_name(name) {
                        return Err(invalid("containerEnv"));
                    }
                    self.container.insert(name.clone(), value.to_owned());
                }
            }
            "remoteEnv" => {
                let values = value.as_object().ok_or_else(|| invalid("remoteEnv"))?;
                for (name, value) in values {
                    if !valid_environment_name(name) {
                        return Err(invalid("remoteEnv"));
                    }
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
        let bytes = serde_json::to_vec(&(
            &self.user,
            &self.container,
            &self.remote,
            self.probe.map(UserEnvProbe::as_str),
        ))?;
        label_digest(&bytes)
    }

    pub(super) fn record(
        &self,
        entries: usize,
        feature_digest: Option<&str>,
    ) -> Result<Option<DefaultsRecord>> {
        if feature_digest.is_none() && self.properties().is_empty() {
            return Ok(None);
        }
        Ok(Some(DefaultsRecord {
            entries,
            digest: self.digest()?,
            user: self.user.clone(),
            feature_digest: feature_digest.map(str::to_owned),
        }))
    }
}

pub(super) fn label_digest(label: &[u8]) -> Result<String> {
    use std::fmt::Write;
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(label) {
        write!(&mut digest, "{byte:02x}")?;
    }
    Ok(digest)
}

/// Binds defaults to the inherited base prefix and, when Features supply
/// remoteEnv, to the full verified label. The record contains no values.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DefaultsRecord {
    entries: usize,
    digest: String,
    pub(crate) user: Option<String>,
    feature_digest: Option<String>,
}

impl DefaultsRecord {
    pub(crate) fn encode(&self, fingerprint: &str, remote_user: Option<&str>) -> String {
        let version = if self.has_feature_environment() {
            "v3"
        } else {
            "v2"
        };
        let mut record = format!(
            "{version}:{fingerprint}:{}/{}/{}/{}",
            self.entries,
            self.digest,
            self.user.as_deref().unwrap_or_default(),
            remote_user.unwrap_or_default()
        );
        if let Some(digest) = &self.feature_digest {
            record.push('/');
            record.push_str(digest);
        }
        record
    }

    pub(crate) const fn has_feature_environment(&self) -> bool {
        self.feature_digest.is_some()
    }

    pub(crate) fn read(&self, label: &[u8]) -> Result<ImageDefaults> {
        ensure!(label.len() <= LABEL_LIMIT, ImageMetadataError::TooLarge);
        if let Some(digest) = &self.feature_digest {
            ensure!(
                label_digest(label)? == *digest,
                "container Feature environment metadata changed since creation"
            );
        }
        let mut metadata = ImageMetadata::parse_prefix(Some(label), Some(self.entries))?;
        ensure!(
            metadata.defaults.digest()? == self.digest && metadata.defaults.user == self.user,
            "container image metadata defaults changed since creation"
        );
        if self.has_feature_environment() {
            metadata.defaults.remote.extend(environment::read(
                label,
                self.entries,
                LocalPayload::Recorded,
            )?);
        }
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
    let (version, record) = label.split_once(':')?;
    let mut fields = record
        .strip_prefix(fingerprint)?
        .strip_prefix(':')?
        .split('/');
    let entries = fields.next()?.parse().ok()?;
    let digest = fields.next()?;
    let user = fields.next()?;
    let remote = fields.next()?;
    let feature_digest = match version {
        "v2" if entries > 0 => None,
        "v3" => Some(fields.next()?.to_owned()),
        _ => return None,
    };
    let valid_digest =
        |digest: &str| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
    if entries > ENTRY_LIMIT
        || fields.next().is_some()
        || !valid_digest(digest)
        || feature_digest
            .as_deref()
            .is_some_and(|digest| !valid_digest(digest))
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
            feature_digest,
        },
        remote,
    ))
}
