//! Keep environment values out of Podman's process arguments.
//!
//! Values travel in a private `--env-file`. Podman splits each line at the
//! first `=` and keeps the rest verbatim: `#`, surrounding whitespace, quotes,
//! further `=`, and `$` survive unchanged (verified on Podman 5.4.2). Names
//! are validated earlier, so no line becomes a comment. Only a value the line
//! format cannot hold (a line break or NUL), a value over 32 KiB, or a line
//! over Podman's scanner limit remains a `--env NAME=VALUE` argument, and
//! sshpod names the variable in a warning.

use std::collections::BTreeMap;

use crate::progress::{self, Level};

/// The largest value sshpod writes to the file.
const VALUE_LIMIT: usize = 32 * 1024;

/// Podman scans the file line by line and rejects a line that, with its
/// newline, exceeds 64 KiB.
const LINE_LIMIT: usize = 64 * 1024;

pub(super) const OPTION: &str = "--env-file";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Delivery {
    /// A private file whose path the provider executor inserts.
    File,
    /// Process arguments: the documented residual for interactive SSH sessions.
    Arguments,
}

/// The environment of one Podman invocation. Deliberately not `Debug`.
#[derive(Default)]
pub(super) struct EnvironmentArgs {
    /// `NAME=VALUE` lines for the private file.
    pub(super) file: String,
    /// `--env NAME=VALUE` arguments for values the file cannot carry.
    pub(super) exposed: Vec<String>,
}

impl EnvironmentArgs {
    /// Split one final, deduplicated map. Names are unique, so the file and
    /// the arguments never compete and today's precedence is unchanged.
    pub(super) fn new<'a>(
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
        delivery: Delivery,
    ) -> Self {
        let mut result = Self::default();
        for (name, value) in entries {
            if delivery == Delivery::File && !exposed(name, value) {
                result.file.reserve(name.len() + value.len() + 2);
                result.file.push_str(name);
                result.file.push('=');
                result.file.push_str(value);
                result.file.push('\n');
            } else {
                result
                    .exposed
                    .extend(["--env".to_owned(), format!("{name}={value}")]);
            }
        }
        result
    }
}

/// Variables with a value. Unset (`None`) entries use the in-container
/// `env -u` path instead.
pub(crate) fn assigned(
    environment: &BTreeMap<String, Option<String>>,
) -> impl Iterator<Item = (&str, &str)> {
    environment
        .iter()
        .filter_map(|(name, value)| value.as_deref().map(|value| (name.as_str(), value)))
}

/// Name every variable whose value must stay visible in process arguments.
/// The warning never contains a value.
pub(crate) fn warn_exposed<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) {
    for (name, value) in entries {
        if exposed(name, value) {
            progress::emit(
                Level::Warn,
                format_args!(
                    "{} contains a line break or NUL or is too long; its value is visible in process arguments",
                    name.escape_default()
                ),
            );
        }
    }
}

/// Whether a variable travels in the private file rather than in arguments.
pub(crate) fn fits_private_file(name: &str, value: &str) -> bool {
    !exposed(name, value)
}

/// The size of the private file [`EnvironmentArgs::new`] writes for `entries`
/// with [`Delivery::File`].
pub(super) fn file_len<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> usize {
    entries
        .into_iter()
        .filter(|(name, value)| !exposed(name, value))
        .map(|(name, value)| name.len() + value.len() + 2)
        .sum()
}

fn exposed(name: &str, value: &str) -> bool {
    // `NAME=VALUE\n`
    value.contains(['\n', '\r', '\0'])
        || value.len() > VALUE_LIMIT
        || name.len() + value.len() + 2 > LINE_LIMIT
}

#[cfg(test)]
mod tests {
    use super::{Delivery, EnvironmentArgs, LINE_LIMIT, VALUE_LIMIT, file_len};

    #[test]
    fn writes_portable_values_to_the_file_and_nothing_to_arguments() {
        let fits = "x".repeat(VALUE_LIMIT);
        let entries = [
            ("ASSIGNMENT", "a=b=c"),
            ("QUOTES", "it's \"quoted\""),
            ("UNICODE", "caf\u{e9} \u{2603}"),
            ("EMPTY", ""),
            ("INNER", "two  spaces\tand tab"),
            ("DOLLAR", "$HOME ${X} `x`"),
            ("HASH", "#start"),
            ("FRAGMENT", "a#b"),
            ("COMMENT", "a #b"),
            ("LEADING", " lead"),
            ("TRAILING", "trail "),
            ("DOUBLE", "\"dq\""),
            ("SINGLE", "'sq'"),
            ("BACKTICK", "`bt`"),
            ("dotted.name-1%", "value"),
            ("NAME:COLON", "value"),
            ("N\u{e9}", "value"),
            ("FITS", fits.as_str()),
        ];
        let environment = EnvironmentArgs::new(entries, Delivery::File);
        assert_eq!(environment.exposed, Vec::<String>::new());
        let parsed = environment
            .file
            .lines()
            .map(|line| line.split_once('='))
            .collect::<Option<Vec<_>>>();
        assert_eq!(parsed.as_deref(), Some(entries.as_slice()));
        assert!(environment.file.ends_with('\n'));
    }

    #[test]
    fn keeps_values_the_line_format_cannot_hold_in_arguments() {
        let long = "x".repeat(VALUE_LIMIT + 1);
        for (name, value) in [
            ("LINE", "a\nb"),
            ("RETURN", "a\r"),
            ("NUL", "a\0b"),
            ("LONG", long.as_str()),
        ] {
            let environment = EnvironmentArgs::new([(name, value)], Delivery::File);
            assert_eq!(environment.file, "", "{name}");
            assert_eq!(
                environment.exposed,
                ["--env".to_owned(), format!("{name}={value}")]
            );
        }
    }

    #[test]
    fn limits_the_value_to_32_kib_and_the_line_to_podmans_scanner() {
        let short = "S";
        // With this name, a line with a 32 KiB value would reach 64 KiB + 1.
        let long = "L".repeat(LINE_LIMIT - VALUE_LIMIT - 1);
        for (name, size, in_file) in [
            (short, VALUE_LIMIT - 1, true),
            (short, VALUE_LIMIT, true),
            (short, VALUE_LIMIT + 1, false),
            (long.as_str(), VALUE_LIMIT - 1, true),
            (long.as_str(), VALUE_LIMIT, false),
            (long.as_str(), VALUE_LIMIT + 1, false),
        ] {
            let value = "v".repeat(size);
            let environment = EnvironmentArgs::new([(name, value.as_str())], Delivery::File);
            assert_eq!(
                environment.file.is_empty(),
                !in_file,
                "{} {size}",
                name.len()
            );
            assert!(environment.file.len() <= LINE_LIMIT);
            assert_eq!(
                environment.exposed.is_empty(),
                in_file,
                "{} {size}",
                name.len()
            );
        }
    }

    #[test]
    fn file_len_matches_the_file_that_is_written() {
        let long = "x".repeat(VALUE_LIMIT + 1);
        let entries = [
            ("A", "1"),
            ("EMPTY", ""),
            ("LINE", "a\nb"),
            ("LONG", long.as_str()),
            ("UNICODE", "caf\u{e9}"),
        ];
        assert_eq!(
            file_len(entries),
            EnvironmentArgs::new(entries, Delivery::File).file.len()
        );
    }

    #[test]
    fn argument_delivery_keeps_every_value_in_arguments() {
        let environment =
            EnvironmentArgs::new([("A", "1"), ("B", "two words")], Delivery::Arguments);
        assert_eq!(environment.file, "");
        assert_eq!(
            environment.exposed,
            ["--env", "A=1", "--env", "B=two words"]
        );
    }
}
