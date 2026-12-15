//! The checkout-relative workspace directory of a managed Git target.
//!
//! The selector is literal POSIX text with exactly one stored form, so a
//! saved binding can be compared byte for byte. It never names Git metadata
//! and cannot leave the checkout through its own text; links inside the
//! checkout are resolved, and contained, on the provider.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Generous for nested monorepo paths while bounding provider arguments.
const MAX_BYTES: usize = 1024;

/// A relative directory below a managed Git checkout used as the workspace root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct WorkspaceSubdir(String);

/// Why a workspace subdirectory is not a normalized checkout-relative path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InvalidSubdir {
    Empty,
    Absolute,
    TooLong,
    ControlCharacter,
    EmptyComponent,
    DotComponent,
    GitComponent,
}

impl fmt::Display for InvalidSubdir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "the workspace subdirectory is empty",
            Self::Absolute => "the workspace subdirectory must be relative to the checkout",
            Self::TooLong => "the workspace subdirectory is longer than 1024 bytes",
            Self::ControlCharacter => {
                "the workspace subdirectory must not contain control characters"
            }
            Self::EmptyComponent => {
                "the workspace subdirectory must not contain empty components or repeated or trailing slashes"
            }
            Self::DotComponent => {
                "the workspace subdirectory must not contain `.` or `..` components"
            }
            Self::GitComponent => {
                "the workspace subdirectory must not name the Git metadata directory `.git`"
            }
        })
    }
}

impl std::error::Error for InvalidSubdir {}

impl WorkspaceSubdir {
    /// Read a command-line value. One trailing slash, as shell completion
    /// adds, is dropped so `api/` and `api` select the same stored form.
    pub(crate) fn from_argument(value: &str) -> Result<Self, InvalidSubdir> {
        let value = value
            .strip_suffix('/')
            .filter(|rest| !rest.is_empty())
            .unwrap_or(value);
        Self::try_from(value.to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The path components in order; none is empty, `.`, `..`, or `.git`.
    pub(crate) fn components(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }
}

impl TryFrom<String> for WorkspaceSubdir {
    type Error = InvalidSubdir;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() {
            return Err(InvalidSubdir::Empty);
        }
        if value.starts_with('/') {
            return Err(InvalidSubdir::Absolute);
        }
        if value.len() > MAX_BYTES {
            return Err(InvalidSubdir::TooLong);
        }
        if value.chars().any(char::is_control) {
            return Err(InvalidSubdir::ControlCharacter);
        }
        for component in value.split('/') {
            match component {
                "" => return Err(InvalidSubdir::EmptyComponent),
                "." | ".." => return Err(InvalidSubdir::DotComponent),
                // Case-insensitive file systems would reach the same directory.
                _ if component.eq_ignore_ascii_case(".git") => {
                    return Err(InvalidSubdir::GitComponent);
                }
                _ => {}
            }
        }
        Ok(Self(value))
    }
}

impl From<WorkspaceSubdir> for String {
    fn from(value: WorkspaceSubdir) -> Self {
        value.0
    }
}

impl fmt::Display for WorkspaceSubdir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::{InvalidSubdir, WorkspaceSubdir};

    fn parsed(value: &str) -> Result<String, InvalidSubdir> {
        WorkspaceSubdir::try_from(value.to_owned()).map(String::from)
    }

    #[test]
    fn accepts_literal_relative_directories() {
        for value in [
            "api",
            "services/api",
            "-leading/dash",
            "with space/ünïcode",
            "a,b:c\"d",
            "..hidden/...",
            ".github/workflows",
            "x.git/y",
        ] {
            assert_eq!(parsed(value).as_deref(), Ok(value));
        }
    }

    #[test]
    fn rejects_paths_that_are_not_one_normalized_relative_form() {
        for (value, error) in [
            ("", InvalidSubdir::Empty),
            ("/srv/api", InvalidSubdir::Absolute),
            ("/", InvalidSubdir::Absolute),
            ("..", InvalidSubdir::DotComponent),
            ("services/../api", InvalidSubdir::DotComponent),
            ("./api", InvalidSubdir::DotComponent),
            ("api/.", InvalidSubdir::DotComponent),
            ("services//api", InvalidSubdir::EmptyComponent),
            ("api/", InvalidSubdir::EmptyComponent),
            (".git", InvalidSubdir::GitComponent),
            ("vendor/.git/hooks", InvalidSubdir::GitComponent),
            ("vendor/.GIT", InvalidSubdir::GitComponent),
            ("api\nother", InvalidSubdir::ControlCharacter),
            ("api\0", InvalidSubdir::ControlCharacter),
            ("api\u{85}", InvalidSubdir::ControlCharacter),
        ] {
            assert_eq!(parsed(value), Err(error), "{value:?}");
        }
        assert_eq!(parsed(&"a".repeat(1025)), Err(InvalidSubdir::TooLong));
        assert!(parsed(&"a".repeat(1024)).is_ok());
    }

    #[test]
    fn arguments_drop_one_trailing_slash_only() {
        let normalized = |value| WorkspaceSubdir::from_argument(value).map(String::from);
        assert_eq!(normalized("services/api/").as_deref(), Ok("services/api"));
        assert_eq!(normalized("services/api").as_deref(), Ok("services/api"));
        assert_eq!(normalized("api//"), Err(InvalidSubdir::EmptyComponent));
        assert_eq!(normalized("/"), Err(InvalidSubdir::Absolute));
        assert_eq!(normalized(""), Err(InvalidSubdir::Empty));
    }

    #[test]
    fn serializes_as_the_stored_string_and_validates_on_load() -> anyhow::Result<()> {
        let subdir: WorkspaceSubdir = serde_json::from_str(r#""services/api""#)?;
        assert_eq!(subdir.components().collect::<Vec<_>>(), ["services", "api"]);
        assert_eq!(serde_json::to_string(&subdir)?, r#""services/api""#);
        assert!(serde_json::from_str::<WorkspaceSubdir>(r#""../escape""#).is_err());
        assert!(serde_json::from_str::<WorkspaceSubdir>(r#""api/""#).is_err());
        Ok(())
    }
}
