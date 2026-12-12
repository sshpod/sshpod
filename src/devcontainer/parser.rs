use std::path::Path;

use jsonc_parser::ParseOptions;

use super::{
    discovery::ConfigCandidate,
    error::DevContainerError,
    model::{ConfigOrigin, ParsedDevContainer, RawDevContainer},
};

pub(super) const JSONC_OPTIONS: ParseOptions = ParseOptions {
    allow_comments: true,
    allow_loose_object_property_names: false,
    allow_trailing_commas: false,
    allow_missing_commas: false,
    allow_single_quoted_strings: false,
    allow_hexadecimal_numbers: false,
    allow_unary_plus_numbers: false,
    allow_bare_decimal_point_numbers: false,
    allow_extended_string_escapes: false,
    allow_non_finite_numbers: false,
};

pub fn load(path: &Path) -> Result<ParsedDevContainer, DevContainerError> {
    let path = absolute_path(path)?;
    let contents = super::read_local(&path)?;
    parse_bytes(ConfigOrigin::from_path(path, None), &contents)
}

/// Parse a candidate returned by [`super::discover`], retaining its workspace origin.
///
/// # Errors
///
/// Reads at most 1 MiB from a regular file without following its final symlink.
/// Returns an I/O error when that bound or file requirement fails, or a parse error for
/// invalid UTF-8, JSONC syntax, or known-property types.
pub fn load_candidate(
    candidate: &ConfigCandidate,
) -> Result<ParsedDevContainer, DevContainerError> {
    let contents = super::read_local(&candidate.path)?;
    parse_bytes(
        ConfigOrigin::from_path(
            candidate.path.clone(),
            Some(candidate.workspace_root.clone()),
        ),
        &contents,
    )
}

/// Parse JSONC bytes using the supplied path and workspace context.
///
/// # Errors
///
/// Returns a parse error for invalid UTF-8, invalid JSONC, or a malformed known
/// Dev Container property.
pub fn parse_bytes(
    origin: ConfigOrigin,
    contents: &[u8],
) -> Result<ParsedDevContainer, DevContainerError> {
    parse_located(origin, contents).map_err(|failure| failure.error)
}

/// Where parsing stopped, without any of the document's text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ParseLocation {
    /// One-based line and column of the JSONC text.
    Text { line: usize, column: usize },
    /// Zero-based offset of the first byte that is not UTF-8.
    Byte(usize),
}

/// A [`DevContainerError::Parse`] and where in the document it occurred.
#[derive(Debug)]
pub(crate) struct LocatedParseError {
    pub(crate) error: DevContainerError,
    pub(crate) location: ParseLocation,
}

/// [`parse_bytes`], reporting where a parse failure occurred.
pub(crate) fn parse_located(
    origin: ConfigOrigin,
    contents: &[u8],
) -> Result<ParsedDevContainer, LocatedParseError> {
    let failure = |message: String, location| LocatedParseError {
        error: DevContainerError::Parse {
            path: origin.config_path.clone(),
            message,
        },
        location,
    };
    let text = std::str::from_utf8(contents).map_err(|error| {
        failure(
            format!("configuration is not UTF-8: {error}"),
            ParseLocation::Byte(error.valid_up_to()),
        )
    })?;
    let document =
        super::jsonc::from_str::<RawDevContainer>(text, &JSONC_OPTIONS).map_err(|error| {
            let (line, column) = error.position();
            let location = ParseLocation::Text { line, column };
            failure(error.to_string(), location)
        })?;
    Ok(ParsedDevContainer { origin, document })
}

fn absolute_path(path: &Path) -> Result<std::path::PathBuf, DevContainerError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let directory = std::env::current_dir().map_err(|source| DevContainerError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(directory.join(path))
}
