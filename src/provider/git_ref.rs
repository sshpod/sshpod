//! Validate Git refs before they reach a provider's clone script.
//!
//! The checks port Git's `check_refname_format` byte for byte so a ref the
//! client accepts is the ref `git check-ref-format` accepts on the provider,
//! which repeats the check as the authoritative backstop.

use anyhow::{Result, ensure};

/// Accept a full commit ID, a `refs/` name, or a short branch or tag name.
///
/// A short name is checked as `refs/heads/<name>`, as the clone script does.
/// A validated `refs/` name cannot be read as a refspec: Git rejects `:`, `*`,
/// and `^`, and the prefix keeps a leading `+` out.
pub(crate) fn validate_git_ref(reference: &str) -> Result<()> {
    // Git reads a bare `@` as `HEAD`.
    let valid = reference != "@"
        && !reference.starts_with('-')
        && (is_commit_id(reference)
            || if reference.starts_with("refs/") {
                is_refname(reference.as_bytes())
            } else {
                is_refname(format!("refs/heads/{reference}").as_bytes())
            });
    ensure!(
        valid,
        "invalid Git ref {reference:?}; use a branch, tag, full commit ID, or a fully qualified ref such as refs/pull/1/head"
    );
    Ok(())
}

/// Whether the text is a full SHA-1 or SHA-256 object name.
pub(crate) fn is_commit_id(reference: &str) -> bool {
    matches!(reference.len(), 40 | 64) && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Git's rules for a ref name with at least two components.
fn is_refname(name: &[u8]) -> bool {
    !name.ends_with(b".")
        && name.split(|&byte| byte == b'/').count() >= 2
        && name.split(|&byte| byte == b'/').all(is_component)
}

fn is_component(component: &[u8]) -> bool {
    !component.is_empty()
        && !component.starts_with(b".")
        && !component.ends_with(b".lock")
        && !component
            .windows(2)
            .any(|pair| pair == b".." || pair == b"@{")
        && !component.iter().any(|&byte| {
            byte < 0x20
                || byte == 0x7f
                || matches!(byte, b' ' | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\')
        })
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// Names Git rejects; the client must reject them too.
    const REJECTED: &[&str] = &[
        "refs/../x",
        "refs/heads/a..b",
        "refs/heads/.hidden",
        "refs/heads/topic.lock",
        "refs/heads/topic.",
        "refs/heads/a b",
        "refs/heads/a~1",
        "refs/heads/a^",
        "refs/heads/a:b",
        "refs/heads/a?",
        "refs/heads/a*",
        "refs/heads/a[b",
        "refs/heads/a\\b",
        "refs/heads/a@{1}",
        "refs/heads/a\tb",
        "refs/heads/a\u{7f}b",
        "refs/heads//a",
        "refs/heads/a/",
        "refs/",
        "/refs/heads/a",
        "@",
        "refs",
    ];

    /// Unusual names Git accepts; the client must not be stricter.
    const ACCEPTED: &[&str] = &[
        "refs/pull/1/head",
        "refs/merge-requests/7/head",
        "refs/pull/+1/head",
        "refs/heads/feature+wip",
        "refs/heads/@",
        "refs/heads/a@b",
        "refs/heads/TOPIC.LOCK",
        "refs/heads/café",
        "refs/heads/a\u{85}b",
        "refs/heads/a\u{a0}b",
        "refs/heads/a.b",
    ];

    fn git_accepts(name: &str) -> Result<bool> {
        let status = Command::new("git")
            .args(["check-ref-format", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        Ok(status.success())
    }

    #[test]
    fn agrees_with_git_check_ref_format() -> Result<()> {
        for name in REJECTED {
            assert!(!git_accepts(name)?, "git accepts {name:?}");
            assert!(!is_refname(name.as_bytes()), "client accepts {name:?}");
        }
        for name in ACCEPTED {
            assert!(git_accepts(name)?, "git rejects {name:?}");
            assert!(is_refname(name.as_bytes()), "client rejects {name:?}");
        }
        Ok(())
    }

    #[test]
    fn accepts_requested_refs_in_every_supported_form() -> Result<()> {
        for reference in [
            "topic",
            "feature/café",
            "feature+wip",
            // Short names only reach `clone --branch`, never a fetch refspec.
            "+refs/pull/1/head",
            "v1.0.0",
            "refs/heads/topic",
            "refs/tags/v1.0.0",
            "refs/pull/123/head",
            "refs/merge-requests/7/head",
            &"a".repeat(40),
            &"0123456789abcdef".repeat(4),
        ] {
            validate_git_ref(reference)?;
        }
        Ok(())
    }

    #[test]
    fn rejects_requested_refs_that_could_become_options_or_refspecs() {
        for reference in [
            "",
            "-bad",
            "--upload-pack=x",
            "refs/../x",
            "../bad",
            "line\nbreak",
            "nul\0byte",
            "refs/pull/1/head:refs/heads/main",
            "refs/pull/*/head",
            "^refs/pull/1/head",
            "refs/heads/",
            "topic.lock",
            "with space",
            "@",
        ] {
            assert!(validate_git_ref(reference).is_err(), "{reference:?}");
        }
    }

    #[test]
    fn rejects_only_ascii_control_bytes_not_unicode_controls() -> Result<()> {
        // U+0085 is a Unicode control character but its UTF-8 bytes are
        // >= 0x80, which Git accepts.
        for reference in ["a\u{85}b", "refs/heads/a\u{85}b"] {
            validate_git_ref(reference)?;
        }
        for reference in [
            "a\u{1}b",
            "refs/heads/a\u{1}b",
            "a\u{7f}b",
            "refs/heads/a\u{7f}b",
        ] {
            assert!(validate_git_ref(reference).is_err(), "{reference:?}");
        }
        Ok(())
    }

    #[test]
    fn treats_only_full_length_hex_as_a_commit_id() {
        assert!(is_commit_id(&"A".repeat(40)));
        assert!(is_commit_id(&"f".repeat(64)));
        assert!(!is_commit_id(&"f".repeat(39)));
        assert!(!is_commit_id(&"g".repeat(40)));
    }
}
