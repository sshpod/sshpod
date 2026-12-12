//! Check one repository Compose document before the backend merges it.
//!
//! A later file may be a partial override, so a document need not define the
//! workspace service or any services at all. `include` and `extends` disappear
//! from the merged model, so they can only be rejected here.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value};
use serde_saphyr::Tagged;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Problem {
    NotMapping,
    MultipleDocuments,
    MalformedServices,
    Include,
    Extends,
    ContainerName,
}

impl fmt::Display for Problem {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::NotMapping => "must be a valid YAML mapping",
            Self::MultipleDocuments => "must contain a single YAML document",
            Self::MalformedServices => "Compose services must be a mapping of service mappings",
            Self::Include => "Compose include is not supported",
            Self::Extends => "Compose extends is not supported",
            Self::ContainerName => "Compose container_name is not supported",
        })
    }
}

/// The services of one document as releases before multiple files read them:
/// names in the parser's map order, and whether each one's `profiles` value is
/// a nonempty sequence. That reading keeps a value tagged `!reset`, which
/// Compose drops, so it serves only the single-file fingerprint.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Declared(Vec<(String, bool)>);

impl Declared {
    pub(super) fn profiled(&self, service: &str) -> bool {
        self.0
            .iter()
            .any(|(name, profiled)| *profiled && name == service)
    }

    pub(super) fn unprofiled(&self) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(|(_, profiled)| !profiled)
            .map(|(name, _)| name.as_str())
    }
}

/// Compose tags such as `!reset` and `!override` are accepted: the parser keeps
/// the tagged value, and merge keys are expanded before keys are inspected. A
/// service written as `!reset null` removes that service in Compose; the merged
/// model still has to describe every service as a mapping. An untagged null,
/// including an empty value, is not a service mapping.
pub(super) fn validate(contents: &str) -> Result<Declared, Problem> {
    // The single-document parser counts null and empty documents, which the
    // multiple-document API skips.
    let document = serde_saphyr::from_str::<Value>(contents).map_err(|error| {
        match error.without_snippet() {
            serde_saphyr::Error::MultipleDocuments { .. } => Problem::MultipleDocuments,
            _ => Problem::NotMapping,
        }
    })?;
    let document = document.as_object().ok_or(Problem::NotMapping)?;
    if document.contains_key("include") {
        return Err(Problem::Include);
    }
    let Some(services) = document.get("services") else {
        return Ok(Declared::default());
    };
    let services = services.as_object().ok_or(Problem::MalformedServices)?;
    let reset = if services.values().any(Value::is_null) {
        reset_services(contents)?
    } else {
        BTreeSet::new()
    };
    let mut declared = Vec::with_capacity(services.len());
    for (name, service) in services {
        let profiled = match service {
            Value::Null if reset.contains(name) => false,
            Value::Object(service) => {
                validate_service(service)?;
                service
                    .get("profiles")
                    .and_then(Value::as_array)
                    .is_some_and(|profiles| !profiles.is_empty())
            }
            _ => return Err(Problem::MalformedServices),
        };
        declared.push((name.clone(), profiled));
    }
    Ok(Declared(declared))
}

#[derive(Deserialize)]
struct TaggedServices {
    services: BTreeMap<String, Tagged<IgnoredAny>>,
}

/// The services written as `!reset null`. A `Value` keeps no tags, so the
/// document is read again with them, only when it has a null service.
fn reset_services(contents: &str) -> Result<BTreeSet<String>, Problem> {
    let tagged = serde_saphyr::from_str::<TaggedServices>(contents)
        .map_err(|_| Problem::MalformedServices)?;
    Ok(tagged
        .services
        .into_iter()
        .filter(|(_, Tagged(_, tag))| tag.as_deref() == Some("!reset"))
        .map(|(name, _)| name)
        .collect())
}

fn validate_service(service: &Map<String, Value>) -> Result<(), Problem> {
    if service.contains_key("extends") {
        return Err(Problem::Extends);
    }
    if service.contains_key("container_name") {
        return Err(Problem::ContainerName);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;

    #[test]
    fn accepts_many_tagged_resets_but_rejects_an_untagged_null() -> anyhow::Result<()> {
        let mut document = String::from("services:\n");
        for index in 0..4096 {
            writeln!(document, "  service{index:04}: !reset null")?;
        }
        let declared = validate(&document).map_err(|problem| anyhow::anyhow!("{problem}"))?;
        assert_eq!(declared.unprofiled().count(), 4096);
        assert_eq!(declared.unprofiled().next(), Some("service0000"));
        assert_eq!(declared.unprofiled().last(), Some("service4095"));
        document.push_str("  untagged: null\n");
        assert_eq!(validate(&document), Err(Problem::MalformedServices));
        Ok(())
    }

    #[test]
    fn accepts_partial_overrides_and_compose_merge_tags() {
        for document in [
            "services:\n  app: {image: alpine}\n",
            "volumes:\n  cache: {}\n",
            "services:\n  app:\n    environment: {MODE: dev}\n",
            "services:\n  app:\n    ports: !reset []\n    environment: !override {MODE: dev}\n",
            "services: {}\n",
            "x-common: &common {image: alpine}\nservices:\n  app:\n    <<: *common\n",
            // A later file removes a service the base defined.
            "services:\n  db: !reset null\n",
            "services:\n  app: {image: alpine}\n  db: !reset null\n  cache: !reset\n",
            "services: !override {db: !reset null}\n",
            "services: !override {app: {image: alpine}}\n",
            "---\nservices: {}\n",
            "services: {}\n...\n",
        ] {
            assert!(validate(document).is_ok(), "{document}");
        }
    }

    #[test]
    fn rejects_malformed_documents_and_unsupported_keys_in_any_service() {
        for (document, problem) in [
            ("", Problem::NotMapping),
            ("just text\n", Problem::NotMapping),
            ("- app\n", Problem::NotMapping),
            ("services: [\n", Problem::NotMapping),
            (
                "services: {}\n---\nservices: {}\n",
                Problem::MultipleDocuments,
            ),
            // Null and empty documents count.
            ("services: {}\n---\nnull\n", Problem::MultipleDocuments),
            ("services: {}\n---\n", Problem::MultipleDocuments),
            ("services: [app]\n", Problem::MalformedServices),
            ("services:\n", Problem::MalformedServices),
            ("services:\n  app: alpine\n", Problem::MalformedServices),
            // Only `!reset null` may leave a service without a mapping.
            ("services:\n  app:\n", Problem::MalformedServices),
            ("services:\n  app: null\n", Problem::MalformedServices),
            ("services:\n  app: ~\n", Problem::MalformedServices),
            (
                "services:\n  app: !override null\n",
                Problem::MalformedServices,
            ),
            (
                "services:\n  app: {image: a}\n  db: !reset null\n  cache:\n",
                Problem::MalformedServices,
            ),
            ("include: [other.yaml]\n", Problem::Include),
            (
                "x-files: &files [a.yaml]\ninclude: *files\n",
                Problem::Include,
            ),
            (
                "x-include: &include {include: [a.yaml]}\n<<: *include\nservices: {}\n",
                Problem::Include,
            ),
            (
                "services:\n  app: {image: a}\n  db: {extends: {service: app}}\n",
                Problem::Extends,
            ),
            (
                "services:\n  unused: {container_name: fixed}\n",
                Problem::ContainerName,
            ),
            (
                "x-named: &named {container_name: fixed}\nservices:\n  app:\n    <<: *named\n    image: a\n",
                Problem::ContainerName,
            ),
            // sshpod cannot see the tag, so any container_name key is rejected.
            (
                "services:\n  app: {container_name: !reset null}\n",
                Problem::ContainerName,
            ),
            (
                "services:\n  app: {container_name: !override fixed}\n",
                Problem::ContainerName,
            ),
            (
                "services: !override {app: {container_name: fixed}}\n",
                Problem::ContainerName,
            ),
        ] {
            assert_eq!(validate(document).err(), Some(problem), "{document}");
        }
    }

    #[test]
    fn records_profiles_as_earlier_releases_read_them() -> Result<(), Problem> {
        let declared = validate(
            "services:\n  app:\n    profiles: !reset [dev]\n  db: {}\n  tools: {profiles: [ops]}\n  off: {profiles: []}\n  gone: !reset null\n",
        )?;
        assert!(declared.profiled("app"));
        assert!(!declared.profiled("db") && !declared.profiled("missing"));
        let mut unprofiled = declared.unprofiled().collect::<Vec<_>>();
        unprofiled.sort_unstable();
        assert_eq!(unprofiled, ["db", "gone", "off"]);
        Ok(())
    }
}
