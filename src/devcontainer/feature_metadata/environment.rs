//! Session environment metadata from attributed standalone Features.
use std::{collections::BTreeMap, fmt};

use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{Document, FeatureMetadataError, document, feature_name};
use crate::devcontainer::image_metadata::{LABEL_LIMIT, valid_environment_name};

const CUSTOMIZATION: &str = "localFeatureRemoteEnv";

#[derive(Debug)]
pub(crate) enum EnvironmentError {
    Shape,
    Name,
    Value,
    ProviderVariable,
}

impl fmt::Display for EnvironmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Shape => "expected an object",
            Self::Name => "invalid environment name",
            Self::Value => "expected string or null values without NULs",
            Self::ProviderVariable => "provider environment variables are forbidden",
        })
    }
}

impl std::error::Error for EnvironmentError {}

#[derive(Clone, Default, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct RemoteEnvironment(BTreeMap<String, Option<String>>);

impl fmt::Debug for RemoteEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteEnvironment").finish_non_exhaustive()
    }
}

impl RemoteEnvironment {
    pub(super) fn parse(value: &Value) -> Result<Self, EnvironmentError> {
        let mut environment = BTreeMap::new();
        for (name, value) in value.as_object().ok_or(EnvironmentError::Shape)? {
            if !valid_environment_name(name) {
                return Err(EnvironmentError::Name);
            }
            let value = match value {
                Value::Null => None,
                Value::String(value) if !value.contains('\0') => {
                    if value.contains("${localEnv:") || value.contains("${env:") {
                        return Err(EnvironmentError::ProviderVariable);
                    }
                    Some(value.clone())
                }
                _ => return Err(EnvironmentError::Value),
            };
            environment.insert(name.clone(), value);
        }
        Ok(Self(environment))
    }
}

/// The upstream CLI preserves project customizations in the final anonymous
/// entry but omits remoteEnv from individual Feature manifests.
#[derive(Default)]
pub(crate) struct LocalEnvironments {
    entries: BTreeMap<String, RemoteEnvironment>,
    size: usize,
}

impl LocalEnvironments {
    pub(crate) fn insert(&mut self, id: &str, env: RemoteEnvironment) -> Result<()> {
        if !env.0.is_empty() {
            self.size += serde_json::to_vec(&(id, &env))?.len();
            ensure!(
                self.size <= LABEL_LIMIT,
                "local Feature remoteEnv exceeds 64 KiB"
            );
            self.entries.insert(id.to_owned(), env);
        }
        Ok(())
    }

    pub(crate) fn payload(&self) -> Result<Option<String>> {
        if self.entries.is_empty() {
            return Ok(None);
        }
        // Keep workspace and container substitutions intact through the build.
        let payload = serde_json::to_string(&self.entries)?.replace('$', r"\u0024");
        ensure!(
            payload.len() <= LABEL_LIMIT,
            "local Feature remoteEnv exceeds 64 KiB"
        );
        Ok(Some(payload))
    }
}

pub(crate) fn customizations(payload: &str) -> Value {
    serde_json::json!({"sshpod": {CUSTOMIZATION: payload}})
}

#[derive(Clone, Copy)]
pub(crate) enum LocalPayload<'a> {
    Build(Option<&'a str>),
    Recorded,
}

/// The caller verifies the exact base prefix and attributes the Feature ids
/// before recording the label, or authenticates the recorded digest on read.
pub(crate) fn read(
    label: &[u8],
    base_entries: usize,
    expected: LocalPayload<'_>,
) -> Result<BTreeMap<String, Option<String>>, FeatureMetadataError> {
    let entries = document::entries(label, Document::Label)?;
    read_entries(&entries, base_entries, expected)
}

pub(super) fn read_entries(
    entries: &[document::Entry],
    base_entries: usize,
    expected: LocalPayload<'_>,
) -> Result<BTreeMap<String, Option<String>>, FeatureMetadataError> {
    let features = entries
        .get(base_entries..)
        .ok_or(FeatureMetadataError::PrefixMismatch)?;
    let (features, payload) = match features.split_last() {
        Some((last, features)) if last.value.get("id").is_none() => (
            features,
            last.value
                .get("customizations")
                .and_then(|value| value.get("sshpod"))
                .and_then(|value| value.get(CUSTOMIZATION)),
        ),
        _ => (features, None),
    };
    if let LocalPayload::Build(expected) = expected {
        match (payload, expected) {
            (None, None) => {}
            (Some(Value::String(actual)), Some(expected)) if actual == expected => {}
            _ => return Err(FeatureMetadataError::LocalEnvironmentMismatch),
        }
    }
    let local = payload
        .map(|value| {
            let value = value
                .as_str()
                .ok_or(FeatureMetadataError::LocalEnvironmentMismatch)?;
            document::value(value.as_bytes(), Document::Label)?
                .as_object_mut()
                .map(std::mem::take)
                .ok_or(FeatureMetadataError::LocalEnvironmentMismatch)
        })
        .transpose()?
        .unwrap_or_default();
    merge(features, base_entries, local)
}

fn merge(
    features: &[document::Entry],
    base_entries: usize,
    mut local: Map<String, Value>,
) -> Result<BTreeMap<String, Option<String>>, FeatureMetadataError> {
    let mut merged = BTreeMap::new();
    for (offset, entry) in features.iter().enumerate() {
        let index = base_entries + offset;
        let id = entry
            .value
            .get("id")
            .and_then(Value::as_str)
            .ok_or(FeatureMetadataError::InvalidId { index })?;
        let carried = local.remove(id);
        let declared = entry.value.get("remoteEnv");
        if let (Some(carried), Some(declared)) = (&carried, declared)
            && carried != declared
        {
            return Err(FeatureMetadataError::LocalEnvironmentMismatch);
        }
        if let Some(value) = carried.as_ref().or(declared) {
            merged.extend(parse(value, id, Some(index))?.0);
        }
    }
    if !local.is_empty() {
        return Err(FeatureMetadataError::LocalEnvironmentMismatch);
    }
    Ok(merged)
}

pub(super) fn parse(
    value: &Value,
    id: &str,
    index: Option<usize>,
) -> Result<RemoteEnvironment, FeatureMetadataError> {
    RemoteEnvironment::parse(value).map_err(|error| FeatureMetadataError::RemoteEnvironment {
        feature: feature_name(id),
        index,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validation_rejects_invalid_values_and_redacts_input() -> Result<()> {
        for (value, expected) in [
            (json!(null), "expected an object"),
            (json!({"":null}), "invalid environment name"),
            (json!({"BAD=NAME":null}), "invalid environment name"),
            (json!({"BAD\nNAME":null}), "invalid environment name"),
            (json!({"NUL\0":null}), "invalid environment name"),
            (json!({"VAR":false}), "expected string or null"),
            (json!({"VAR":"hidden\0text"}), "expected string or null"),
            (
                json!({"VAR":"hidden=${env:CANARY}"}),
                "provider environment variables are forbidden",
            ),
            (
                json!({"SSHPOD":"hidden=${localEnv:CANARY}"}),
                "provider environment variables are forbidden",
            ),
        ] {
            let error = parse(&value, "./tool", None)
                .err()
                .ok_or_else(|| anyhow::anyhow!("accepted malformed Feature environment"))?;
            let cause = std::error::Error::source(&error)
                .ok_or_else(|| anyhow::anyhow!("missing Feature environment cause"))?;
            assert!(cause.to_string().contains(expected));
            assert!(!format!("{error:?}").contains("hidden"));
            assert!(!format!("{error:?}").contains("CANARY"));
        }
        let env = RemoteEnvironment::parse(&json!({
            "VAR":"hidden-${containerEnv:HOME}",
            "EMPTY":"",
            "REMOVE":null,
        }))?;
        assert!(!format!("{env:?}").contains("hidden"));
        Ok(())
    }

    #[test]
    fn local_payload_matches_staging_and_applies_at_install_position() -> Result<()> {
        use anyhow::Context;
        let env = json!({"VAR":"${containerEnv:HOME}", "CLEARED":null, "LOCAL_ONLY":"kept"});
        let mut staged = LocalEnvironments::default();
        staged.insert("./tool", RemoteEnvironment::parse(&env)?)?;
        let payload = staged.payload()?.context("no payload")?;
        assert!(!payload.contains('$'));
        let mut entries = json!([
            {"id":"base-only", "remoteEnv":{"INHERITED":"inert"}},
            {"id":"first", "remoteEnv":{"CLEARED":"first"}},
            {"id":"./tool"},
            {"id":"last", "remoteEnv":{"VAR":"last"}},
            {"customizations":customizations(&payload)}
        ]);
        let label = entries.to_string();
        let remote = read(label.as_bytes(), 1, LocalPayload::Build(Some(&payload)))?;
        assert_eq!(
            remote,
            BTreeMap::from([
                ("VAR".into(), Some("last".into())),
                ("CLEARED".into(), None),
                ("LOCAL_ONLY".into(), Some("kept".into())),
            ])
        );
        assert!(read(label.as_bytes(), 1, LocalPayload::Build(None)).is_err());
        assert!(read(label.as_bytes(), 1, LocalPayload::Build(Some("{}"))).is_err());
        *entries.pointer_mut("/2").context("local feature")? =
            json!({"id":"./tool","remoteEnv":{"VAR":"conflict"}});
        assert!(
            read(
                entries.to_string().as_bytes(),
                1,
                LocalPayload::Build(Some(&payload))
            )
            .is_err()
        );
        Ok(())
    }
}
