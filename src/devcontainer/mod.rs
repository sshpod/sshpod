//! Discovery, strict JSONC parsing, validation, and normalization for the
//! Development Container specification.
//! The sshpod extension `readonly` accepts a boolean on bind mount objects.
//!
//! Parsing deliberately does not resolve variables or create containers. Use
//! [`parse`] when callers need a separate validation step, or [`load`] for the
//! compact parse-and-validate API.

mod app_port;
pub(crate) mod capability;
mod command;
mod discovery;
mod error;
pub(crate) mod feature_metadata;
mod host_requirements;
pub(crate) mod image_metadata;
mod jsonc;
mod model;
mod mount;
mod normalization;
mod parser;
mod port;
mod raw_run_args;
mod read;
mod runtime_options;
mod validation;
mod variables;

use std::path::Path;

pub(crate) use app_port::AppPortMapping;
pub use command::{Command as LifecycleCommandValue, LifecycleCommand};
pub(crate) use discovery::DISCOVERY_LIMIT;
pub use discovery::{
    ConfigCandidate, ConfigLocation, NESTED_CONFIG_PATTERN, PRIMARY_CONFIG, ROOT_CONFIG, discover,
};
pub use error::{
    DevContainerError, Diagnostic, DiagnosticSeverity, ValidationErrors, ValidationIssue,
};
pub(crate) use error::{RuntimeOptionError, redact_runtime_element};
pub use host_requirements::{
    ByteSize, GpuDetails, GpuRequirement, HostRequirements, RawGpuDetails, RawGpuRequirement,
    RawHostRequirements, SizeError,
};
pub use model::{
    BuildConfig, ComposeConfig, ConfigOrigin, ContainerSource, EnvironmentConfig, Feature,
    FeaturesConfig, LifecycleConfig, MetadataConfig, NormalizedDevContainer, OneOrMany,
    ParsedDevContainer, PortsConfig, RawBuild, RawDevContainer, RuntimeConfig, SecretMetadata,
    ShutdownAction, UserEnvProbe, WaitFor, WorkspaceConfig,
};
pub use mount::{Mount, MountType, RawMount, RawMountObject};
pub(crate) use normalization::normalize_runtime;
pub(crate) use parser::{LocatedParseError, ParseLocation, parse_located};
pub use parser::{load_candidate, parse_bytes};
pub use port::{
    AppPort, AutoForwardAction, ForwardPort, PortAttributes, PortNumber, PortProtocol,
    RawForwardPort,
};
pub(crate) use raw_run_args::{RawRunArg, RawRunArgName, RawRunArgTemplate};
pub(crate) use read::{CONFIG_LIMIT, read_local};
pub(crate) use runtime_options::{
    NetworkMode, RuntimeOptions, RuntimeOptionsTemplate, SecurityOption, UserNamespace,
};
pub(crate) use variables::Variables;

/// Parse JSONC into the schema-shaped model without applying semantic defaults.
///
/// # Errors
///
/// Returns an I/O error when the path cannot be read, or a parse error for
/// invalid UTF-8, JSONC syntax, or known-property types.
pub fn parse(path: impl AsRef<Path>) -> Result<ParsedDevContainer, DevContainerError> {
    parser::load(path.as_ref())
}

/// Parse, validate, and normalize an explicitly selected configuration.
///
/// Accepts the sshpod boolean `readonly` extension on bind mount objects.
///
/// # Errors
///
/// Returns an I/O or parse error from [`parse`], or aggregate semantic
/// validation errors when the document conflicts with the supported schema
/// rules or the sshpod `readonly` extension.
pub fn load(path: impl AsRef<Path>) -> Result<NormalizedDevContainer, DevContainerError> {
    Ok(parse(path)?.validate()?)
}

pub(crate) fn config_relative_paths() -> [&'static str; 2] {
    [PRIMARY_CONFIG, ROOT_CONFIG]
}
