//! Schema-shaped input and normalized configuration for workspace planning.
//! These values retain variable expressions and metadata for later stages.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::Value;

use super::{
    command::LifecycleCommand,
    error::Diagnostic,
    host_requirements::{HostRequirements, RawHostRequirements},
    mount::{Mount, RawMount},
    port::{AppPort, ForwardPort, PortAttributes, RawForwardPort},
};

/// A schema property that accepts either one item or an array.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
pub enum OneOrMany<T> {
    /// The property supplied a single value.
    One(T),
    /// The property supplied an array.
    Many(Vec<T>),
}

impl<T> OneOrMany<T> {
    /// Return the values in order, wrapping a single value in a vector.
    pub fn into_vec(self) -> Vec<T> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values,
        }
    }

    /// Borrow the values in order without changing the spelling's form.
    pub fn as_slice(&self) -> &[T] {
        match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Many(values) => values,
        }
    }
}

impl<T> Default for OneOrMany<T> {
    /// An empty array, the meaning of an omitted list property.
    fn default() -> Self {
        Self::Many(Vec::new())
    }
}

/// The paths used for diagnostics and path resolution.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigOrigin {
    /// The filename associated with the document.
    pub config_path: PathBuf,
    /// The directory used to resolve configuration-relative paths.
    pub config_dir: PathBuf,
    /// The project root, when known to the caller.
    pub workspace_root: Option<PathBuf>,
}

impl ConfigOrigin {
    /// Derive the configuration directory from the supplied file path.
    pub fn from_path(path: PathBuf, workspace_root: Option<PathBuf>) -> Self {
        let config_dir = path
            .parent()
            .map_or_else(PathBuf::new, std::path::Path::to_path_buf);
        Self {
            config_path: path,
            config_dir,
            workspace_root,
        }
    }
}

/// Dockerfile build settings as specified in the input document.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawBuild {
    /// Path to the Dockerfile, relative to the configuration directory when relative.
    pub dockerfile: Option<String>,
    /// Directory to use as the Dockerfile build context.
    pub context: Option<String>,
    /// Optional name of the final Dockerfile stage to build.
    pub target: Option<String>,
    /// Build arguments keyed by their Dockerfile names.
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    /// Build cache sources in the order specified.
    pub cache_from: Option<OneOrMany<String>>,
    /// Additional options declared by the project. Execution requires separate validation.
    #[serde(default)]
    pub options: Vec<String>,
    /// Unrecognized properties retained for validation or diagnostics.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// The requested behavior when the last client disconnects.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum ShutdownAction {
    /// Keep the container or Compose project running.
    #[serde(rename = "none")]
    None,
    /// Stop the workspace container.
    #[serde(rename = "stopContainer")]
    StopContainer,
    /// Stop the Compose project.
    #[serde(rename = "stopCompose")]
    StopCompose,
}

/// The lifecycle stage an implementation should finish before attaching.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
pub enum WaitFor {
    /// Wait for the provider initialization command.
    #[serde(rename = "initializeCommand")]
    Initialize,
    /// Wait for the first creation hook.
    #[serde(rename = "onCreateCommand")]
    OnCreate,
    /// Wait for the content update hook, the schema default.
    #[serde(rename = "updateContentCommand")]
    #[default]
    UpdateContent,
    /// Wait for the post-create hook.
    #[serde(rename = "postCreateCommand")]
    PostCreate,
    /// Wait for the post-start hook.
    #[serde(rename = "postStartCommand")]
    PostStart,
}

impl WaitFor {
    /// The schema spelling of this lifecycle stage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Initialize => "initializeCommand",
            Self::OnCreate => "onCreateCommand",
            Self::UpdateContent => "updateContentCommand",
            Self::PostCreate => "postCreateCommand",
            Self::PostStart => "postStartCommand",
        }
    }
}

/// Deserialize a present `waitFor`, rejecting the `null` the schema does not
/// allow; `#[serde(default)]` keeps an omitted property as `None`.
fn deserialize_wait_for<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<WaitFor>, D::Error> {
    Option::<WaitFor>::deserialize(deserializer)?
        .map(Some)
        .ok_or_else(|| D::Error::custom("waitFor must name a lifecycle command, not null"))
}

/// How an implementation should discover the user’s shell environment.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum UserEnvProbe {
    /// Skip environment probing.
    #[serde(rename = "none")]
    None,
    /// Probe a login shell.
    #[serde(rename = "loginShell")]
    LoginShell,
    /// Probe an interactive login shell.
    #[serde(rename = "loginInteractiveShell")]
    LoginInteractiveShell,
    /// Probe an interactive non-login shell.
    #[serde(rename = "interactiveShell")]
    InteractiveShell,
}

impl UserEnvProbe {
    /// The schema spelling of this probe mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::LoginShell => "loginShell",
            Self::LoginInteractiveShell => "loginInteractiveShell",
            Self::InteractiveShell => "interactiveShell",
        }
    }
}

/// Deserialize a present `userEnvProbe`, rejecting the `null` the schema does
/// not allow; `#[serde(default)]` keeps an omitted property as `None`.
fn deserialize_user_env_probe<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<UserEnvProbe>, D::Error> {
    Option::<UserEnvProbe>::deserialize(deserializer)?
        .map(Some)
        .ok_or_else(|| D::Error::custom("userEnvProbe must name a probe mode, not null"))
}

/// Deserialize a present `appPort`, rejecting the `null` the schema does not
/// allow with the JSON pointer of the offending value; `#[serde(default)]`
/// keeps an omitted property as `None`. Numbers are read as their literals
/// when the parser provides them.
fn deserialize_app_port<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<OneOrMany<AppPort>>, D::Error> {
    use serde::de::{EnumAccess, Error, SeqAccess, Visitor};

    use super::port::{AppPortVisitor, literal_number};

    struct Ports;

    impl<'de> Visitor<'de> for Ports {
        type Value = OneOrMany<AppPort>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a port number, a string, or an array of them")
        }

        fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
            AppPortVisitor.visit_u64(value).map(OneOrMany::One)
        }

        fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
            AppPortVisitor.visit_i64(value).map(OneOrMany::One)
        }

        fn visit_f64<E: Error>(self, value: f64) -> Result<Self::Value, E> {
            AppPortVisitor
                .visit_f64(value)
                .map(OneOrMany::One)
                .map_err(|error: E| E::custom(format!("/appPort: {error}")))
        }

        fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(OneOrMany::One(AppPort::String(value.to_owned())))
        }

        fn visit_string<E: Error>(self, value: String) -> Result<Self::Value, E> {
            Ok(OneOrMany::One(AppPort::String(value)))
        }

        fn visit_enum<A: EnumAccess<'de>>(self, value: A) -> Result<Self::Value, A::Error> {
            literal_number(value).map(|number| OneOrMany::One(AppPort::Number(number)))
        }

        fn visit_newtype_struct<N: Deserializer<'de>>(
            self,
            deserializer: N,
        ) -> Result<Self::Value, N::Error> {
            deserializer.deserialize_any(self)
        }

        fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
            Err(E::custom(
                "/appPort: appPort must be a port number, a string, or an array, not null",
            ))
        }

        fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
            self.visit_unit()
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
            let mut ports = Vec::new();
            loop {
                let index = ports.len();
                let entry = entries
                    .next_element::<Option<AppPort>>()
                    .map_err(|error| A::Error::custom(format!("/appPort/{index}: {error}")))?;
                match entry {
                    None => return Ok(OneOrMany::Many(ports)),
                    Some(Some(port)) => ports.push(port),
                    Some(None) => {
                        return Err(A::Error::custom(format!(
                            "/appPort/{index}: an appPort entry must be a port number or a string, not null"
                        )));
                    }
                }
            }
        }
    }

    deserializer
        .deserialize_newtype_struct(super::jsonc::NUMBER_LITERAL, Ports)
        .map(Some)
}

/// Documentation for a secret the project expects. The value is supplied separately.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SecretMetadata {
    /// Human-readable description of the expected secret.
    pub description: Option<String>,
    /// Project-supplied documentation URL for the expected secret.
    pub documentation_url: Option<String>,
    /// Unrecognized properties retained for validation or diagnostics.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// The deserialized document before semantic validation and defaults.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawDevContainer {
    /// Schema URI declared by the project, when present.
    #[serde(rename = "$schema")]
    pub schema: Option<String>,
    /// Human-readable project name.
    pub name: Option<String>,

    /// Image reference used directly as a container source.
    pub image: Option<String>,
    /// Build settings using the current Dockerfile object form.
    pub build: Option<RawBuild>,
    /// Legacy top-level Dockerfile path.
    #[serde(rename = "dockerFile")]
    pub docker_file: Option<String>,
    /// Directory to use as the Dockerfile build context.
    pub context: Option<String>,
    /// Compose files in merge order.
    pub docker_compose_file: Option<OneOrMany<String>>,
    /// The Compose service that represents the workspace.
    pub service: Option<String>,
    /// The subset of Compose services requested at startup.
    pub run_services: Option<Vec<String>>,

    /// Requested container runtime arguments, subject to runtime validation.
    pub run_args: Option<Vec<String>>,
    /// Whether the workspace should replace the image’s default command.
    pub override_command: Option<bool>,
    /// The requested behavior when the last client disconnects.
    pub shutdown_action: Option<ShutdownAction>,
    /// Whether to request an init process inside the container.
    pub init: Option<bool>,
    /// Whether the project requests privileged execution.
    pub privileged: Option<bool>,
    /// Linux capabilities the project asks to add.
    #[serde(default)]
    pub cap_add: Vec<String>,
    /// Security options requested for the container runtime.
    #[serde(default)]
    pub security_opt: Vec<String>,

    /// The working directory inside the container.
    pub workspace_folder: Option<String>,
    /// The project’s override for the default workspace mount.
    pub workspace_mount: Option<String>,
    /// Additional mounts requested by the project.
    #[serde(default)]
    pub mounts: Vec<RawMount>,

    /// Variables applied to the container at creation time.
    #[serde(default)]
    pub container_env: BTreeMap<String, String>,
    /// Session variables. A null value requests removal.
    #[serde(default)]
    pub remote_env: BTreeMap<String, Option<String>>,
    /// User requested for the container process.
    pub container_user: Option<String>,
    /// User requested for sessions and container lifecycle hooks.
    pub remote_user: Option<String>,
    /// Whether to align the container user IDs with the host user.
    #[serde(rename = "updateRemoteUserUID")]
    pub update_remote_user_uid: Option<bool>,
    /// Shell mode requested for probing the user environment.
    #[serde(default, deserialize_with = "deserialize_user_env_probe")]
    pub user_env_probe: Option<UserEnvProbe>,

    /// Ports the project requests to forward to the client.
    #[serde(default)]
    pub forward_ports: Vec<RawForwardPort>,
    /// Forwarding settings keyed by port selectors.
    #[serde(default)]
    pub ports_attributes: IndexMap<String, PortAttributes>,
    /// Fallback forwarding settings for unmatched ports.
    pub other_ports_attributes: Option<PortAttributes>,
    /// Ports the project asks the container engine to publish. An explicit
    /// `null` is rejected.
    #[serde(default, deserialize_with = "deserialize_app_port")]
    pub app_port: Option<OneOrMany<AppPort>>,

    /// Command to run on the provider host before container setup.
    pub initialize_command: Option<LifecycleCommand>,
    /// First in-container hook after creation.
    pub on_create_command: Option<LifecycleCommand>,
    /// In-container hook for preparing workspace contents.
    pub update_content_command: Option<LifecycleCommand>,
    /// In-container hook after workspace contents are prepared.
    pub post_create_command: Option<LifecycleCommand>,
    /// In-container hook after each start.
    pub post_start_command: Option<LifecycleCommand>,
    /// In-container hook when a client attaches.
    pub post_attach_command: Option<LifecycleCommand>,
    /// Lifecycle stage the client is expected to await before attaching.
    #[serde(default, deserialize_with = "deserialize_wait_for")]
    pub wait_for: Option<WaitFor>,

    /// Feature configuration retained in declaration order.
    #[serde(default)]
    pub features: IndexMap<String, Value>,
    /// Feature references with explicit install-order precedence.
    #[serde(default)]
    pub override_feature_install_order: Vec<String>,
    /// Capacity requirements for the provider host. An explicit `null` is rejected.
    #[serde(
        default,
        deserialize_with = "super::host_requirements::deserialize_present"
    )]
    pub host_requirements: Option<RawHostRequirements>,
    /// Opaque settings keyed by the consuming editor or tool.
    #[serde(default)]
    pub customizations: IndexMap<String, Value>,
    /// Descriptions of expected secrets, without their values.
    #[serde(default)]
    pub secrets: IndexMap<String, SecretMetadata>,
    /// The contents of the explicitly named additionalProperties field.
    #[serde(rename = "additionalProperties")]
    pub additional_properties: Option<IndexMap<String, Value>>,

    /// Unrecognized properties retained for validation or diagnostics.
    #[serde(flatten)]
    pub extra: IndexMap<String, Value>,
}

/// A syntactically parsed document and its source location.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedDevContainer {
    /// Source file and workspace paths.
    pub origin: ConfigOrigin,
    /// Schema-shaped properties with expressions and omissions preserved.
    pub document: RawDevContainer,
}

/// The Dockerfile build description after defaults and legacy aliases are resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuildConfig {
    /// Path to the Dockerfile, relative to the configuration directory when relative.
    pub dockerfile: String,
    /// Directory to use as the Dockerfile build context.
    pub context: String,
    /// Optional name of the final Dockerfile stage to build.
    pub target: Option<String>,
    /// Build arguments keyed by their Dockerfile names.
    pub args: BTreeMap<String, String>,
    /// Build cache sources in the order specified.
    pub cache_from: Vec<String>,
    /// Additional options declared by the project. Execution requires separate validation.
    pub options: Vec<String>,
    /// Additional legacy `build` options allowed by the upstream base schema.
    pub extensions: IndexMap<String, Value>,
}

/// The normalized Compose description retained for consumers that support Compose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposeConfig {
    /// Compose file paths in merge order.
    pub files: Vec<String>,
    /// The Compose service that represents the workspace.
    pub service: String,
    /// `None` means the Compose implementation should start all services.
    pub run_services: Option<Vec<String>>,
}

/// The mutually exclusive ways a Dev Container can define its image and services.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContainerSource {
    /// The document declares no source.
    Unspecified,
    /// Use a prebuilt image reference.
    Image(String),
    /// Build an image from a Dockerfile.
    Build(BuildConfig),
    /// Use a Compose service as the workspace.
    Compose(ComposeConfig),
}

/// Requested settings for container creation and runtime behavior.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeConfig {
    /// Requested container runtime arguments, subject to runtime validation.
    pub run_args: Vec<String>,
    /// Whether the workspace should replace the image’s default command.
    pub override_command: Option<bool>,
    /// The requested behavior when the last client disconnects.
    pub shutdown_action: Option<ShutdownAction>,
    /// Whether to request an init process inside the container.
    pub init: bool,
    /// Whether the project requests privileged execution.
    pub privileged: bool,
    /// Linux capabilities the project asks to add.
    pub cap_add: Vec<String>,
    /// Security options requested for the container runtime.
    pub security_opt: Vec<String>,
}

/// The project directory and declared mounts inside the container.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceConfig {
    /// The working directory inside the container.
    pub folder: Option<String>,
    /// An explicit replacement for the default workspace mount.
    pub mount: Option<String>,
    /// Additional mounts requested by the project, including the sshpod
    /// boolean `readonly` extension on bind objects.
    pub mounts: Vec<Mount>,
}

/// Creation-time and session-time environment settings and users.
#[derive(Clone, Debug, PartialEq)]
pub struct EnvironmentConfig {
    /// Variables applied to the container at creation time.
    pub container: BTreeMap<String, String>,
    /// Session variables. A null value requests removal.
    pub remote: BTreeMap<String, Option<String>>,
    /// User requested for the container process.
    pub container_user: Option<String>,
    /// User requested for sessions and container lifecycle hooks.
    pub remote_user: Option<String>,
    /// `None` retains the spec's context-dependent default (enabled for local folders).
    pub update_remote_user_uid: Option<bool>,
    /// Shell mode requested for probing the user environment.
    pub user_env_probe: UserEnvProbe,
}

/// Requested port forwarding, port presentation, and host publication.
#[derive(Clone, Debug, PartialEq)]
pub struct PortsConfig {
    /// Forwarding requests accepted by the schema validator.
    pub forward: Vec<ForwardPort>,
    /// Forwarding settings keyed by port selectors.
    pub attributes: IndexMap<String, PortAttributes>,
    /// Fallback forwarding settings for unmatched ports.
    pub other_attributes: Option<PortAttributes>,
    /// Ports the project asks the container engine to publish, keeping the
    /// single-value or array spelling so diagnostics name `/appPort` or
    /// `/appPort/<index>`. Omission is an empty array.
    pub app: OneOrMany<AppPort>,
}

/// Commands grouped by when and where an implementation runs them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LifecycleConfig {
    /// Command to run on the provider before container setup.
    pub initialize: Option<LifecycleCommand>,
    /// First in-container hook after creation.
    pub on_create: Option<LifecycleCommand>,
    /// In-container hook for preparing the workspace contents.
    pub update_content: Option<LifecycleCommand>,
    /// In-container hook after workspace contents are prepared.
    pub post_create: Option<LifecycleCommand>,
    /// In-container hook after each start.
    pub post_start: Option<LifecycleCommand>,
    /// In-container hook when a client attaches.
    pub post_attach: Option<LifecycleCommand>,
    /// Lifecycle stage the client is expected to await before attaching.
    pub wait_for: WaitFor,
}

/// A single Dev Container Feature declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct Feature {
    /// Feature identifier as declared in the configuration.
    pub reference: String,
    /// Options passed to the Feature installer after workspace variable resolution.
    pub options: Value,
}

/// The Feature declarations and their optional install-order override.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeaturesConfig {
    /// Features in original configuration order.
    pub declarations: Vec<Feature>,
    /// Feature references with explicit install-order precedence.
    pub override_install_order: Vec<String>,
}

/// Editor settings, secret descriptions, and preserved schema metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct MetadataConfig {
    /// Schema URI declared by the project, when present.
    pub schema: Option<String>,
    /// Human-readable project name.
    pub name: Option<String>,
    /// Opaque settings keyed by the consuming editor or tool.
    pub customizations: IndexMap<String, Value>,
    /// Descriptions of expected secrets, without their values.
    pub secrets: IndexMap<String, SecretMetadata>,
    /// The contents of the explicitly named additionalProperties field.
    pub additional_properties: Option<IndexMap<String, Value>>,
    /// Unknown top-level properties preserved for forward compatibility.
    pub extensions: IndexMap<String, Value>,
}

/// Validated inputs for planning. Runtime support and variable resolution are checked separately.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedDevContainer {
    /// Source file and workspace paths.
    pub origin: ConfigOrigin,
    /// Image, Dockerfile, or Compose declaration.
    pub source: ContainerSource,
    /// Settings describing how the container should run.
    pub runtime: RuntimeConfig,
    /// Working directory and mounts inside the container.
    pub workspace: WorkspaceConfig,
    /// Creation-time and session-time environment and user settings.
    pub environment: EnvironmentConfig,
    /// Forwarding and port publication declarations.
    pub ports: PortsConfig,
    /// Provider and container commands keyed by lifecycle stage.
    pub lifecycle: LifecycleConfig,
    /// Feature configuration retained in declaration order.
    pub features: FeaturesConfig,
    /// Advisory capacity requirements for the provider host.
    pub host_requirements: Option<HostRequirements>,
    /// Project metadata and preserved extensions.
    pub metadata: MetadataConfig,
    /// Known property names tracked for diagnostics and runtime checks.
    pub explicitly_set: BTreeSet<&'static str>,
    /// Warnings produced while constructing the normalized configuration.
    pub diagnostics: Vec<Diagnostic>,
}
