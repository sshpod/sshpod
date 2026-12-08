use std::{error::Error, fmt, path::PathBuf};

/// Severity for diagnostics that accompany a successfully processed document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticSeverity {
    /// A condition the caller should report without rejecting the document.
    Warning,
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Warning => formatter.write_str("warning"),
        }
    }
}

/// A reportable issue with a stable identifier and an associated location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// How prominently the caller should report the issue.
    pub severity: DiagnosticSeverity,
    /// Property or runtime location associated with the issue.
    pub path: String,
    /// Identifier suitable for filtering without matching message text.
    pub code: &'static str,
    /// Human-readable explanation of the issue.
    pub message: String,
}

impl Diagnostic {
    /// Construct a non-fatal diagnostic for the supplied location.
    pub fn warning(
        path: impl Into<String>,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            path: path.into(),
            code,
            message: message.into(),
        }
    }
}

/// A failed discovery, read, parse, or validation operation.
#[derive(Debug)]
pub enum DevContainerError {
    /// The operating system could not read or resolve a path.
    Io {
        /// Path involved in the failing I/O operation.
        path: PathBuf,
        /// Original I/O error.
        source: std::io::Error,
    },
    /// The file could not be decoded into the schema-shaped model.
    Parse {
        /// Configuration file that was being parsed.
        path: PathBuf,
        /// Parser diagnostic, with source coordinates when available.
        message: String,
    },
    /// Candidate enumeration failed after locating the workspace.
    Discovery {
        /// Directory containing the candidate files.
        path: PathBuf,
        /// Cause of the discovery failure.
        message: String,
    },
    /// The parsed document violates one or more semantic validation rules.
    Validation(ValidationErrors),
}

impl fmt::Display for DevContainerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(formatter, "failed to read {}: {source}", path.display())
            }
            Self::Parse { path, message } => {
                write!(formatter, "failed to parse {}: {message}", path.display())
            }
            Self::Discovery { path, message } => {
                write!(
                    formatter,
                    "failed to discover Dev Container configurations in {}: {message}",
                    path.display()
                )
            }
            Self::Validation(errors) => errors.fmt(formatter),
        }
    }
}

impl Error for DevContainerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Validation(errors) => Some(errors),
            Self::Parse { .. } | Self::Discovery { .. } => None,
        }
    }
}

impl From<ValidationErrors> for DevContainerError {
    fn from(value: ValidationErrors) -> Self {
        Self::Validation(value)
    }
}

/// A semantic violation tied to a property in the document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationIssue {
    /// JSON pointer identifying the affected property.
    pub path: String,
    /// Explanation of the violated rule.
    pub message: String,
}

/// The issues found during one validation pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationErrors {
    /// File that contains the rejected configuration.
    pub config_path: PathBuf,
    /// Violations accumulated before rejecting the document.
    pub issues: Vec<ValidationIssue>,
}

impl fmt::Display for ValidationErrors {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid Dev Container configuration {}",
            self.config_path.display()
        )?;
        for issue in &self.issues {
            write!(formatter, "; {}: {}", issue.path, issue.message)?;
        }
        Ok(())
    }
}

impl Error for ValidationErrors {}

pub(super) fn json_pointer_escape(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}
