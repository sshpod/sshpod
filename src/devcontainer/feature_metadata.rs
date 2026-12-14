//! Attribute and validate the runtime settings that Dev Container Features
//! contribute, without executing anything.
//!
//! The Feature builder writes the built image's `devcontainer.metadata` label
//! as the base image's own entries, one entry per installed Feature in
//! installation order, and an optional final configuration entry without an
//! `id`. Only the Feature entries are attributed. The base entries stay
//! inert, must be reproduced exactly, and any other deviation from this
//! layout fails closed.
//!
//! The builder copies only some manifest properties into a Feature's label
//! entry, so a local Feature's manifest is validated before the build with
//! the same classification. An OCI Feature's dropped properties are not
//! applied.

mod document;
pub(crate) mod environment;
mod error;

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub(crate) use self::error::FeatureMetadataError;
use super::{
    capability::GrantableCapability,
    error::{RuntimeErrorKind, RuntimeOptionError},
    image_metadata::{ENTRY_LIMIT, LABEL_LIMIT, display_name},
    runtime_options::{
        RuntimeOptions, SecurityOption, property_capability, property_security_option,
    },
};

/// A local manifest also declares options, so it may exceed a label.
pub(crate) const MANIFEST_LIMIT: usize = 1024 * 1024;

/// The longest container record [`FeatureRuntime::recorded`] reads; every
/// grantable setting fits. Container inspection applies the same bound.
const RECORD_LIMIT: usize = 2048;

/// Escaped characters of a Feature id shown before it is abbreviated.
const NAME_LIMIT: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Document {
    Label,
    BaseLabel,
    Manifest,
}

impl std::fmt::Display for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Label => "Feature image devcontainer.metadata",
            Self::BaseLabel => "base image devcontainer.metadata",
            Self::Manifest => "devcontainer-feature.json",
        })
    }
}

/// How sshpod treats a Feature metadata property, in a manifest read before
/// the build and in a label entry read after it.
enum Property {
    Ignored,
    Init,
    Privileged,
    CapAdd,
    SecurityOpt,
    RemoteEnv,
    /// Descriptive or build-time manifest fields the builder does not copy
    /// into a label entry.
    ManifestOnly,
    /// Runtime properties that sshpod does not apply yet, including mounts,
    /// entrypoints, lifecycle commands and `waitFor`.
    Unsupported,
    /// Properties outside the Feature and image metadata vocabulary, such as
    /// `$schema`: inert in a manifest, rejected in a label entry, which the
    /// builder writes from known properties only.
    Unknown,
}

impl Property {
    fn classify(name: &str) -> Self {
        match name {
            "id" | "customizations" => Self::Ignored,
            "init" => Self::Init,
            "privileged" => Self::Privileged,
            "capAdd" => Self::CapAdd,
            "securityOpt" => Self::SecurityOpt,
            "remoteEnv" => Self::RemoteEnv,
            "version" | "name" | "description" | "documentationURL" | "licenseURL" | "keywords"
            | "options" | "containerEnv" | "installsAfter" | "dependsOn" | "deprecated"
            | "legacyIds" | "currentId" => Self::ManifestOnly,
            "mounts"
            | "entrypoint"
            | "initializeCommand"
            | "onCreateCommand"
            | "updateContentCommand"
            | "postCreateCommand"
            | "postStartCommand"
            | "postAttachCommand"
            | "waitFor"
            | "remoteUser"
            | "containerUser"
            | "userEnvProbe"
            | "updateRemoteUserUID"
            | "overrideCommand"
            | "shutdownAction"
            | "forwardPorts"
            | "portsAttributes"
            | "otherPortsAttributes"
            | "hostRequirements"
            | "runArgs" => Self::Unsupported,
            _ => Self::Unknown,
        }
    }
}

/// Quote and escape a Feature id. A longer id keeps a prefix and a digest of
/// the whole id, so ids sharing a long prefix stay distinguishable.
pub(crate) fn feature_name(id: &str) -> String {
    let mut shown = String::from("\"");
    for ch in id.chars() {
        let escaped = ch.escape_default();
        if shown.len() - 1 + escaped.len() > NAME_LIMIT {
            shown.push_str("…\" (sha256:");
            for byte in Sha256::digest(id.as_bytes()).iter().take(8) {
                shown.extend(char::from_digit(u32::from(byte >> 4), 16));
                shown.extend(char::from_digit(u32::from(byte & 0xf), 16));
            }
            shown.push(')');
            return shown;
        }
        shown.extend(escaped);
    }
    shown.push('"');
    shown
}

/// One setting a Feature requests, spelled as its metadata property.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FeatureSetting {
    Init,
    CapAdd(GrantableCapability),
    SecurityOpt(SecurityOption),
}

impl std::fmt::Display for FeatureSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Init => f.write_str("init"),
            Self::CapAdd(capability) => write!(f, "capAdd {capability}"),
            Self::SecurityOpt(option) => write!(f, "securityOpt {}", option.as_str()),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FeatureRequest {
    feature: String,
    init: bool,
    cap_add: Vec<GrantableCapability>,
    security_options: Vec<SecurityOption>,
    pub(crate) remote_environment: environment::RemoteEnvironment,
}

impl FeatureRequest {
    /// The Feature id, quoted and escaped for display.
    pub(crate) fn feature(&self) -> &str {
        &self.feature
    }

    pub(crate) fn settings(&self) -> impl Iterator<Item = FeatureSetting> + '_ {
        self.init
            .then_some(FeatureSetting::Init)
            .into_iter()
            .chain(self.cap_add.iter().copied().map(FeatureSetting::CapAdd))
            .chain(
                self.security_options
                    .iter()
                    .copied()
                    .map(FeatureSetting::SecurityOpt),
            )
    }

    fn parse(
        feature: String,
        index: Option<usize>,
        object: &Map<String, Value>,
        document: Document,
    ) -> Result<Self, FeatureMetadataError> {
        let mut request = Self {
            feature,
            ..Self::default()
        };
        for (key, value) in object {
            match Property::classify(key) {
                Property::ManifestOnly | Property::Unknown if document == Document::Manifest => {}
                Property::ManifestOnly | Property::Unknown | Property::Unsupported => {
                    return Err(request.unsupported(index, key));
                }
                Property::Init => request.init = request.boolean(index, "init", value)?,
                Property::RemoteEnv if document == Document::Manifest => {
                    request.remote_environment = environment::RemoteEnvironment::parse(value)
                        .map_err(|error| FeatureMetadataError::RemoteEnvironment {
                            feature: request.feature.clone(),
                            index,
                            error,
                        })?;
                }
                Property::Ignored | Property::RemoteEnv => {}
                Property::Privileged => {
                    if request.boolean(index, "privileged", value)? {
                        return Err(request.unsupported(index, key));
                    }
                }
                Property::CapAdd => {
                    for (position, element) in request.strings(index, "capAdd", value)? {
                        let capability = property_capability(element).map_err(|kind| {
                            request.invalid_value(index, "capAdd", position, element, kind)
                        })?;
                        request.cap_add.push(capability);
                    }
                }
                Property::SecurityOpt => {
                    for (position, element) in request.strings(index, "securityOpt", value)? {
                        let option = property_security_option(element).map_err(|kind| {
                            request.invalid_value(index, "securityOpt", position, element, kind)
                        })?;
                        request.security_options.push(option);
                    }
                }
            }
        }
        request.canonicalize();
        Ok(request)
    }

    fn canonicalize(&mut self) {
        self.cap_add
            .sort_unstable_by_key(|capability| capability.as_str());
        self.cap_add.dedup();
        self.security_options
            .sort_unstable_by_key(|option| option.as_str());
        self.security_options.dedup();
    }

    fn boolean(
        &self,
        index: Option<usize>,
        property: &'static str,
        value: &Value,
    ) -> Result<bool, FeatureMetadataError> {
        value
            .as_bool()
            .ok_or_else(|| self.invalid_type(index, property, "a boolean"))
    }

    fn strings<'v>(
        &self,
        index: Option<usize>,
        property: &'static str,
        value: &'v Value,
    ) -> Result<impl Iterator<Item = (usize, &'v str)> + use<'v>, FeatureMetadataError> {
        let elements = value
            .as_array()
            .filter(|elements| elements.iter().all(Value::is_string))
            .ok_or_else(|| self.invalid_type(index, property, "an array of strings"))?;
        Ok(elements.iter().filter_map(Value::as_str).enumerate())
    }

    fn invalid_type(
        &self,
        index: Option<usize>,
        property: &'static str,
        expected: &'static str,
    ) -> FeatureMetadataError {
        FeatureMetadataError::InvalidType {
            index,
            feature: self.feature.clone(),
            property,
            expected,
        }
    }

    fn unsupported(&self, index: Option<usize>, property: &str) -> FeatureMetadataError {
        FeatureMetadataError::Unsupported {
            index,
            feature: self.feature.clone(),
            property: display_name(property),
        }
    }

    fn invalid_value(
        &self,
        index: Option<usize>,
        property: &'static str,
        position: usize,
        element: &str,
        kind: RuntimeErrorKind,
    ) -> FeatureMetadataError {
        FeatureMetadataError::InvalidValue {
            index,
            feature: self.feature.clone(),
            property,
            error: Box::new(RuntimeOptionError::property(
                format!("/{property}/{position}"),
                element,
                kind,
            )),
        }
    }

    const fn contributes(&self) -> bool {
        self.init || !self.cap_add.is_empty() || !self.security_options.is_empty()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FeatureRuntime {
    requests: Vec<FeatureRequest>,
    pub(crate) has_remote_environment: bool,
}

impl FeatureRuntime {
    /// Attribute the Feature entries of a built image's label. `base` is the
    /// label of the image the Features were installed on and `declared` the
    /// project's Feature references.
    pub(crate) fn attribute(
        label: &[u8],
        base: Option<&[u8]>,
        declared: &[&str],
        locked: &BTreeSet<String>,
        local_environment: Option<&str>,
    ) -> Result<Self, FeatureMetadataError> {
        if label.len() > LABEL_LIMIT {
            return Err(FeatureMetadataError::TooLarge(Document::Label));
        }
        let base = match base {
            Some(base) if base.len() > LABEL_LIMIT => {
                return Err(FeatureMetadataError::TooLarge(Document::BaseLabel));
            }
            Some(base) => document::entries(base, Document::BaseLabel)?,
            None => Vec::new(),
        };
        let entries = document::entries(label, Document::Label)?;
        if entries.len() > ENTRY_LIMIT {
            return Err(FeatureMetadataError::TooManyEntries);
        }
        let mut objects = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            objects.push(
                entry
                    .value
                    .as_object()
                    .ok_or(FeatureMetadataError::InvalidShape { index: Some(index) })?,
            );
        }
        entries
            .get(..base.len())
            .filter(|inherited| {
                inherited
                    .iter()
                    .map(|entry| &entry.canonical)
                    .eq(base.iter().map(|entry| &entry.canonical))
            })
            .ok_or(FeatureMetadataError::PrefixMismatch)?;
        let own_objects = objects.get(base.len()..).unwrap_or_default();
        let own_objects = match own_objects.split_last() {
            Some((last, features)) if !last.contains_key("id") => features,
            _ => own_objects,
        };
        let mut seen: Vec<&str> = Vec::with_capacity(own_objects.len());
        let mut requests = Vec::with_capacity(own_objects.len());
        for (offset, object) in own_objects.iter().enumerate() {
            let index = base.len() + offset;
            let id = match object.get("id") {
                None => return Err(FeatureMetadataError::UnattributedEntry { index }),
                Some(Value::String(id)) => id.as_str(),
                Some(_) => return Err(FeatureMetadataError::InvalidId { index }),
            };
            let feature = feature_name(id);
            if !declared.contains(&id) && !locked.contains(id) {
                return Err(FeatureMetadataError::Undeclared { index, feature });
            }
            // The verified base prefix cannot contribute to this build,
            // even when a newly installed Feature has the same id.
            if seen.contains(&id) {
                return Err(FeatureMetadataError::Ambiguous { index, feature });
            }
            seen.push(id);
            requests.push(FeatureRequest::parse(
                feature,
                Some(index),
                object,
                Document::Label,
            )?);
        }
        if let Some(missing) = declared.iter().find(|id| !seen.contains(id)) {
            return Err(FeatureMetadataError::Missing {
                feature: feature_name(missing),
            });
        }
        let remote_environment = environment::read_entries(
            &entries,
            base.len(),
            environment::LocalPayload::Build(local_environment),
        )?;
        Ok(Self {
            requests,
            has_remote_environment: !remote_environment.is_empty(),
        })
    }

    pub(crate) fn new(requests: Vec<FeatureRequest>) -> Self {
        Self {
            requests,
            ..Self::default()
        }
    }

    /// The applied contributions as a container label value bound to the
    /// container's fingerprint, read back by [`Self::recorded`] on resume.
    pub(crate) fn record(&self, fingerprint: &str) -> String {
        let mut combined = FeatureRequest::default();
        for request in &self.requests {
            combined.init |= request.init;
            combined.cap_add.extend_from_slice(&request.cap_add);
            combined
                .security_options
                .extend_from_slice(&request.security_options);
        }
        combined.canonicalize();
        let settings: Vec<String> = combined.settings().map(|s| s.to_string()).collect();
        format!("v1:{fingerprint}:{}", settings.join(","))
    }

    /// The contributions a container was created with. Resuming does not
    /// rebuild its Features, so this stands in for them when reporting the
    /// settings in effect. The label is provider-controlled: one from another
    /// fingerprint, or with any setting sshpod could not have applied, is
    /// disregarded as a whole.
    pub(crate) fn recorded(record: &str, fingerprint: &str) -> Option<Self> {
        if record.len() > RECORD_LIMIT || fingerprint.is_empty() {
            return None;
        }
        let settings = record
            .strip_prefix("v1:")?
            .strip_prefix(fingerprint)?
            .strip_prefix(':')?;
        let mut request = FeatureRequest::default();
        for setting in settings.split(',').filter(|_| !settings.is_empty()) {
            if setting == "init" {
                request.init = true;
            } else if let Some(capability) = setting.strip_prefix("capAdd ") {
                request.cap_add.push(property_capability(capability).ok()?);
            } else {
                let option = setting.strip_prefix("securityOpt ")?;
                request
                    .security_options
                    .push(property_security_option(option).ok()?);
            }
        }
        request.canonicalize();
        Some(Self::new(vec![request]))
    }

    /// Requests that contribute at least one setting.
    pub(crate) fn requests(&self) -> impl Iterator<Item = &FeatureRequest> {
        self.requests.iter().filter(|request| request.contributes())
    }

    pub(crate) fn contributes(&self) -> bool {
        self.requests().next().is_some()
    }

    /// Merge with the specification's property rules. A project `init: false`
    /// does not cancel a Feature's `init: true`.
    pub(crate) fn apply(&self, project: &RuntimeOptions) -> RuntimeOptions {
        let mut merged = project.clone();
        for request in &self.requests {
            merged.merge_feature(request.init, &request.cap_add, &request.security_options);
        }
        merged
    }
}

/// The runtime request and dependencies a local Feature manifest declares.
#[derive(Debug)]
pub(crate) struct FeatureManifest {
    pub(crate) request: FeatureRequest,
    /// The ids of the Features this one depends on.
    pub(crate) dependencies: Vec<String>,
}

impl FeatureManifest {
    /// Read a manifest as JSONC, as the Feature builder does.
    pub(crate) fn parse(reference: &str, bytes: &[u8]) -> Result<Self, FeatureMetadataError> {
        if bytes.len() > MANIFEST_LIMIT {
            return Err(FeatureMetadataError::TooLarge(Document::Manifest));
        }
        let root = document::value(bytes, Document::Manifest)?;
        let object = root
            .as_object()
            .ok_or(FeatureMetadataError::InvalidShape { index: None })?;
        let request =
            FeatureRequest::parse(feature_name(reference), None, object, Document::Manifest)?;
        let dependencies = match object.get("dependsOn") {
            None => Vec::new(),
            Some(Value::Object(dependencies)) => dependencies.keys().cloned().collect(),
            Some(_) => return Err(request.invalid_type(None, "dependsOn", "an object")),
        };
        Ok(Self {
            request,
            dependencies,
        })
    }

    /// Dependencies the project does not declare by exactly the same
    /// reference. The builder would install them without attribution, so a
    /// different tag of a declared Feature counts as undeclared.
    pub(crate) fn undeclared<'a>(
        &'a self,
        declared: &'a [&str],
    ) -> impl Iterator<Item = (&'a str, FeatureMetadataError)> + 'a {
        self.dependencies
            .iter()
            .filter(|dependency| !declared.contains(&dependency.as_str()))
            .map(|dependency| {
                (
                    dependency.as_str(),
                    FeatureMetadataError::UndeclaredDependency {
                        feature: self.request.feature.clone(),
                        dependency: feature_name(dependency),
                    },
                )
            })
    }
}

#[cfg(test)]
mod tests;
