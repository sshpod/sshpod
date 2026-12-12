//! The workspace service's image source for Compose Features, read from the
//! merged model, and the pull policy that acquires its base image.

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::{
    podman::{self, ComposeFeatureError, ImageReference},
    provider::Executor,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PullPolicy {
    Never,
    Always,
    Missing,
}

/// Values are resolved by Compose. In particular, `user` is literal data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FeatureSource {
    resolved: Result<ImageSource, ComposeFeatureError>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ImageSource {
    reference: ImageReference,
    policy: PullPolicy,
    user: Option<String>,
}

impl FeatureSource {
    /// A malformed field is kept as its error, which only a Feature build reports.
    pub(super) fn from_model(service: &Map<String, Value>) -> Self {
        Self {
            resolved: ImageSource::parse(service),
        }
    }

    pub(super) fn user(&self) -> Result<Option<&str>, ComposeFeatureError> {
        self.resolved
            .as_ref()
            .map(|source| source.user.as_deref())
            .map_err(|error| *error)
    }

    /// The base image ID, metadata label and process user, acquired as the
    /// service's `pull_policy` requires.
    pub(super) fn acquire(&self, executor: &Executor) -> Result<(String, Option<String>, String)> {
        let source = self.resolved.as_ref().map_err(|error| *error)?;
        let reference = &source.reference;
        let inspect = || {
            podman::inspect_base_image(executor, reference)
                .context(ComposeFeatureError::BaseInspection)
        };
        if source.policy == PullPolicy::Always {
            podman::pull_base_image(executor, reference)?;
        }
        if let Some(found) = inspect()? {
            return Ok(found);
        }
        // Inspection reports absence with the same status as other failures;
        // only `image exists` confirms that the image is absent.
        let present = podman::feature_image_exists(executor, reference.as_str())
            .context(ComposeFeatureError::BaseInspection)?;
        match source.policy {
            _ if present => Err(ComposeFeatureError::BaseInspection.into()),
            PullPolicy::Never => Err(ComposeFeatureError::BaseNeverInspection.into()),
            PullPolicy::Always => Err(ComposeFeatureError::BaseInspection.into()),
            PullPolicy::Missing => {
                podman::pull_base_image(executor, reference)?;
                inspect()?.ok_or_else(|| ComposeFeatureError::BaseInspection.into())
            }
        }
    }
}

impl ImageSource {
    fn parse(service: &Map<String, Value>) -> Result<Self, ComposeFeatureError> {
        if service.contains_key("build") {
            return Err(ComposeFeatureError::Build);
        }
        if service.contains_key("platform") {
            return Err(ComposeFeatureError::Platform);
        }
        let reference = service
            .get("image")
            .and_then(Value::as_str)
            .ok_or(ComposeFeatureError::ImageReference)
            .and_then(ImageReference::parse)?;
        let policy = match service.get("pull_policy") {
            None => PullPolicy::Missing,
            Some(Value::String(value)) => match value.as_str() {
                "never" => PullPolicy::Never,
                "always" => PullPolicy::Always,
                "missing" => PullPolicy::Missing,
                _ => return Err(ComposeFeatureError::PullPolicy),
            },
            Some(_) => return Err(ComposeFeatureError::PullPolicy),
        };
        let user = match service.get("user") {
            None => None,
            Some(Value::String(value)) => Some(value.clone()),
            Some(Value::Number(value)) if value.is_u64() => Some(value.to_string()),
            Some(_) => return Err(ComposeFeatureError::User),
        };
        Ok(Self {
            reference,
            policy,
            user,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn image_sources_reject_malformed_model_fields() {
        for (service, expected) in [
            (json!({}), ComposeFeatureError::ImageReference),
            (json!({"image":null}), ComposeFeatureError::ImageReference),
            (json!({"image":17}), ComposeFeatureError::ImageReference),
            (
                json!({"image":"dir:/private"}),
                ComposeFeatureError::ImageReference,
            ),
            (
                json!({"image":"alpine", "build":null}),
                ComposeFeatureError::Build,
            ),
            (
                json!({"image":"alpine", "platform":null}),
                ComposeFeatureError::Platform,
            ),
            (
                json!({"image":"alpine", "user":-1}),
                ComposeFeatureError::User,
            ),
            (
                json!({"image":"alpine", "user":1.5}),
                ComposeFeatureError::User,
            ),
            (
                json!({"image":"alpine", "user":false}),
                ComposeFeatureError::User,
            ),
            (
                json!({"image":"alpine", "user":null}),
                ComposeFeatureError::User,
            ),
            (
                json!({"image":"alpine", "pull_policy":"build"}),
                ComposeFeatureError::PullPolicy,
            ),
        ] {
            let object = service.as_object();
            assert!(object.is_some_and(|object| ImageSource::parse(object) == Err(expected)));
        }
    }

    #[test]
    fn image_sources_keep_the_policy_and_literal_user() -> Result<()> {
        let source = FeatureSource::from_model(&serde_json::from_value(
            json!({"image":"docker:27-dind","pull_policy":"never","user":1000}),
        )?);
        assert_eq!(source.user()?, Some("1000"));
        assert_eq!(
            source.resolved,
            Ok(ImageSource {
                reference: ImageReference::parse("docker:27-dind")?,
                policy: PullPolicy::Never,
                user: Some("1000".into()),
            })
        );
        Ok(())
    }

    #[test]
    fn acquisition_keeps_the_typed_inspection_source() -> Result<()> {
        let provider = crate::provider::Provider::Local {
            podman: "/nonexistent/sshpod-compose-test-podman".into(),
        };
        let executor = Executor::new("local", &provider);
        let service: Map<String, Value> = serde_json::from_str(r#"{"image":"alpine"}"#)?;
        let error = FeatureSource::from_model(&service)
            .acquire(&executor)
            .err()
            .context("missing executable must fail")?;
        assert_eq!(
            error.downcast_ref::<ComposeFeatureError>(),
            Some(&ComposeFeatureError::BaseInspection)
        );
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        Ok(())
    }
}
