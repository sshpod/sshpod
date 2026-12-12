//! A selected configuration that was read but is not a valid Dev Container
//! document: the only load failure that permits a recovery session.

use std::{error::Error, fmt};

use crate::devcontainer::{LocatedParseError, ParseLocation, ValidationErrors};

use crate::diagnostics::bounded_quote;

#[derive(Debug)]
enum Rejection {
    Parse(LocatedParseError),
    Validation(ValidationErrors),
}

/// Constructed only where read bytes are parsed or validated: an unreadable,
/// oversized, missing, or ambiguous configuration, and a transport failure,
/// never become one. Ordinary loads unwrap it with [`Self::into_ordinary`].
#[derive(Debug)]
pub(in crate::workspace) struct InvalidConfiguration {
    /// The workspace-relative discovery path of the selected configuration.
    config_path: String,
    rejection: Rejection,
}

impl InvalidConfiguration {
    pub(super) fn parse(config_path: &str, error: LocatedParseError) -> anyhow::Error {
        Self::wrap(config_path, Rejection::Parse(error))
    }

    pub(super) fn validation(config_path: &str, errors: ValidationErrors) -> anyhow::Error {
        Self::wrap(config_path, Rejection::Validation(errors))
    }

    fn wrap(config_path: &str, rejection: Rejection) -> anyhow::Error {
        Self {
            config_path: config_path.to_owned(),
            rejection,
        }
        .into()
    }

    /// The parser's or validator's own error, which public callers downcast
    /// to `DevContainerError` or `ValidationErrors`; any other error as is.
    pub(in crate::workspace) fn into_ordinary(error: anyhow::Error) -> anyhow::Error {
        match error.downcast::<Self>() {
            Ok(invalid) => match invalid.rejection {
                Rejection::Parse(parse) => parse.error.into(),
                Rejection::Validation(errors) => errors.into(),
            },
            Err(error) => error,
        }
    }

    pub(in crate::workspace) const fn parse_failed(&self) -> bool {
        matches!(self.rejection, Rejection::Parse(_))
    }

    /// One bounded line naming the configuration path, the kind of failure,
    /// and where it occurred: the parse position, or the first rejected
    /// property. Parser text can quote the document and a map key can hold a
    /// secret, so neither is included; quoted fields are escaped.
    pub(in crate::workspace) fn summary(&self) -> String {
        let path = bounded_quote(&self.config_path);
        match &self.rejection {
            Rejection::Parse(error) => {
                let location = match error.location {
                    ParseLocation::Text { line, column } => {
                        format!("at line {line}, column {column}")
                    }
                    ParseLocation::Byte(offset) => format!("at byte {offset} (not UTF-8)"),
                };
                format!("the Dev Container configuration {path} could not be parsed {location}")
            }
            Rejection::Validation(errors) => {
                let quote = |pointer: &str| bounded_quote(schema_pointer(pointer));
                let location = match errors.issues.as_slice() {
                    [] => String::new(),
                    [only] => format!(" at {}", quote(&only.path)),
                    [first, rest @ ..] => {
                        format!(" at {} and {} more", quote(&first.path), rest.len())
                    }
                };
                format!("the Dev Container configuration {path} failed validation{location}")
            }
        }
    }
}

impl fmt::Display for InvalidConfiguration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.rejection {
            Rejection::Parse(parse) => parse.error.fmt(formatter),
            Rejection::Validation(errors) => errors.fmt(formatter),
        }
    }
}

// Reads as the wrapped error: its text and its causes, never itself twice.
impl Error for InvalidConfiguration {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.rejection {
            Rejection::Parse(parse) => parse.error.source(),
            Rejection::Validation(errors) => errors.source(),
        }
    }
}

/// The leading part of a validation pointer that names only properties the
/// schema defines and indices of its arrays. The first component under a map
/// of repository-chosen keys, such as `/secrets`, `/remoteEnv`, or
/// `/containerEnv`, and any unknown property are cut off with everything
/// after them, because such a key can itself hold a secret.
fn schema_pointer(pointer: &str) -> &str {
    let index = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let mut parts = pointer.split('/').skip(1);
    let kept = match (parts.next(), parts.next(), parts.next()) {
        (Some("hostRequirements"), Some("gpu"), Some("cores" | "memory")) => 3,
        (Some("mounts"), Some(position), Some("type" | "source" | "target" | "readonly"))
            if index(position) =>
        {
            3
        }
        (Some("hostRequirements"), Some("cpus" | "memory" | "storage" | "gpu"), _)
        | (Some("build"), Some("dockerfile" | "context"), _)
        | (Some("otherPortsAttributes"), Some("onAutoForward"), _) => 2,
        (
            Some("mounts" | "forwardPorts" | "capAdd" | "securityOpt" | "runArgs"),
            Some(position),
            _,
        ) if index(position) => 2,
        _ => 1,
    };
    pointer
        .match_indices('/')
        .nth(kept)
        .map_or(pointer, |(end, _)| &pointer[..end])
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use anyhow::Context;

    use super::{InvalidConfiguration, schema_pointer};
    use crate::devcontainer::{
        ConfigOrigin, DevContainerError, ValidationErrors, ValidationIssue, parse_located,
    };

    fn parse_error(contents: &[u8]) -> anyhow::Result<anyhow::Error> {
        let error = parse_located(
            ConfigOrigin::from_path("/project/.devcontainer.json".into(), None),
            contents,
        )
        .err()
        .context("the document must not parse")?;
        Ok(InvalidConfiguration::parse(".devcontainer.json", error))
    }

    fn validation(issues: &[&str]) -> anyhow::Error {
        InvalidConfiguration::validation(
            ".devcontainer.json",
            ValidationErrors {
                config_path: "/project/.devcontainer.json".into(),
                issues: issues
                    .iter()
                    .map(|path| ValidationIssue {
                        path: (*path).into(),
                        message: "SECRET-VALUE".into(),
                    })
                    .collect(),
            },
        )
    }

    fn summary(error: &anyhow::Error) -> anyhow::Result<String> {
        Ok(error
            .downcast_ref::<InvalidConfiguration>()
            .context("expected an invalid configuration")?
            .summary())
    }

    #[test]
    fn parse_summaries_locate_the_failure_without_quoting_the_document() -> anyhow::Result<()> {
        for (contents, location) in [
            (
                b"{\n  \"image\": \"SECRET\",\n  \"remoteEnv\": {\"A\" \"SECRET\"}\n}".as_slice(),
                "at line 3, column 21",
            ),
            (b"{\"image\":\"SECRET\xff\"}", "at byte 16 (not UTF-8)"),
        ] {
            let error = parse_error(contents)?;
            let text = summary(&error)?;
            assert_eq!(
                text,
                format!(
                    "the Dev Container configuration \".devcontainer.json\" could not be parsed {location}"
                )
            );
            assert!(!text.contains("SECRET"));
        }
        Ok(())
    }

    #[test]
    fn ordinary_loads_keep_the_typed_errors() -> anyhow::Result<()> {
        let parse = parse_error(b"{")?;
        let expected = format!("{parse:#}");
        let invalid = parse
            .downcast_ref::<InvalidConfiguration>()
            .context("parse errors are recoverable")?;
        assert!(invalid.source().is_none());
        let ordinary = InvalidConfiguration::into_ordinary(parse);
        assert_eq!(format!("{ordinary:#}"), expected);
        assert!(matches!(
            ordinary.downcast_ref::<DevContainerError>(),
            Some(DevContainerError::Parse { .. })
        ));

        let validation = validation(&["/image"]);
        let expected = format!("{validation:#}");
        assert!(
            validation
                .downcast_ref::<InvalidConfiguration>()
                .context("validation errors are recoverable")?
                .source()
                .is_none()
        );
        let ordinary = InvalidConfiguration::into_ordinary(validation);
        assert_eq!(format!("{ordinary:#}"), expected);
        assert!(ordinary.downcast_ref::<ValidationErrors>().is_some());

        let other = InvalidConfiguration::into_ordinary(anyhow::anyhow!("transport failure"));
        assert_eq!(other.to_string(), "transport failure");
        Ok(())
    }

    #[test]
    fn validation_summaries_name_only_schema_properties() -> anyhow::Result<()> {
        for (issues, location) in [
            (["/secrets/API_TOKEN=SECRET"].as_slice(), " at \"/secrets\""),
            (
                &["/remoteEnv/A\nB\u{202e}", "/image"],
                " at \"/remoteEnv\" and 1 more",
            ),
            (&[], ""),
        ] {
            let text = summary(&validation(issues))?;
            assert_eq!(
                text,
                format!(
                    "the Dev Container configuration \".devcontainer.json\" failed validation{location}"
                )
            );
            assert!(!text.contains("SECRET"));
        }
        for (pointer, kept) in [
            ("/", "/"),
            ("/image", "/image"),
            ("/secrets/API_TOKEN=SECRET", "/secrets"),
            ("/secrets/A/SECRET", "/secrets"),
            ("/remoteEnv/SECRET", "/remoteEnv"),
            ("/containerEnv/SECRET", "/containerEnv"),
            ("/build/dockerfile", "/build/dockerfile"),
            ("/build/SECRET", "/build"),
            ("/mounts/2/readonly", "/mounts/2/readonly"),
            ("/mounts/2/SECRET", "/mounts/2"),
            ("/mounts/SECRET", "/mounts"),
            ("/forwardPorts/0", "/forwardPorts/0"),
            ("/hostRequirements/gpu/cores", "/hostRequirements/gpu/cores"),
            ("/hostRequirements/gpu/SECRET", "/hostRequirements/gpu"),
            ("/hostRequirements/SECRET", "/hostRequirements"),
            (
                "/otherPortsAttributes/onAutoForward",
                "/otherPortsAttributes/onAutoForward",
            ),
            ("/otherPortsAttributes/SECRET", "/otherPortsAttributes"),
        ] {
            assert_eq!(schema_pointer(pointer), kept, "{pointer}");
        }
        Ok(())
    }
}
