//! Bounded terminal-safe display of repository-controlled paths and properties.

/// Longest escaped field, in bytes.
const SUMMARY_FIELD_LIMIT: usize = 120;

/// Quote `value` with control, format, and quote characters escaped, so a
/// summary cannot drive the terminal. At most [`SUMMARY_FIELD_LIMIT`] bytes
/// of escaped text are kept; a longer value ends in `...` after its quote.
pub(crate) fn bounded_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(SUMMARY_FIELD_LIMIT + 5);
    quoted.push('"');
    for character in value.chars() {
        let escaped = character.escape_debug();
        if quoted.len() - 1 + escaped.clone().map(char::len_utf8).sum::<usize>()
            > SUMMARY_FIELD_LIMIT
        {
            quoted.push_str("\"...");
            return quoted;
        }
        quoted.extend(escaped);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::{SUMMARY_FIELD_LIMIT, bounded_quote};

    #[test]
    fn quoted_fields_are_escaped_and_bounded_after_escaping() {
        for prefix in [SUMMARY_FIELD_LIMIT - 4, SUMMARY_FIELD_LIMIT - 3] {
            let value = format!("{}🦀", "a".repeat(prefix));
            let quoted = bounded_quote(&value);
            assert_eq!(quoted.contains('🦀'), prefix == SUMMARY_FIELD_LIMIT - 4);
            assert!(quoted.len() <= SUMMARY_FIELD_LIMIT + 5);
        }
        let nested = format!(
            ".devcontainer/{}\x1b[2J\u{9b}/devcontainer.json",
            "λ".repeat(200)
        );
        for value in [nested, "\u{202e}".repeat(200), "\n".repeat(200)] {
            let quoted = bounded_quote(&value);
            assert!(
                quoted.len() <= SUMMARY_FIELD_LIMIT + "\"\"...".len(),
                "{quoted}"
            );
            assert!(quoted.ends_with("\"..."), "{quoted}");
            assert!(
                !quoted.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{quoted:?}"
            );
        }
        assert_eq!(
            bounded_quote(&"\u{202e}".repeat(200)),
            format!("\"{}\"...", "\\u{202e}".repeat(SUMMARY_FIELD_LIMIT / 8))
        );
        assert_eq!(bounded_quote("a\"b"), r#""a\"b""#);
    }
}
