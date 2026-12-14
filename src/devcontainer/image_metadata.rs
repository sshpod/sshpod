//! Image labels are session defaults, not project documents.
use std::{collections::BTreeSet, fmt};

use serde_json::Value;

mod defaults;
pub(crate) use defaults::{DefaultsRecord, ImageDefaults, recorded_defaults};

pub(crate) const LABEL_LIMIT: usize = 64 * 1024;
pub(super) const ENTRY_LIMIT: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImageMetadataError {
    MalformedJson {
        line: usize,
        column: usize,
    },
    InvalidShape {
        index: usize,
    },
    TooLarge,
    TooManyEntries,
    InvalidUser {
        index: usize,
        property: &'static str,
    },
    InvalidProperty {
        index: usize,
        property: &'static str,
    },
}

impl fmt::Display for ImageMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedJson { line, column } => write!(
                f,
                "invalid JSON in devcontainer.metadata at line {line} column {column}"
            ),
            Self::InvalidShape { index } => {
                write!(f, "devcontainer.metadata entry {index} must be an object")
            }
            Self::TooLarge => f.write_str("devcontainer.metadata exceeds 64 KiB"),
            Self::TooManyEntries => f.write_str("devcontainer.metadata exceeds 128 entries"),
            Self::InvalidUser { index, property } | Self::InvalidProperty { index, property } => {
                write!(f, "invalid devcontainer.metadata entry {index} {property}")
            }
        }
    }
}

impl std::error::Error for ImageMetadataError {}

#[derive(Default)]
pub(crate) struct ImageMetadata {
    pub(crate) remote_user: Option<String>,
    pub(crate) defaults: ImageDefaults,
    ignored: BTreeSet<String>,
    feature: BTreeSet<String>,
    /// The label bytes, which Feature attribution reparses rejecting
    /// repeated keys this lenient reading would merge.
    label: Option<Vec<u8>>,
    entries: usize,
    pub(crate) feature_environment_digest: Option<String>,
}

impl ImageMetadata {
    pub(crate) fn parse(label: Option<&[u8]>) -> Result<Self, ImageMetadataError> {
        Self::parse_prefix(label, None)
    }

    fn parse_prefix(
        label: Option<&[u8]>,
        count: Option<usize>,
    ) -> Result<Self, ImageMetadataError> {
        let mut metadata = Self::default();
        let Some(label) = label else {
            return Ok(metadata);
        };
        if label.len() > LABEL_LIMIT {
            return Err(ImageMetadataError::TooLarge);
        }
        let root: Value =
            serde_json::from_slice(label).map_err(|error| ImageMetadataError::MalformedJson {
                line: error.line(),
                column: error.column(),
            })?;
        let entries = root
            .as_array()
            .map_or_else(|| std::slice::from_ref(&root), Vec::as_slice);
        if entries.len() > ENTRY_LIMIT {
            return Err(ImageMetadataError::TooManyEntries);
        }
        let entries = entries.get(..count.unwrap_or(entries.len())).ok_or(
            ImageMetadataError::InvalidShape {
                index: entries.len(),
            },
        )?;
        metadata.entries = entries.len();
        for (index, entry) in entries.iter().enumerate() {
            let object = entry
                .as_object()
                .ok_or(ImageMetadataError::InvalidShape { index })?;
            if object.contains_key("id") {
                metadata.feature.extend(object.keys().cloned());
                continue;
            }
            for (key, value) in object {
                if key == "remoteUser" {
                    let user = value.as_str().filter(|s| valid_user(s)).ok_or(
                        ImageMetadataError::InvalidUser {
                            index,
                            property: "remoteUser",
                        },
                    )?;
                    metadata.remote_user = Some(user.to_owned());
                } else if !metadata.defaults.apply(index, key, value)? {
                    metadata.ignored.insert(key.clone());
                }
            }
        }
        metadata.label = Some(label.to_vec());
        Ok(metadata)
    }

    pub(crate) fn defaults_record(&self) -> anyhow::Result<Option<DefaultsRecord>> {
        self.defaults
            .record(self.entries, self.feature_environment_digest.as_deref())
    }

    pub(crate) fn label(&self) -> Option<&[u8]> {
        self.label.as_deref()
    }

    pub(crate) fn report(&self, project_user: Option<&str>, recorded: Option<&str>) -> Vec<String> {
        let mut lines = Vec::new();
        let mut ignored = self.ignored.clone();
        if let (Some(user), "image metadata") = effective_user(project_user, recorded) {
            lines.push(format!("Applied from image metadata: remoteUser={user}"));
        } else if self.remote_user.is_some() {
            ignored.insert("remoteUser".into());
        }
        let defaults = self.defaults.properties();
        if !defaults.is_empty() {
            lines.push(format!("Image metadata defaults: {}", defaults.join(", ")));
        }
        for (prefix, names) in [
            ("Not applied from image metadata", &ignored),
            ("Feature metadata (not applied)", &self.feature),
        ] {
            if !names.is_empty() {
                let mut shown: Vec<_> = names
                    .iter()
                    .take(32)
                    .map(|name| display_name(name))
                    .collect();
                if names.len() > 32 {
                    shown.push(format!("and {} more", names.len() - 32));
                }
                lines.push(format!("{prefix}: {}", shown.join(", ")));
            }
        }
        lines
    }
}

/// Quote and escape repository-controlled text, bounded to 64 characters.
pub(crate) fn display_name(name: &str) -> String {
    let mut shown = String::from("\"");
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        let escaped = ch.escape_default();
        // Exclude the opening quote; leave room for the marker without splitting an escape.
        if shown.len() - 1 + escaped.len() + usize::from(chars.peek().is_some()) > 64 {
            shown.push('…');
            break;
        }
        shown.extend(escaped);
    }
    shown.push('"');
    shown
}

pub(super) fn valid_environment_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['=', '\0', '\n', '\r'])
}

fn valid_user(user: &str) -> bool {
    if user.is_empty() || user.len() > 256 || user.starts_with('-') {
        return false;
    }
    if let Some((uid, gid)) = user.split_once(':') {
        return [uid, gid]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    }
    user.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// An empty authenticated record is distinct from a legacy container.
pub(crate) fn recorded_user<'a>(manifest: &'a str, fingerprint: &str) -> Option<&'a str> {
    if manifest.len() > 512 || manifest.chars().any(char::is_control) || fingerprint.is_empty() {
        return None;
    }
    let user = manifest
        .strip_prefix("v1:")?
        .strip_prefix(fingerprint)?
        .strip_prefix(':')?;
    (user.is_empty() || valid_user(user)).then_some(user)
}

pub(crate) fn effective_user<'a>(
    project: Option<&'a str>,
    recorded: Option<&'a str>,
) -> (Option<&'a str>, &'static str) {
    if let Some(user) = project {
        (Some(user), "project")
    } else if let Some(user) = recorded.filter(|s| !s.is_empty()) {
        (Some(user), "image metadata")
    } else {
        (None, "default")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};
    use serde_json::json;

    #[test]
    fn rejects_bad_shape_encoding_and_overflow() -> Result<()> {
        for label in [None, Some(b"{}".as_slice()), Some(b"[]")] {
            assert_eq!(
                ImageMetadata::parse(label)?.report(None, None),
                Vec::<String>::new()
            );
        }
        let oversized = vec![b' '; 64 * 1024 + 1];
        let entries = serde_json::to_vec(&vec![json!({}); 129])?;
        for (label, expected) in [
            (
                b"{\n secret".as_slice(),
                ImageMetadataError::MalformedJson { line: 2, column: 2 },
            ),
            (
                br#"[{},"secret"]"#,
                ImageMetadataError::InvalidShape { index: 1 },
            ),
            (&oversized, ImageMetadataError::TooLarge),
            (&entries, ImageMetadataError::TooManyEntries),
        ] {
            let error = ImageMetadata::parse(Some(label))
                .err()
                .context("accepted invalid label")?;
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("secret"));
        }
        for label in [
            b"".as_slice(),
            b"42",
            b"[{},false]",
            b"{/* secret */}",
            b"{\"\xff\":0}",
            &oversized,
            &entries,
        ] {
            let err = ImageMetadata::parse(Some(label))
                .err()
                .context("expected invalid label")?;
            assert!(err.to_string().contains("devcontainer.metadata"));
            assert!(!err.to_string().contains("secret"));
        }
        Ok(())
    }

    #[test]
    fn validates_image_user_without_reporting_its_value() -> Result<()> {
        for value in [
            json!(""),
            json!("-option"),
            json!("bad\nuser"),
            json!("${localEnv:USER}"),
            json!("u".repeat(257)),
            json!("name:group"),
            json!("secret:group"),
            json!("1:"),
            json!(23),
        ] {
            let label = serde_json::to_vec(&json!([{}, {"remoteUser":value}]))?;
            let err = ImageMetadata::parse(Some(&label))
                .err()
                .context("expected invalid user")?;
            assert_eq!(
                err,
                ImageMetadataError::InvalidUser {
                    index: 1,
                    property: "remoteUser"
                }
            );
            assert_eq!(
                err.to_string(),
                "invalid devcontainer.metadata entry 1 remoteUser"
            );
        }
        let metadata =
            ImageMetadata::parse(Some(br#"{"remoteUser":"first","remoteUser":"1000:1001"}"#))?;
        assert_eq!(metadata.remote_user.as_deref(), Some("1000:1001"));
        Ok(())
    }

    #[test]
    fn orders_base_entries_and_isolates_feature_entries() -> Result<()> {
        let meta = ImageMetadata::parse(Some(
            br#"[{"remoteUser":"one"},{"remoteUser":"two"},{"id":null,"remoteUser":false}]"#,
        ))?;
        assert_eq!(meta.remote_user.as_deref(), Some("two"));
        let report = meta.report(None, meta.remote_user.as_deref());
        assert!(
            report
                .iter()
                .any(|line| line == "Applied from image metadata: remoteUser=two")
        );
        assert!(
            report
                .iter()
                .any(|line| line == "Feature metadata (not applied): \"id\", \"remoteUser\"")
        );
        assert!(
            !meta
                .report(Some("project"), meta.remote_user.as_deref())
                .iter()
                .any(|line| line.contains("UID alignment"))
        );
        assert_eq!(
            effective_user(Some("project"), meta.remote_user.as_deref()),
            (Some("project"), "project")
        );
        Ok(())
    }

    #[test]
    fn reports_an_unrecorded_image_user_as_not_applied() -> Result<()> {
        let metadata = ImageMetadata::parse(Some(br#"{"remoteUser":"image-user"}"#))?;
        for record in [None, Some("")] {
            assert_eq!(effective_user(None, record), (None, "default"));
            assert_eq!(
                metadata.report(None, record),
                [r#"Not applied from image metadata: "remoteUser""#]
            );
        }
        Ok(())
    }

    #[test]
    fn records_only_base_defaults_and_rejects_changes() -> Result<()> {
        let label = json!([
            {"containerUser":"first","containerEnv":{"A":"original","B":"kept"},"remoteEnv":{"A":"old"}},
            {"id":"inherited-feature","containerUser":false,"remoteEnv":{"A":"ignored"}},
            {"containerUser":"42:43","containerEnv":{"A":"last"},"remoteEnv":{"A":null},"userEnvProbe":"none"}
        ]);
        let metadata = ImageMetadata::parse(Some(&serde_json::to_vec(&label)?))?;
        let record = metadata
            .defaults_record()?
            .context("missing defaults record")?;
        assert_eq!(record.user.as_deref(), Some("42:43"));
        assert_eq!(
            metadata.defaults.container.get("A").map(String::as_str),
            Some("last")
        );
        assert_eq!(
            metadata.defaults.container.get("B").map(String::as_str),
            Some("kept")
        );
        assert_eq!(metadata.defaults.remote.get("A"), Some(&None));
        assert_eq!(
            metadata.defaults.probe,
            Some(crate::devcontainer::UserEnvProbe::None)
        );
        let encoded = record.encode("fp", Some("dev"));
        assert!(!encoded.contains("kept"));
        assert!(recorded_defaults(&encoded, "other").is_none());
        let (decoded, remote) =
            recorded_defaults(&encoded, "fp").context("invalid defaults record")?;
        assert_eq!(remote, "dev");
        assert_eq!(record, decoded);
        let mut entries = label.as_array().context("label entries")?.clone();
        entries.push(json!({"remoteEnv":{"A":"builder-private-project"}}));
        assert_eq!(
            record.read(&serde_json::to_vec(&entries)?)?.remote.get("A"),
            Some(&None)
        );
        entries.get_mut(2).context("base entry")?["remoteEnv"] = json!({"A":"changed"});
        assert!(record.read(&serde_json::to_vec(&entries)?).is_err());
        for invalid in [
            json!({"containerEnv":{"A":42}}),
            json!({"remoteEnv":{"A":true}}),
            json!({"containerUser":"-wrong"}),
            json!({"userEnvProbe":null}),
        ] {
            assert!(ImageMetadata::parse(Some(&serde_json::to_vec(&invalid)?)).is_err());
        }
        Ok(())
    }

    #[test]
    fn bounds_sorts_and_escapes_unapplied_names() -> Result<()> {
        let mut object = serde_json::Map::new();
        for n in 0..32 {
            object.insert(format!("key{n:02}"), Value::Null);
        }
        object.insert("a\nΩ\u{202e}\u{200b}\u{2066}".into(), Value::Null);
        let label = serde_json::to_vec(&[&object, &object])?;
        let report = ImageMetadata::parse(Some(&label))?
            .report(None, None)
            .join("\n");
        assert!(report.starts_with(
            r#"Not applied from image metadata: "a\n\u{3a9}\u{202e}\u{200b}\u{2066}", "key00""#
        ));
        assert!(!report.contains('\u{202e}'));
        assert!(report.ends_with(r#""key30", and 1 more"#));
        Ok(())
    }

    #[test]
    fn limits_each_rendered_name_including_its_truncation_marker() -> Result<()> {
        for (name, expected) in [
            ("a".repeat(64), "a".repeat(64)),
            ("a".repeat(60 * 1024), format!("{}…", "a".repeat(63))),
            ("\u{202e}".repeat(10), format!("{}…", r"\u{202e}".repeat(7))),
        ] {
            let label = serde_json::to_vec(&json!({name: null}))?;
            let lines = ImageMetadata::parse(Some(&label))?.report(None, None);
            assert_eq!(
                lines,
                [format!("Not applied from image metadata: \"{expected}\"")]
            );
        }
        Ok(())
    }

    #[test]
    fn accepts_the_exact_label_entry_and_user_limits() -> Result<()> {
        assert!(valid_user("1000"));
        let user = "a".repeat(256);
        let mut entries = vec![json!({}); 127];
        entries.push(json!({"remoteUser":user}));
        let mut label = serde_json::to_vec(&entries)?;
        label.resize(64 * 1024, b' ');
        let metadata = ImageMetadata::parse(Some(&label))?;
        assert_eq!(metadata.remote_user.as_deref(), Some(user.as_str()));
        Ok(())
    }

    #[test]
    fn authenticates_manifest_before_using_recorded_user() {
        let fp = "v1:abc";
        assert_eq!(recorded_user("v1:v1:abc:1000:1000", fp), Some("1000:1000"));
        assert_eq!(recorded_user("v1:v1:abc:", fp), Some(""));
        for (length, expected) in [(512, Some("1000")), (513, None)] {
            let fingerprint = "f".repeat(length - "v1::1000".len());
            assert_eq!(
                recorded_user(&format!("v1:{fingerprint}:1000"), &fingerprint),
                expected
            );
        }
        for (value, fingerprint) in [
            ("v1:v1:other:user", fp),
            ("v1::user", ""),
            ("v1:v1:abc:bad\n", fp),
            ("v1:v1:abc:-x", fp),
            ("v2:v1:abc:user", fp),
        ] {
            assert_eq!(recorded_user(value, fingerprint), None);
        }
    }
}
