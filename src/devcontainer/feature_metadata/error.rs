use std::{error::Error, fmt};

use super::{Document, ENTRY_LIMIT};
use crate::devcontainer::error::RuntimeOptionError;

/// Feature ids and property names are stored quoted and escaped.
#[derive(Debug)]
pub(crate) enum FeatureMetadataError {
    TooLarge(Document),
    TooDeep(Document),
    TooManyEntries,
    PrototypeKey {
        key: String,
        line: usize,
        column: usize,
    },
    Malformed {
        document: Document,
        line: usize,
        column: usize,
    },
    DuplicateKey {
        document: Document,
        line: usize,
        column: usize,
    },
    InvalidShape {
        index: Option<usize>,
    },
    PrefixMismatch,
    UnattributedEntry {
        index: usize,
    },
    InvalidId {
        index: usize,
    },
    Undeclared {
        index: usize,
        feature: String,
    },
    Ambiguous {
        index: usize,
        feature: String,
        inherited: bool,
    },
    Missing {
        feature: String,
    },
    /// A manifest `dependsOn` entry the project does not declare.
    UndeclaredDependency {
        feature: String,
        dependency: String,
    },
    Unsupported {
        index: Option<usize>,
        feature: String,
        property: String,
    },
    InvalidType {
        index: Option<usize>,
        feature: String,
        property: &'static str,
        expected: &'static str,
    },
    /// The typed cause is the error's source.
    InvalidValue {
        index: Option<usize>,
        feature: String,
        property: &'static str,
        error: Box<RuntimeOptionError>,
    },
}

impl fmt::Display for FeatureMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = Document::Label;
        let location = |f: &mut fmt::Formatter<'_>, index: Option<usize>| match index {
            Some(index) => write!(f, "{label} entry {index}: "),
            None => Ok(()),
        };
        match self {
            Self::TooLarge(document @ Document::Manifest) => write!(f, "{document} exceeds 1 MiB"),
            Self::TooLarge(document) => write!(f, "{document} exceeds 64 KiB"),
            Self::TooManyEntries => write!(f, "{label} exceeds {ENTRY_LIMIT} entries"),
            Self::TooDeep(document) => write!(
                f,
                "{document} exceeds {} levels of nesting",
                super::document::DEPTH_LIMIT
            ),
            Self::PrototypeKey { key, line, column } => write!(
                f,
                "forbidden prototype key {key:?} in devcontainer-feature.json at line {line} column {column}"
            ),
            Self::Malformed {
                document,
                line,
                column,
            } => write!(
                f,
                "invalid JSON in {document} at line {line} column {column}"
            ),
            Self::DuplicateKey {
                document,
                line,
                column,
            } => write!(
                f,
                "duplicate object key in {document} at line {line} column {column}"
            ),
            Self::InvalidShape { index: Some(index) } => {
                write!(f, "{label} entry {index} must be an object")
            }
            Self::InvalidShape { index: None } => {
                write!(f, "{} must contain an object", Document::Manifest)
            }
            Self::PrefixMismatch => write!(
                f,
                "{label} does not begin with the base image's entries, so Feature settings cannot be attributed"
            ),
            Self::UnattributedEntry { index } => write!(
                f,
                "{label} entry {index} has no Feature id and is not the final configuration entry"
            ),
            Self::InvalidId { index } => {
                write!(f, "{label} entry {index} has an invalid Feature id")
            }
            Self::Undeclared { index, feature } => write!(
                f,
                "{label} entry {index}: Feature {feature} is not declared by the project; Features added as dependencies are not supported yet"
            ),
            Self::Ambiguous {
                index,
                feature,
                inherited,
            } => fmt_ambiguity(f, *index, feature, *inherited),
            Self::Missing { feature } => {
                write!(f, "{label} has no entry for declared Feature {feature}")
            }
            Self::UndeclaredDependency {
                feature,
                dependency,
            } => write!(
                f,
                "Feature {dependency} (dependency of {feature}) is not declared by the project; Features added as dependencies are not supported yet"
            ),
            Self::Unsupported {
                index,
                feature,
                property,
            } => {
                location(f, *index)?;
                write!(f, "Feature {feature}: unsupported property {property}")
            }
            Self::InvalidType {
                index,
                feature,
                property,
                expected,
            } => {
                location(f, *index)?;
                write!(
                    f,
                    "Feature {feature}: property {property:?} must be {expected}"
                )
            }
            Self::InvalidValue {
                index,
                feature,
                property,
                ..
            } => {
                location(f, *index)?;
                write!(f, "Feature {feature}: invalid {property:?} entry")
            }
        }
    }
}

fn fmt_ambiguity(
    f: &mut fmt::Formatter<'_>,
    index: usize,
    feature: &str,
    inherited: bool,
) -> fmt::Result {
    let reason = if inherited {
        "also appears in the base image metadata"
    } else {
        "appears more than once"
    };
    write!(
        f,
        "{} entry {index}: Feature {feature} {reason}, so its settings cannot be attributed",
        Document::Label
    )
}

impl Error for FeatureMetadataError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidValue { error, .. } => Some(error.as_ref()),
            _ => None,
        }
    }
}
