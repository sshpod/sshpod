//! Derive the provider-side names of a workspace target.
//!
//! Workspace and provider names may contain dots, underscores, and hyphens,
//! so the original readable derivation maps distinct targets to the same
//! container name or checkout directory (`a.b` and `a-b`, or `a-b`/`c` and
//! `a`/`b-c`). New bindings add a hash of the exact pair. The dot before the
//! hash never appears in a legacy derivation, so the two schemes never yield
//! the same name. Bindings created by earlier releases keep their legacy names.

use std::fmt::Write;

use anyhow::Result;
use sha2::{Digest, Sha256};

/// Domain separator for the name hash; changing it renames every new target.
const HASH_DOMAIN: &str = "sshpod-name-v2";
const READABLE_BYTES: usize = 15;
const HASH_HEX_CHARACTERS: usize = 24;

pub(crate) fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The container name used by releases before unambiguous naming.
pub(crate) fn legacy_container_name(workspace: &str, provider: &str) -> String {
    format!("sshpod-{}", legacy_checkout_leaf(workspace, provider))
}

/// The SSH checkout directory name used by releases before unambiguous naming.
pub(crate) fn legacy_checkout_leaf(workspace: &str, provider: &str) -> String {
    format!("{}-{}", sanitize(workspace), sanitize(provider))
}

/// The container name for a target created by this release.
pub(crate) fn hashed_container_name(workspace: &str, provider: &str) -> Result<String> {
    Ok(format!(
        "sshpod-{}",
        hashed_checkout_leaf(workspace, provider)?
    ))
}

/// The managed Git checkout directory name for a target created by this release.
pub(crate) fn hashed_checkout_leaf(workspace: &str, provider: &str) -> Result<String> {
    Ok(format!(
        "{}-{}.{}",
        readable(workspace),
        readable(provider),
        name_hash(workspace, provider)?
    ))
}

/// Whether a recorded container name is one this exact pair can own.
pub(crate) fn is_container_name_for(name: &str, workspace: &str, provider: &str) -> Result<bool> {
    Ok(name == legacy_container_name(workspace, provider)
        || name == hashed_container_name(workspace, provider)?)
}

/// Whether a recorded checkout leaf is one this exact pair can own.
pub(crate) fn is_checkout_leaf_for(leaf: &str, workspace: &str, provider: &str) -> Result<bool> {
    Ok(leaf == legacy_checkout_leaf(workspace, provider)
        || leaf == hashed_checkout_leaf(workspace, provider)?)
}

fn readable(value: &str) -> String {
    // Validated names are ASCII, so the sanitizer output is one byte per
    // character and this never splits a character.
    sanitize(value).chars().take(READABLE_BYTES).collect()
}

fn name_hash(workspace: &str, provider: &str) -> Result<String> {
    // The JSON array keeps the boundary between the two names unambiguous.
    let input = serde_json::to_vec(&[HASH_DOMAIN, workspace, provider])?;
    let mut hex = String::with_capacity(HASH_HEX_CHARACTERS);
    for byte in Sha256::digest(input).iter().take(HASH_HEX_CHARACTERS / 2) {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_input_is_the_compact_json_triple() -> Result<()> {
        assert_eq!(
            serde_json::to_vec(&[HASH_DOMAIN, "a.b", "local"])?,
            br#"["sshpod-name-v2","a.b","local"]"#
        );
        assert_eq!(name_hash("a.b", "local")?, "f0df0f1137235aaf3b953fb2");
        Ok(())
    }

    #[test]
    fn derives_pinned_hashed_names() -> Result<()> {
        for (workspace, provider, container, leaf) in [
            (
                "demo",
                "local",
                "sshpod-demo-local.b8dff01dc8048b386b299c74",
                "demo-local.b8dff01dc8048b386b299c74",
            ),
            (
                "my.workspace",
                "sand_box",
                "sshpod-my-workspace-sand_box.b77bb43acbf3c02f2cdbf8ee",
                "my-workspace-sand_box.b77bb43acbf3c02f2cdbf8ee",
            ),
        ] {
            assert_eq!(hashed_container_name(workspace, provider)?, container);
            assert_eq!(hashed_checkout_leaf(workspace, provider)?, leaf);
        }
        Ok(())
    }

    #[test]
    fn maximum_length_names_keep_fifteen_readable_bytes() -> Result<()> {
        let workspace = "w".repeat(48);
        let provider = "p".repeat(48);
        let container = hashed_container_name(&workspace, &provider)?;
        assert_eq!(
            container,
            "sshpod-wwwwwwwwwwwwwww-ppppppppppppppp.17ab454f33bfcf55a51346bf"
        );
        assert_eq!(container.len(), 63);
        let leaf = hashed_checkout_leaf(&workspace, &provider)?;
        assert_eq!(
            leaf,
            "wwwwwwwwwwwwwww-ppppppppppppppp.17ab454f33bfcf55a51346bf"
        );
        assert_eq!(leaf.len(), 56);
        let other = format!("{}x", "w".repeat(47));
        assert_ne!(hashed_container_name(&other, &provider)?, container);
        Ok(())
    }

    #[test]
    fn issue_collision_examples_get_distinct_names() -> Result<()> {
        for (first, second) in [
            (("a.b", "local"), ("a-b", "local")),
            (("a-b", "c"), ("a", "b-c")),
        ] {
            assert_eq!(
                legacy_container_name(first.0, first.1),
                legacy_container_name(second.0, second.1)
            );
            assert_eq!(
                legacy_checkout_leaf(first.0, first.1),
                legacy_checkout_leaf(second.0, second.1)
            );
            assert_ne!(
                hashed_container_name(first.0, first.1)?,
                hashed_container_name(second.0, second.1)?
            );
            assert_ne!(
                hashed_checkout_leaf(first.0, first.1)?,
                hashed_checkout_leaf(second.0, second.1)?
            );
        }
        assert_eq!(
            hashed_container_name("a.b", "local")?,
            "sshpod-a-b-local.f0df0f1137235aaf3b953fb2"
        );
        assert_eq!(
            hashed_container_name("a-b", "local")?,
            "sshpod-a-b-local.8f1c8d60bf4b10a064738d58"
        );
        assert_eq!(
            hashed_checkout_leaf("a-b", "c")?,
            "a-b-c.c15f06ad05a52fcc6f212c87"
        );
        assert_eq!(
            hashed_checkout_leaf("a", "b-c")?,
            "a-b-c.bb21e5a2ca411669a06889cc"
        );
        Ok(())
    }

    #[test]
    fn legacy_derivation_is_unchanged() {
        assert_eq!(
            legacy_container_name("My.Workspace", "sand_box"),
            "sshpod-my-workspace-sand_box"
        );
        assert_eq!(
            legacy_checkout_leaf("my.workspace", "sand_box"),
            "my-workspace-sand_box"
        );
        let long = "a".repeat(48);
        assert_eq!(
            legacy_container_name(&long, &long),
            format!("sshpod-{long}-{long}")
        );
    }

    #[test]
    fn recorded_names_must_belong_to_the_exact_pair() -> Result<()> {
        let hashed = hashed_container_name("a.b", "local")?;
        assert!(is_container_name_for("sshpod-a-b-local", "a.b", "local")?);
        assert!(is_container_name_for(&hashed, "a.b", "local")?);
        assert!(!is_container_name_for(&hashed, "a-b", "local")?);
        for other in [
            "",
            "sshpod-a-b-local.",
            "sshpod-other",
            "sshpod-a-b-local.f0df0f1137235aaf3b953fb3",
            "SSHPOD-A-B-LOCAL",
            "../sshpod-a-b-local",
        ] {
            assert!(!is_container_name_for(other, "a.b", "local")?, "{other}");
        }
        let leaf = hashed_checkout_leaf("a.b", "local")?;
        assert!(is_checkout_leaf_for("a-b-local", "a.b", "local")?);
        assert!(is_checkout_leaf_for(&leaf, "a.b", "local")?);
        assert!(!is_checkout_leaf_for(&leaf, "a-b", "local")?);
        for other in ["", "a-b-local/..", "/a-b-local", &hashed] {
            assert!(!is_checkout_leaf_for(other, "a.b", "local")?, "{other}");
        }
        Ok(())
    }
}
