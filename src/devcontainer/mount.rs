use indexmap::IndexMap;
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::Value;
use std::fmt;

/// Backing storage for a mount declared as an object.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum MountType {
    /// Bind a provider-host path into the container.
    Bind,
    /// Attach storage managed by the container runtime.
    Volume,
}

/// Mount object before required fields and schema keys are validated.
///
/// The sshpod `readonly` extension remains in [`Self::extra`] until validation.
/// Only lowercase `readonly` with a boolean value is accepted on bind objects.
#[derive(Clone, Debug, PartialEq)]
pub struct RawMountObject {
    /// Type of backing storage requested by the configuration.
    pub kind: Option<MountType>,
    /// Host path or volume name, depending on the mount type.
    pub source: Option<String>,
    /// Destination within the container.
    pub target: Option<String>,
    /// Additional properties, including the sshpod `readonly` extension,
    /// kept for validation.
    pub extra: IndexMap<String, Value>,
    /// Set by deserialization when `readonly` appears more than once;
    /// validation reports it.
    pub duplicate_readonly: bool,
}

impl<'de> Deserialize<'de> for RawMountObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(rename = "type")]
            kind: Option<MountType>,
            source: Option<String>,
            target: Option<String>,
            #[serde(flatten, deserialize_with = "deserialize_mount_properties")]
            properties: (IndexMap<String, Value>, bool),
        }

        let fields = Fields::deserialize(deserializer)?;
        Ok(Self {
            kind: fields.kind,
            source: fields.source,
            target: fields.target,
            extra: fields.properties.0,
            duplicate_readonly: fields.properties.1,
        })
    }
}

fn deserialize_mount_properties<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<(IndexMap<String, Value>, bool), D::Error> {
    struct PropertiesVisitor;

    impl<'de> Visitor<'de> for PropertiesVisitor {
        type Value = (IndexMap<String, Value>, bool);

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("mount object properties")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
            let mut properties = IndexMap::new();
            let mut duplicate_readonly = false;
            while let Some((key, value)) = access.next_entry::<String, Value>()? {
                if key == "readonly" && properties.contains_key(&key) {
                    duplicate_readonly = true;
                }
                properties.insert(key, value);
            }
            Ok((properties, duplicate_readonly))
        }
    }

    deserializer.deserialize_map(PropertiesVisitor)
}

/// One unvalidated mount in string or object form.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum RawMount {
    /// Container mount syntax supplied as a string.
    String(String),
    /// Mount with separate named properties.
    Object(RawMountObject),
}

/// A normalized mount whose runtime arguments are planned separately.
///
/// The sshpod `readonly` extension on bind objects becomes a typed `read_only`
/// flag. Volume objects do not support the extension.
#[derive(Clone, Debug, PartialEq)]
pub enum Mount {
    /// Mount syntax preserved for runtime-specific validation.
    String(String),
    /// Object form with the required schema properties resolved.
    Object {
        /// Backing storage for the mount.
        kind: MountType,
        /// Provider-host path or container volume name, as applicable.
        source: Option<String>,
        /// Destination within the container.
        target: String,
        /// Whether the bind mount is read-only; false when omitted.
        /// Must be false for volume mounts.
        read_only: bool,
    },
}
