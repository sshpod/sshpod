use std::{error::Error, fmt, path::PathBuf, sync::Arc};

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
                write!(
                    formatter,
                    "failed to read {}: {source}",
                    crate::diagnostics::bounded_quote(&path.to_string_lossy())
                )
            }
            Self::Parse { path, message } => {
                write!(
                    formatter,
                    "failed to parse {}: {message}",
                    crate::diagnostics::bounded_quote(&path.to_string_lossy())
                )
            }
            Self::Discovery { path, message } => {
                write!(
                    formatter,
                    "failed to discover Dev Container configurations in {}: {message}",
                    crate::diagnostics::bounded_quote(&path.to_string_lossy())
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
            crate::diagnostics::bounded_quote(&self.config_path.to_string_lossy())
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RuntimeErrorKind {
    Forbidden(&'static str),
    UnknownOption,
    MissingValue(&'static str),
    EmptyElement,
    EmptyValue(&'static str),
    UnsupportedSecurityOption,
    UnsupportedNetwork,
    NetworkAlias,
    NetworkPorts,
    AppPort(super::app_port::AppPortError),
    SecurityOptTooLong,
    InvalidCapability,
    CapabilityVariable,
    CapAddTooLong,
    InvalidRawValue {
        option: &'static str,
        grammar: &'static str,
    },
    Repeated {
        option: &'static str,
        first: usize,
    },
    UnexpectedInitValue,
    InitConflict,
    InvalidValue {
        resolved: bool,
    },
    InvalidLegacyValue,
    ResolutionFailed,
    NonLiteralName,
    Positional,
    TooLong,
}

#[derive(Clone)]
pub(crate) struct RuntimeOptionError {
    pub(super) index: usize,
    property: Option<String>,
    /// The error concerns the whole property, so no element is quoted.
    whole: bool,
    pub(super) element: String,
    pub(super) kind: RuntimeErrorKind,
    pub(crate) resolution_source: Option<Arc<anyhow::Error>>,
}

/// The most of a rejected `runArgs` element that a diagnostic quotes.
const QUOTED_ELEMENT: usize = 4096;

/// The longest prefix of `text` within `limit` bytes that ends on a
/// character boundary.
fn prefix(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl RuntimeOptionError {
    pub(super) fn new(index: usize, source: &str, kind: RuntimeErrorKind) -> Self {
        // An element can be as large as the configuration. Only a bounded
        // prefix is ever quoted, so only that much is scanned.
        let quoted = prefix(source, QUOTED_ELEMENT);
        let mut element = redact_runtime_element(&redact_environment_argument(quoted));
        if quoted.len() < source.len() {
            element.push('\u{2026}');
        }
        if matches!(
            kind,
            RuntimeErrorKind::TooLong
                | RuntimeErrorKind::Forbidden(_)
                | RuntimeErrorKind::UnsupportedSecurityOption
                | RuntimeErrorKind::SecurityOptTooLong
                | RuntimeErrorKind::InvalidCapability
                | RuntimeErrorKind::CapabilityVariable
                | RuntimeErrorKind::CapAddTooLong
                | RuntimeErrorKind::UnsupportedNetwork
                | RuntimeErrorKind::NetworkAlias
                | RuntimeErrorKind::InvalidRawValue { .. }
                | RuntimeErrorKind::AppPort(_)
                | RuntimeErrorKind::Repeated {
                    option: "--network",
                    ..
                }
        ) && element.len() > 64
        {
            element.truncate(prefix(&element, 64).len());
            element.push('\u{2026}');
        }
        Self {
            index,
            property: None,
            whole: false,
            element,
            kind,
            resolution_source: None,
        }
    }

    pub(super) fn property(path: String, source: &str, kind: RuntimeErrorKind) -> Self {
        Self {
            property: Some(path),
            ..Self::new(0, source, kind)
        }
    }

    pub(super) fn whole_property(path: String, kind: RuntimeErrorKind) -> Self {
        Self {
            whole: true,
            ..Self::property(path, "", kind)
        }
    }
}

impl fmt::Debug for RuntimeOptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Resolver causes remain available through Error::source, but must not
        // expose environment data when a project or diagnostic is debugged.
        f.debug_struct("RuntimeOptionError")
            .field("index", &self.index)
            .field("property", &self.property)
            .field("element", &self.element)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Error for RuntimeOptionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.resolution_source
            .as_ref()
            .map(|source| source.as_ref().as_ref())
    }
}

impl fmt::Display for RuntimeOptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.property {
            if self.whole {
                write!(f, "{path}: ")?;
            } else {
                write!(f, "{path} {:?}: ", self.element)?;
            }
        } else {
            write!(f, "runArgs[{}] {:?}: ", self.index, self.element)?;
        }
        match self.kind {
            RuntimeErrorKind::Forbidden(setting) => write!(f,
                "runtime setting {setting:?} is always rejected; approval cannot enable it."
            ),
            RuntimeErrorKind::UnknownOption => f.write_str("unknown runtime option"),
            RuntimeErrorKind::UnsupportedNetwork => f.write_str(
                "unsupported network mode; only literal host is supported",
            ),
            RuntimeErrorKind::NetworkAlias => f.write_str(
                "\"--net\" is always rejected; use --network=host",
            ),
            RuntimeErrorKind::NetworkPorts => f.write_str(
                "sshpod cannot relay or publish ports for host-network containers; services listen on the Podman host directly",
            ),
            RuntimeErrorKind::AppPort(error) => write!(f, "cannot publish: {error}"),
            RuntimeErrorKind::MissingValue(option) => write!(f, "missing value for {option:?}"),
            RuntimeErrorKind::EmptyElement => f.write_str("empty runArgs element"),
            RuntimeErrorKind::EmptyValue(option) => write!(f, "empty value for {option:?}"),
            RuntimeErrorKind::UnsupportedSecurityOption => f.write_str(
                "unsupported security option; expected label=disable, no-new-privileges, seccomp=unconfined, or apparmor=unconfined",
            ),
            RuntimeErrorKind::SecurityOptTooLong => f.write_str("securityOpt element exceeds 4096 bytes"),
            RuntimeErrorKind::InvalidCapability => f.write_str(
                "invalid capability name; expected a supported Linux capability name",
            ),
            RuntimeErrorKind::CapabilityVariable => f.write_str(
                "capability names must be literal; variables are not supported",
            ),
            RuntimeErrorKind::CapAddTooLong => f.write_str("capAdd element exceeds 4096 bytes"),
            RuntimeErrorKind::InvalidRawValue { option, grammar } => write!(
                f,
                "invalid raw runtime option; use one {option}=value element; expected {grammar}"
            ),
            RuntimeErrorKind::Repeated { option, first } => write!(
                f,
                "repeated single-valued option {option:?} (first at runArgs[{first}])"
            ),
            RuntimeErrorKind::UnexpectedInitValue => f.write_str(
                "\"--init\" takes no value; use \"--init\" or the \"init\" property",
            ),
            RuntimeErrorKind::InitConflict => f.write_str("conflicts with explicit \"init\": false"),
            RuntimeErrorKind::InvalidValue { resolved } => write!(
                f,
                "invalid {}value for \"--userns\"; expected keep-id or keep-id:uid=N,gid=N",
                if resolved { "resolved " } else { "" }
            ),
            RuntimeErrorKind::InvalidLegacyValue => f.write_str(
                "invalid resolved value for \"--userns\"; expected --userns=keep-id or --userns=keep-id:uid=N,gid=N",
            ),
            RuntimeErrorKind::ResolutionFailed => {
                f.write_str("could not resolve a variable in this element")
            }
            RuntimeErrorKind::NonLiteralName => f.write_str("option names must be literal"),
            RuntimeErrorKind::Positional => f.write_str("unexpected positional argument"),
            RuntimeErrorKind::TooLong => f.write_str("runArgs element exceeds 4096 bytes"),
        }
    }
}

/// Keep the variable name of an `--env`-style argument and drop its value,
/// as for `containerEnv`: a rejected argument is repeated in the diagnostic.
fn redact_environment_argument(source: &str) -> std::borrow::Cow<'_, str> {
    use super::runtime_options::EnvironmentArgument;

    let Some(EnvironmentArgument::Attached(assignment)) = EnvironmentArgument::classify(source)
    else {
        return source.into();
    };
    let Some((name, _)) = assignment.split_once('=') else {
        return source.into();
    };
    let kept = source.len() - assignment.len() + name.len();
    format!("{}=<redacted>", source.get(..kept).unwrap_or_default()).into()
}

// Diagnostics retain source spelling but never environment defaults, including
// incomplete expressions that cannot be resolved.
pub(crate) fn redact_runtime_element(source: &str) -> String {
    let mut redacted = String::with_capacity(source.len());
    let mut remaining = source;
    // One pass: text is copied up to each expression, and an environment
    // expression is consumed whole, so no byte is examined twice.
    while let Some(start) = remaining.find("${") {
        let (before, expression) = remaining.split_at(start + "${".len());
        redacted.push_str(before);
        remaining = expression;
        let Some((scope, body)) = super::variables::ENVIRONMENT_SCOPES
            .iter()
            .find_map(|scope| Some((scope, expression.strip_prefix(scope)?.strip_prefix(':')?)))
        else {
            // An expression sshpod does not know can wrap one that carries
            // a default: its contents are scanned like any other text.
            continue;
        };
        // The default runs to the brace that closes this expression, not to
        // the first one, which may close an expression nested in it.
        let end = closing_brace(body);
        let arguments = &body[..end.unwrap_or(body.len())];
        redacted.push_str(scope);
        redacted.push(':');
        match arguments.split_once(':') {
            Some((name, _)) => {
                redacted.push_str(name);
                redacted.push_str(":\u{2026}");
            }
            None => redacted.push_str(arguments),
        }
        remaining = &body[arguments.len()..];
        if let Some(rest) = remaining.strip_prefix('}') {
            redacted.push('}');
            remaining = rest;
        }
    }
    redacted.push_str(remaining);
    redacted
}

/// The byte offset of the brace that closes an expression whose body starts
/// at `body`, skipping the braces of expressions nested in it.
fn closing_brace(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut depth = 0_usize;
    let mut index = 0;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'$' if bytes.get(index + 1) == Some(&b'{') => {
                depth += 1;
                index += 1;
            }
            b'}' if depth == 0 => return Some(index),
            b'}' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{DevContainerError, ValidationErrors, redact_runtime_element};
    use std::path::PathBuf;

    #[test]
    fn environment_defaults_stay_hidden_inside_expressions_sshpod_does_not_know() {
        for (source, expected) in [
            (
                "--x=${localEnv:NAME:fixture-default}",
                "--x=${localEnv:NAME:\u{2026}}",
            ),
            // The first closing brace belongs to the inner expression.
            (
                "--x=${unknown:${localEnv:NAME:fixture-default}}",
                "--x=${unknown:${localEnv:NAME:\u{2026}}}",
            ),
            (
                "--x=${${env:NAME:fixture-default}",
                "--x=${${env:NAME:\u{2026}}",
            ),
            (
                "--x=${a${b${containerEnv:NAME:fixture-default}}} tail",
                "--x=${a${b${containerEnv:NAME:\u{2026}}}} tail",
            ),
            (
                "--x=${unknown:${localEnv:NAME:fixture-default",
                "--x=${unknown:${localEnv:NAME:\u{2026}",
            ),
            ("--x=${unknown:plain}", "--x=${unknown:plain}"),
            ("--x=${", "--x=${"),
            // A default ends at its own closing brace, not at the first one.
            (
                "--x=${localEnv:NAME:${unknown}fixture-default} tail",
                "--x=${localEnv:NAME:\u{2026}} tail",
            ),
            (
                "--x=${env:NAME:a${b:${c}}fixture-default}${env:OTHER}",
                "--x=${env:NAME:\u{2026}}${env:OTHER}",
            ),
            (
                "--x=${localEnv:${unknown}:fixture-default}",
                "--x=${localEnv:${unknown}:\u{2026}}",
            ),
            (
                "--x=${localEnv:NAME:${unknown}fixture-default",
                "--x=${localEnv:NAME:\u{2026}",
            ),
            ("--x=${localEnv:NAME}", "--x=${localEnv:NAME}"),
            (
                "--x=${localEnv:é:fixture-default}é",
                "--x=${localEnv:é:\u{2026}}é",
            ),
        ] {
            let redacted = redact_runtime_element(source);
            assert_eq!(redacted, expected, "{source}");
            assert!(!redacted.contains("fixture-default"), "{source}");
        }
    }

    #[test]
    fn a_quoted_element_is_bounded_on_a_character_boundary() {
        assert_eq!(super::prefix("abc", 8), "abc");
        assert_eq!(super::prefix("abcdef", 4), "abcd");
        // Never inside a character: "é" is two bytes.
        assert_eq!(super::prefix("aéé", 2), "a");
        assert_eq!(super::prefix("", 0), "");
    }

    #[test]
    fn redaction_reads_a_malformed_element_once() {
        // Each of these made an earlier scan start over at every expression.
        for unit in ["${", "${a", "${localEnv:", "${localEnv:A:${", "${env:A:b}"] {
            let source = unit.repeat((1 << 20) / unit.len());
            let started = std::time::Instant::now();
            let redacted = redact_runtime_element(&source);
            assert!(redacted.starts_with("${"), "{unit}");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "{unit}: {:?}",
                started.elapsed()
            );
        }
    }

    #[test]
    fn configuration_errors_escape_and_bound_paths_without_changing_typed_paths() {
        let path = PathBuf::from(format!(
            ".devcontainer/new\n\x1b[2J\u{202e}{}/devcontainer.json",
            "x".repeat(200)
        ));
        for error in [
            DevContainerError::Io {
                path: path.clone(),
                source: std::io::ErrorKind::PermissionDenied.into(),
            },
            DevContainerError::Parse {
                path: path.clone(),
                message: "syntax".into(),
            },
            DevContainerError::Discovery {
                path: path.clone(),
                message: "discovery".into(),
            },
            DevContainerError::Validation(ValidationErrors {
                config_path: path.clone(),
                issues: Vec::new(),
            }),
        ] {
            let message = error.to_string();
            assert!(message.contains("new\\n\\u{1b}[2J\\u{202e}"), "{message}");
            assert!(message.contains("\"..."), "{message}");
            assert!(message.len() < 220, "{message}");
            assert!(
                !message
                    .chars()
                    .any(|ch| ch.is_control() || ch == '\u{202e}')
            );
            let original = match error {
                DevContainerError::Io { path, .. }
                | DevContainerError::Parse { path, .. }
                | DevContainerError::Discovery { path, .. } => path,
                DevContainerError::Validation(errors) => errors.config_path,
            };
            assert_eq!(original, path);
        }
    }
}
