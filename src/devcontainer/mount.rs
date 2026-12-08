use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;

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
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawMountObject {
    /// Type of backing storage requested by the configuration.
    #[serde(rename = "type")]
    pub kind: Option<MountType>,
    /// Host path or volume name, depending on the mount type.
    pub source: Option<String>,
    /// Destination within the container.
    pub target: Option<String>,
    /// Additional properties kept for validation.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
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
    },
}
