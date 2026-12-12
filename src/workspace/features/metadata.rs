//! Compose accepts build-time Features only. Base metadata remains inert.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use anyhow::Result;
use serde_json::{Map, Value};

#[derive(Clone, Copy)]
pub(super) struct MetadataPolicy<'a> {
    pub(super) inherited: Option<&'a str>,
    pub(super) container_user: &'a str,
    pub(super) remote_user: &'a str,
    pub(super) image_user: &'a str,
}

#[derive(Debug)]
enum MetadataError {
    Malformed,
    Manifest,
    ManifestSize,
    Missing,
    Runtime(&'static str),
}

impl fmt::Display for MetadataError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest => out.write_str("malformed devcontainer-feature.json manifest"),
            Self::ManifestSize => {
                out.write_str("devcontainer-feature.json manifest exceeds 64 KiB")
            }
            Self::Malformed => {
                out.write_str("malformed devcontainer.metadata in Compose Feature image")
            }
            Self::Missing => out.write_str(
                "missing or unrecognizable installed Feature record in Compose image metadata",
            ),
            Self::Runtime(key) => write!(
                out,
                "Compose Feature requires unsupported runtime metadata property {key}"
            ),
        }
    }
}

impl std::error::Error for MetadataError {}

fn entries(label: &str) -> Result<Vec<Map<String, Value>>> {
    if label.len() > crate::devcontainer::image_metadata::LABEL_LIMIT {
        return Err(MetadataError::Malformed.into());
    }
    serde_json::from_str(label).map_err(|_| MetadataError::Malformed.into())
}

fn inherited_entries(label: &str) -> Result<Vec<Map<String, Value>>> {
    if label.len() > crate::devcontainer::image_metadata::LABEL_LIMIT {
        return Err(MetadataError::Malformed.into());
    }
    let value: Value = serde_json::from_str(label).map_err(|_| MetadataError::Malformed)?;
    match value {
        Value::Object(entry) => Ok(vec![entry]),
        Value::Array(values) => values
            .into_iter()
            .map(|value| {
                if let Value::Object(entry) = value {
                    Ok(entry)
                } else {
                    Err(MetadataError::Malformed.into())
                }
            })
            .collect(),
        _ => Err(MetadataError::Malformed.into()),
    }
}

pub(super) fn check(
    label: &str,
    base: Option<&str>,
    declarations: &super::inputs::InstalledInputs,
    selectors: (&str, &str),
) -> Result<()> {
    let mut inherited = base.map(inherited_entries).transpose()?.unwrap_or_default();
    // Match getDevcontainerMetadata's removal of empty inherited entries:
    // https://github.com/devcontainers/cli/blob/v0.92.0/src/spec-node/imageMetadata.ts#L289-L314
    inherited.retain(|entry| !entry.is_empty());
    let built = entries(label)?;
    if !built.starts_with(&inherited) {
        return Err(MetadataError::Malformed.into());
    }
    let mut recorded = Vec::new();
    let added = built
        .get(inherited.len()..)
        .ok_or(MetadataError::Malformed)?;
    for (index, entry) in added.iter().enumerate() {
        if !entry.contains_key("id") {
            // At most the final private configuration record is allowed.
            if index + 1 != added.len()
                || entry.is_empty()
                || !entry.iter().all(|(key, value)| {
                    let expected = match key.as_str() {
                        "containerUser" => selectors.0,
                        "remoteUser" => selectors.1,
                        _ => return false,
                    };
                    value.as_str() == Some(expected)
                })
            {
                return Err(MetadataError::Malformed.into());
            }
            continue;
        }
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(MetadataError::Malformed)?;

        for key in entry.keys() {
            if !matches!(key.as_str(), "id" | "customizations" | "containerEnv") {
                return Err(MetadataError::Runtime(runtime_key(key).unwrap_or("<unknown>")).into());
            }
        }
        recorded.push(id);
        check_environment(entry)?;
        if entry
            .get("customizations")
            .is_some_and(|value| !value.is_object())
        {
            return Err(MetadataError::Malformed.into());
        }
    }
    if !assignable(declarations, &recorded) {
        return Err(MetadataError::Missing.into());
    }
    Ok(())
}

/// Declarations with equal inputs share one installation, yet the builder may
/// still write one record per declaration, each under its own id, and one id
/// can belong to several installations. Every record must therefore go to an
/// installation that declares its id, no installation may take an id twice,
/// and every installation needs a record.
///
/// Records sharing an id are interchangeable, so such an assignment exists
/// exactly when no id has more records than installations declaring it and
/// each installation can be given a distinct record of its own: the remaining
/// records of an id then fit the installations that declare it but did not
/// take it as their own.
fn assignable(installations: &[BTreeSet<String>], records: &[&str]) -> bool {
    let mut counts = BTreeMap::<&str, usize>::new();
    for id in records {
        *counts.entry(id).or_default() += 1;
    }
    if counts.iter().any(|(id, count)| {
        *count
            > installations
                .iter()
                .filter(|installation| installation.contains(*id))
                .count()
    }) {
        return false;
    }
    let mut owners = vec![None; records.len()];
    (0..installations.len()).all(|installation| {
        let mut visited = vec![false; records.len()];
        augment(
            installation,
            installations,
            records,
            &mut owners,
            &mut visited,
        )
    })
}

/// Give `installation` a record, moving other installations to alternative
/// records along an augmenting path when necessary.
fn augment(
    installation: usize,
    installations: &[BTreeSet<String>],
    records: &[&str],
    owners: &mut [Option<usize>],
    visited: &mut [bool],
) -> bool {
    let Some(ids) = installations.get(installation) else {
        return false;
    };
    for (record, id) in records.iter().enumerate() {
        if !ids.contains(*id) || visited.get(record).is_none_or(|seen| *seen) {
            continue;
        }
        if let Some(seen) = visited.get_mut(record) {
            *seen = true;
        }
        let owner = owners.get(record).copied().flatten();
        if owner.is_none_or(|other| augment(other, installations, records, owners, visited)) {
            if let Some(owner) = owners.get_mut(record) {
                *owner = Some(installation);
            }
            return true;
        }
    }
    false
}

fn runtime_key(key: &str) -> Option<&'static str> {
    const KEYS: &[&str] = &[
        "init",
        "capAdd",
        "securityOpt",
        "privileged",
        "mounts",
        "entrypoint",
        "initializeCommand",
        "onCreateCommand",
        "updateContentCommand",
        "postCreateCommand",
        "postStartCommand",
        "postAttachCommand",
        "remoteEnv",
        "containerUser",
        "remoteUser",
        "userEnvProbe",
        "overrideCommand",
        "forwardPorts",
        "portsAttributes",
        "otherPortsAttributes",
        "shutdownAction",
        "updateRemoteUserUID",
        "hostRequirements",
        "waitFor",
        "runArgs",
        "allow",
    ];
    KEYS.iter().copied().find(|known| *known == key)
}

/// Parse the staged file with the upstream manifest's JSONC syntax, withholding
/// parser excerpts that can contain repository secrets.
pub(super) fn local_manifest(bytes: &[u8], compose: bool) -> Result<Map<String, Value>> {
    if bytes.len() > crate::devcontainer::image_metadata::LABEL_LIMIT {
        return Err(MetadataError::ManifestSize.into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| MetadataError::Manifest)?;
    let options = jsonc_parser::ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_extended_string_escapes: false,
        allow_non_finite_numbers: false,
    };
    let value: Value =
        jsonc_parser::parse_to_serde_value(text, &options).map_err(|_| MetadataError::Manifest)?;
    let Value::Object(object) = value else {
        return Err(MetadataError::Manifest.into());
    };
    if compose {
        for key in object.keys() {
            if let Some(key) = runtime_key(key) {
                return Err(MetadataError::Runtime(key).into());
            }
        }
    }
    check_environment(&object)?;
    Ok(object)
}

pub(super) fn check_environment(object: &Map<String, Value>) -> Result<()> {
    if let Some(value) = object.get("containerEnv") {
        let valid = value.as_object().is_some_and(|env| {
            env.iter().all(|(name, value)| {
                if reserved_variable(name) {
                    return false;
                }
                let mut chars = name.bytes();
                chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    && value
                        .as_str()
                        .is_some_and(|s| !s.contains(['\n', '\r', '\0']))
            })
        });
        anyhow::ensure!(valid, "invalid Feature containerEnv name or value");
    }
    Ok(())
}

pub(super) fn option_name(name: &str) -> String {
    name.chars()
        .take(80)
        .flat_map(char::escape_default)
        .take(160)
        .collect()
}

pub(super) fn validate_option_name(name: &str) -> Result<()> {
    // Match getSafeId in @devcontainers/cli: ASCII word characters, collapse
    // the leading run of digits/underscores, then uppercase.
    let normalized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    let suffix = normalized.trim_start_matches(|c: char| c == '_' || c.is_ascii_digit());
    let normalized = if suffix.len() == normalized.len() {
        normalized
    } else {
        format!("_{suffix}")
    };
    anyhow::ensure!(
        !reserved_variable(&normalized),
        "Feature option {} conflicts with a reserved installer variable",
        option_name(name)
    );
    Ok(())
}

fn reserved_variable(name: &str) -> bool {
    name.starts_with("_DEV_CONTAINERS_")
        || name.starts_with("_BUILD_ARG_")
        || matches!(
            name,
            "_REMOTE_USER" | "_CONTAINER_USER" | "_REMOTE_USER_HOME" | "_CONTAINER_USER_HOME"
        )
}

/// Match getFeatureValueObject: defaults merged with supplied object values, or
/// the scalar main `version` option. Check every effective value before build.
pub(super) fn check_options(manifest: &Map<String, Value>, supplied: &Value) -> Result<()> {
    anyhow::ensure!(
        !manifest.contains_key("buildArg"),
        "Compose Features do not support legacy buildArg"
    );
    let mut effective = Map::new();
    if let Some(options) = manifest.get("options") {
        let options = options.as_object().ok_or(MetadataError::Manifest)?;
        for (name, definition) in options {
            validate_option_name(name)?;
            let definition = definition.as_object().ok_or(MetadataError::Manifest)?;
            if let Some(value) = definition.get("default") {
                effective.insert(name.clone(), value.clone());
            }
        }
        if !supplied.is_object() && !supplied.is_null() && options.contains_key("version") {
            effective.insert("version".into(), supplied.clone());
        }
    }
    if let Some(supplied) = supplied.as_object() {
        effective.extend(supplied.clone());
    }
    check_values(effective.iter().map(|(name, value)| (name.as_str(), value)))
}

/// Supplied values need no manifest, so they are checked before any fetch.
pub(super) fn check_supplied(supplied: &Value) -> Result<()> {
    match supplied {
        Value::Null => Ok(()),
        Value::Object(options) => {
            check_values(options.iter().map(|(name, value)| (name.as_str(), value)))
        }
        version => check_values([("version", version)]),
    }
}

fn check_values<'a>(values: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Result<()> {
    for (name, value) in values {
        validate_option_name(name)?;
        if let Some(value) = value.as_str() {
            validate_literal(value, "Feature option")
                .map_err(|error| error.context(format!("Feature option {}", option_name(name))))?;
        } else {
            anyhow::ensure!(
                value.is_boolean(),
                "invalid Feature option {}",
                option_name(name)
            );
        }
    }
    Ok(())
}

pub(super) fn validate_literal(value: &str, field: &str) -> Result<()> {
    anyhow::ensure!(
        !value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '$' | '`' | '"' | '\\')),
        "{field} cannot be represented literally by the Feature builder"
    );
    Ok(())
}

pub(super) fn validate_user(user: &str, field: &str) -> Result<()> {
    validate_literal(user, field)
        .map_err(|error| error.context("invalid user for Feature installation"))?;
    let mut parts = user.split(':');
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    };
    anyhow::ensure!(
        parts.next().is_some_and(valid) && parts.next().is_none_or(valid) && parts.next().is_none(),
        "invalid user for Feature installation: {field}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn built_records_are_authoritative_and_empty_inherited_entries_are_removed() -> Result<()> {
        check(&json!([{"id":"base","init":true},{"id":"dependency"},{"id":"tool","containerEnv":{"COLOR":"green"}},{"containerUser":"1000"}]).to_string(),
            Some(r#"[{}, {"id":"base","init":true}, {}]"#), &vec![std::collections::BTreeSet::from(["dependency".into()]),std::collections::BTreeSet::from(["tool".into()])], ("1000", "root"))?;
        check(
            r#"[{"id":"tool"}]"#,
            Some("{}"),
            &vec![std::collections::BTreeSet::from(["tool".into()])],
            ("1000", "root"),
        )?;
        for malformed in [
            "null",
            "{}",
            "[]",
            "[{}]",
            "[{\"id\":null}]",
            "[{\"id\":\"unknown\"}]",
        ] {
            assert!(
                check(
                    malformed,
                    None,
                    &vec![std::collections::BTreeSet::from(["tool".into()])],
                    ("1000", "root")
                )
                .is_err(),
                "{malformed}"
            );
        }
        Ok(())
    }

    #[test]
    fn equal_installations_accept_one_record_per_declaration_but_no_repeats() -> Result<()> {
        let shared = vec![BTreeSet::from(["tool:1".into(), "tool:1.0".into()])];
        for records in [
            json!([{"id":"tool:1"}]),
            json!([{"id":"tool:1.0"}]),
            json!([{"id":"tool:1"}, {"id":"tool:1.0"}]),
        ] {
            check(&records.to_string(), None, &shared, ("root", "root"))?;
        }
        for records in [
            json!([]),
            json!([{"id":"tool:1"}, {"id":"tool:1"}]),
            json!([{"id":"tool:1"}, {"id":"tool:1.0"}, {"id":"tool:1"}]),
        ] {
            assert!(
                check(&records.to_string(), None, &shared, ("root", "root")).is_err(),
                "{records}"
            );
        }
        // Different inputs still need a record each, even under one id.
        let separate = vec![
            BTreeSet::from(["tool:1".into()]),
            BTreeSet::from(["tool:1".into()]),
        ];
        check(
            &json!([{"id":"tool:1"}, {"id":"tool:1"}]).to_string(),
            None,
            &separate,
            ("root", "root"),
        )?;
        assert!(check(r#"[{"id":"tool:1"}]"#, None, &separate, ("root", "root")).is_err());
        // A shared installation and a separate one under an overlapping id:
        // `tool:1` must go to the separate installation for both to be met.
        let overlapping = vec![
            BTreeSet::from(["tool:1".into(), "tool:1.0".into()]),
            BTreeSet::from(["tool:1".into()]),
        ];
        check(
            r#"[{"id":"tool:1"},{"id":"tool:1.0"}]"#,
            None,
            &overlapping,
            ("root", "root"),
        )?;
        for records in [
            json!([{"id":"tool:1"}]),
            json!([{"id":"tool:1.0"}]),
            json!([{"id":"tool:1.0"}, {"id":"tool:1.0"}]),
            json!([{"id":"tool:1"}, {"id":"tool:1"}, {"id":"tool:1"}]),
        ] {
            assert!(
                check(&records.to_string(), None, &overlapping, ("root", "root")).is_err(),
                "{records}"
            );
        }
        Ok(())
    }

    #[test]
    fn reserved_normalizations_and_effective_defaults_match_the_builder() -> Result<()> {
        for name in [
            "_remote_user",
            "--remote-user",
            "123_remote_user",
            "_container_user",
            "_remote_user_home",
            "_container_user_home",
            "_dev_containers_image_user",
            "_dev_containers_base_image",
            "_dev_containers_feature_content_source",
            "_build_arg_tool_targetpath",
        ] {
            assert!(validate_option_name(name).is_err(), "{name}");
        }
        for name in ["remote_user", "choice", "12choice", "user", "☃"] {
            validate_option_name(name)?;
        }
        let manifest = json!({"options":{"choice":{"type":"string","default":"$HOME"}}});
        let manifest = manifest.as_object().ok_or(MetadataError::Manifest)?;
        assert!(check_options(manifest, &json!({})).is_err());
        check_options(manifest, &json!({"choice":"safe"}))?;
        let version = json!({"options":{"version":{"type":"string","default":"$HOME"}}});
        check_options(
            version.as_object().ok_or(MetadataError::Manifest)?,
            &json!("safe"),
        )?;
        for malformed in [
            r#"{/*comment*/ "id": }"#,
            r#"{"id":"x" "version":"1"}"#,
            "[]",
            "null",
        ] {
            let error = local_manifest(malformed.as_bytes(), true)
                .err()
                .ok_or_else(|| anyhow::anyhow!("accepted malformed manifest: {malformed}"))?;
            assert_eq!(
                error.to_string(),
                "malformed devcontainer-feature.json manifest"
            );
        }
        Ok(())
    }

    #[test]
    fn installation_users_require_one_nonempty_user_and_optional_group() {
        for user in [
            "",
            "-x",
            ":group",
            "user:",
            "user:group:extra",
            "two words",
            "☃",
            "name$",
        ] {
            assert!(validate_user(user, "containerUser").is_err(), "{user}");
        }
        for user in ["root", "1000", "1000:1001", "user:group", "_user", "a.b-c"] {
            assert!(validate_user(user, "containerUser").is_ok(), "{user}");
        }
    }

    #[test]
    fn local_runtime_properties_are_rejected_even_when_omitted_from_image_metadata() {
        for key in [
            "init",
            "capAdd",
            "securityOpt",
            "mounts",
            "postStartCommand",
            "entrypoint",
        ] {
            assert!(local_manifest(json!({key:false}).to_string().as_bytes(), true).is_err());
            assert!(
                check(
                    &json!([{"id":"tool", key:false}]).to_string(),
                    None,
                    &vec![std::collections::BTreeSet::from(["tool".into()])],
                    ("1000", "root")
                )
                .is_err()
            );
        }
    }
}
