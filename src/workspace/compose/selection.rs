//! Select the Compose services to start from the merged repository model.

use std::collections::HashSet;

use anyhow::{Result, ensure};

use crate::{devcontainer::ComposeConfig, podman::ComposeModel};

use super::document::Declared;

/// Check configured names before any Compose process receives them.
pub(super) fn validate_names(compose: &ComposeConfig) -> Result<()> {
    for service in std::iter::once(&compose.service).chain(compose.run_services.iter().flatten()) {
        ensure!(
            valid_name(service),
            "invalid or undefined Compose service {service:?}"
        );
    }
    Ok(())
}

/// The services passed to `up`: empty to start the Compose defaults, or the
/// workspace service first followed by `runServices` in order, or by the
/// default (profile-less) services in name order when the workspace service
/// has a profile.
pub(super) fn select(model: &ComposeModel, compose: &ComposeConfig) -> Result<Vec<String>> {
    // Merge keys and later files can introduce a name the documents did not show.
    ensure!(
        !model
            .services
            .values()
            .any(|service| service.sets_container_name),
        "Compose container_name is not supported"
    );
    // Backend keys are repository data and may carry anything, so a bad one
    // is never echoed. Configured names can be: they come from devcontainer.json.
    ensure!(
        model.services.keys().all(|name| valid_key(name)),
        "the Compose backend reported an invalid service name"
    );
    let defined = |service: &str| {
        ensure!(
            model.services.contains_key(service),
            "invalid or undefined Compose service {service:?} in the merged Compose configuration"
        );
        Ok(())
    };
    defined(&compose.service)?;
    if let Some(services) = &compose.run_services {
        for service in services {
            defined(service)?;
        }
        return Ok(ordered_unique(&compose.service, services));
    }
    let profiled = model
        .services
        .get(&compose.service)
        .is_some_and(|service| !service.profiles.is_empty());
    if !profiled {
        return Ok(Vec::new());
    }
    // An explicit service target enables its profile while still starting the
    // services Compose would select by default. Model keys are unique and the
    // workspace service is not among the unprofiled ones.
    Ok(std::iter::once(&compose.service)
        .chain(
            model
                .services
                .iter()
                .filter(|(_, service)| service.profiles.is_empty())
                .map(|(name, _)| name),
        )
        .cloned()
        .collect())
}

/// The service vector a single-file `compose-v2` fingerprint recorded before
/// multiple files were supported, taken from the file rather than the merged
/// model so an unchanged workspace keeps its fingerprint. Execution uses
/// [`select`].
pub(super) fn legacy_services(declared: &Declared, compose: &ComposeConfig) -> Vec<String> {
    if let Some(services) = &compose.run_services {
        return ordered_unique(&compose.service, services);
    }
    if !declared.profiled(&compose.service) {
        return Vec::new();
    }
    std::iter::once(compose.service.as_str())
        .chain(declared.unprofiled())
        .map(str::to_owned)
        .collect()
}

fn ordered_unique(first: &str, rest: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(rest.len() + 1);
    seen.insert(first);
    let mut selected = Vec::with_capacity(rest.len() + 1);
    selected.push(first.to_owned());
    selected.extend(
        rest.iter()
            .filter(|service| seen.insert(service.as_str()))
            .cloned(),
    );
    selected
}

/// A configured name: never an option-like word, although `up` receives its
/// services after `--`.
fn valid_name(service: &str) -> bool {
    !service.starts_with('-') && valid_key(service)
}

/// A service key the backend reported. Compose accepts a leading `-`, and the
/// selected services follow `--` in the `up` arguments.
fn valid_key(service: &str) -> bool {
    !service.is_empty()
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(service: &str, run_services: Option<&[&str]>) -> ComposeConfig {
        ComposeConfig {
            files: vec!["compose.yaml".into()],
            service: service.into(),
            run_services: run_services
                .map(|services| services.iter().map(|name| (*name).to_owned()).collect()),
        }
    }

    fn model(json: &str) -> Result<ComposeModel> {
        ComposeModel::parse(json.as_bytes())
    }

    fn error(result: Result<Vec<String>>) -> String {
        result
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn selects_services_defined_only_by_a_later_file() -> Result<()> {
        // The base defines db; the override added app and worker.
        let merged = model(
            r#"{"services":{"app":{"image":"a"},"db":{"image":"p"},"worker":{"image":"w"}}}"#,
        )?;
        assert_eq!(
            select(&merged, &config("app", Some(&["worker", "app"])))?,
            ["app", "worker"]
        );
        assert_eq!(select(&merged, &config("app", None))?, [] as [&str; 0]);
        Ok(())
    }

    #[test]
    fn follows_profiles_as_merged_by_later_files() -> Result<()> {
        // A later file added a profile to the workspace service.
        let added = model(
            r#"{"services":{"app":{"profiles":["dev"]},"db":{},"tools":{"profiles":["ops"]},"cache":{}}}"#,
        )?;
        assert_eq!(
            select(&added, &config("app", None))?,
            ["app", "cache", "db"]
        );
        // A later file reset the profile, so Compose defaults apply.
        let reset = model(r#"{"services":{"app":{"profiles":[]},"db":{}}}"#)?;
        assert_eq!(select(&reset, &config("app", None))?, [] as [&str; 0]);
        Ok(())
    }

    #[test]
    fn keeps_explicit_order_without_repeats_and_every_default_companion() -> Result<()> {
        let merged = model(r#"{"services":{"app":{},"db":{},"cache":{},"worker":{}}}"#)?;
        assert_eq!(
            select(
                &merged,
                &config(
                    "app",
                    Some(&["worker", "db", "app", "worker", "cache", "db"])
                )
            )?,
            ["app", "worker", "db", "cache"]
        );
        let companions = (0..10_000)
            .map(|index| format!("\"s{index:05}\":{{}}"))
            .collect::<Vec<_>>()
            .join(",");
        let large = model(&format!(
            r#"{{"services":{{"app":{{"profiles":["dev"]}},{companions}}}}}"#
        ))?;
        let selected = select(&large, &config("app", None))?;
        assert_eq!(selected.len(), 10_001);
        assert_eq!(selected.first().map(String::as_str), Some("app"));
        assert!(selected.iter().skip(1).is_sorted());
        Ok(())
    }

    #[test]
    fn rejects_undefined_or_invalid_services_and_merged_container_names() -> Result<()> {
        let merged = model(r#"{"services":{"app":{},"db":{}}}"#)?;
        for (compose, expected) in [
            (config("missing", None), "\"missing\" in the merged"),
            (
                config("app", Some(&["db", "cache"])),
                "\"cache\" in the merged",
            ),
        ] {
            let message = error(select(&merged, &compose));
            assert!(message.contains(expected), "{message}");
        }
        for compose in [
            config("-app", None),
            config("app", Some(&["db;true"])),
            config("app", Some(&["d b"])),
            config("", None),
            config("app", Some(&["db", ""])),
        ] {
            assert!(validate_names(&compose).is_err(), "{compose:?}");
        }
        validate_names(&config("app.v2_x-y", Some(&["db"])))?;
        let named = model(r#"{"services":{"app":{},"db":{"container_name":"fixed"}}}"#)?;
        let message = error(select(&named, &config("app", Some(&["app"]))));
        assert!(
            message.contains("container_name"),
            "a merged container_name must be rejected: {message}"
        );
        Ok(())
    }

    #[test]
    fn backend_keys_may_start_with_a_dash_but_configured_names_may_not() -> Result<()> {
        let merged = model(r#"{"services":{"app":{"profiles":["dev"]},"-tools":{},"db":{}}}"#)?;
        assert_eq!(
            select(&merged, &config("app", None))?,
            ["app", "-tools", "db"]
        );
        for compose in [config("-tools", None), config("app", Some(&["-tools"]))] {
            assert!(validate_names(&compose).is_err(), "{compose:?}");
        }
        Ok(())
    }

    #[test]
    fn backend_service_names_are_checked_without_being_echoed() -> Result<()> {
        const SENTINEL: &str = "sentinel secret";
        for run_services in [None, Some(&["app"][..])] {
            let merged = model(&format!(
                r#"{{"services":{{"app":{{"profiles":["dev"]}},"{SENTINEL}":{{}}}}}}"#
            ))?;
            let message = error(select(&merged, &config("app", run_services)));
            assert_eq!(
                message,
                "the Compose backend reported an invalid service name"
            );
        }
        Ok(())
    }

    #[test]
    fn legacy_services_read_profiles_from_the_file() -> Result<()> {
        let declared = super::super::document::validate(
            "services:\n  app: {profiles: !reset [dev]}\n  db: {}\n  tools: {profiles: [ops]}\n",
        )
        .map_err(|problem| anyhow::anyhow!("{problem}"))?;
        assert_eq!(
            legacy_services(&declared, &config("app", None)),
            ["app", "db"]
        );
        assert_eq!(
            legacy_services(&declared, &config("db", None)),
            [] as [&str; 0]
        );
        assert_eq!(
            legacy_services(&declared, &config("db", Some(&["app", "db", "app"]))),
            ["db", "app"]
        );
        Ok(())
    }
}
