//! Execute a resolved Compose project through the configured Podman command.

use std::{collections::BTreeMap, io, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::provider::{Executor, probe::ProbeOutput};

const MODEL_LIMIT: usize = 16 * 1024 * 1024;
const MODEL_TIMEOUT: Duration = Duration::from_secs(300);

/// A Compose project read from repository files in merge order.
pub(crate) struct ComposeProject<'a> {
    pub(crate) name: &'a str,
    /// At least one file. Compose resolves paths inside every file from the
    /// first file's directory, which is also the working directory.
    pub(crate) files: &'a [String],
}

/// The merged model of the repository files, as the backend reported it.
#[derive(Debug)]
pub(crate) struct ComposeModel {
    /// SHA-256 of the backend's exact output bytes.
    pub(crate) digest: [u8; 32],
    pub(crate) services: BTreeMap<String, ModelService>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct ModelService {
    pub(crate) profiles: Vec<String>,
    pub(crate) sets_container_name: bool,
    /// The service as the backend resolved it, for the workspace layer to read.
    pub(crate) definition: Map<String, Value>,
}

impl ComposeModel {
    pub(crate) fn parse(stdout: &[u8]) -> Result<Self> {
        // The model holds resolved environment values and JSON errors quote
        // the offending input, so the cause is replaced by fixed text.
        let services = model_services(stdout).context(
            "the Compose backend returned a model that is not UTF-8 JSON with well-formed services",
        )?;
        Ok(Self {
            digest: Sha256::digest(stdout).into(),
            services,
        })
    }
}

/// The model and each service must be JSON objects: derived structs would
/// also accept positional arrays. `container_name` counts when its key is
/// present, even with a null value.
fn model_services(stdout: &[u8]) -> Option<BTreeMap<String, ModelService>> {
    let text = std::str::from_utf8(stdout).ok()?;
    let mut model = serde_json::from_str::<Map<String, Value>>(text).ok()?;
    let services = match model.remove("services") {
        None => return Some(BTreeMap::new()),
        Some(Value::Object(services)) => services,
        Some(_) => return None,
    };
    services
        .into_iter()
        .map(|(name, service)| {
            let Value::Object(service) = service else {
                return None;
            };
            let profiles = match service.get("profiles") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(profiles)) => profiles
                    .iter()
                    .map(|profile| profile.as_str().map(str::to_owned))
                    .collect::<Option<_>>()?,
                Some(_) => return None,
            };
            let service = ModelService {
                profiles,
                sets_container_name: service.contains_key("container_name"),
                definition: service,
            };
            Some((name, service))
        })
        .collect()
}

/// The CLI integration fixture runs a separate process. Its private switch
/// selects a fixed one-second bound for Compose preflight and model
/// resolution; no environment value can extend or disable a deadline.
pub(crate) fn compose_deadline(normal: Duration) -> Duration {
    if std::env::var("SSHPOD_TEST_SHORT_COMPOSE_TIMEOUT").as_deref() == Ok("1") {
        Duration::from_secs(1)
    } else {
        normal
    }
}

impl ComposeProject<'_> {
    pub(crate) fn start(
        &self,
        executor: &Executor,
        services: &[String],
        override_file: &[u8],
    ) -> Result<()> {
        let mut args = self.arguments();
        args.extend([
            "--file".into(),
            "-".into(),
            "up".into(),
            "--detach".into(),
            "--no-recreate".into(),
        ]);
        if !services.is_empty() {
            args.push("--".into());
            args.extend(services.iter().cloned());
        }
        executor
            .run_logged_with_input(
                self.directory()?,
                &executor.provider().podman(),
                &args,
                override_file,
            )
            .context("start services with a podman compose backend that supports stdin overrides")
    }

    /// Resolve Compose interpolation and `env_file` inputs without exposing values in diagnostics.
    pub(crate) fn model(&self, executor: &Executor) -> Result<ComposeModel> {
        let mut args = self.arguments();
        args.extend(["--profile", "*", "config", "--format", "json"].map(str::to_owned));
        let provider = executor.provider_name();
        let timeout = compose_deadline(MODEL_TIMEOUT);
        let output = executor.timed_capture_in(
            Some(self.directory()?),
            &executor.provider().podman(),
            &args,
            MODEL_LIMIT,
            timeout,
            "Compose model resolution",
        )?;
        let stdout = match output {
            ProbeOutput::Completed(status, stdout, _) if status.success() => stdout,
            ProbeOutput::Completed(..) | ProbeOutput::Matched => bail!(
                "could not resolve the Compose model on provider {provider:?}; check the Compose files, their environment, and whether the Compose backend supports config --format json"
            ),
            ProbeOutput::Exceeded(_) => {
                bail!("the Compose model on provider {provider:?} exceeds the 16 MiB limit")
            }
            ProbeOutput::TimedOut(..) => {
                return Err(io::Error::from(io::ErrorKind::TimedOut)).with_context(|| {
                    format!(
                        "resolving the Compose model on provider {provider:?} did not finish within {} seconds",
                        timeout.as_secs()
                    )
                });
            }
        };
        ComposeModel::parse(&stdout)
            .with_context(|| format!("invalid Compose model from provider {provider:?}"))
    }

    fn arguments(&self) -> Vec<String> {
        let mut args = Vec::with_capacity(3 + 2 * self.files.len());
        args.extend(["compose".into(), "--project-name".into(), self.name.into()]);
        for file in self.files {
            args.extend(["--file".into(), file.clone()]);
        }
        args
    }

    fn directory(&self) -> Result<&str> {
        self.files
            .first()
            .and_then(|file| Path::new(file).parent())
            .and_then(Path::to_str)
            .context("Compose file has no parent directory")
    }
}

/// Query project resources independently of the checkout, including orphaned services.
pub(crate) fn project_containers(
    executor: &Executor,
    project: &str,
    running_only: bool,
) -> Result<Vec<String>> {
    let mut args = vec![
        "ps".into(),
        "--all".into(),
        "--no-trunc".into(),
        "--filter".into(),
        project_filter(project),
        "--format".into(),
        "{{.ID}}".into(),
    ];
    if running_only {
        args.extend(["--filter".into(), "status=running".into()]);
    }
    let result = executor.run(&executor.provider().podman(), &args)?;
    result
        .lines()
        .map(|id| {
            ensure!(
                id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid Compose container ID"
            );
            Ok(id.to_owned())
        })
        .collect()
}

pub(crate) fn stop_project(executor: &Executor, project: &str) -> Result<()> {
    let ids = project_containers(executor, project, true)?;
    update_resources(executor, &["stop", "--ignore"], ids)
}

/// The project resources a teardown found and removed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProjectRemoval {
    pub(crate) containers: usize,
    pub(crate) networks: usize,
    /// Whether the private Feature image tag existed and was removed.
    pub(crate) feature_tag: bool,
}

pub(crate) fn remove_project(executor: &Executor, project: &str) -> Result<ProjectRemoval> {
    let ids = project_containers(executor, project, false)?;
    let containers = ids.len();
    update_resources(executor, &["rm", "--force", "--ignore"], ids)?;
    let args = [
        "network".into(),
        "ls".into(),
        "--filter".into(),
        project_filter(project),
        "--format".into(),
        "{{.Name}}".into(),
    ];
    let output = executor.run(&executor.provider().podman(), &args)?;
    let names = output.lines().map(str::to_owned).collect::<Vec<_>>();
    let networks = names.len();
    update_resources(executor, &["network", "rm"], names)?;
    Ok(ProjectRemoval {
        containers,
        networks,
        feature_tag: false,
    })
}

fn update_resources(executor: &Executor, action: &[&str], resources: Vec<String>) -> Result<()> {
    if resources.is_empty() {
        return Ok(());
    }
    let mut args = action
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect::<Vec<_>>();
    args.push("--".into());
    args.extend(resources);
    executor.run_logged(None, &executor.provider().podman(), &args)
}

fn project_filter(project: &str) -> String {
    format!("label=com.docker.compose.project={project}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_keeps_profiles_container_names_and_the_digest_of_the_exact_bytes() -> Result<()> {
        let stdout = br#"{"name":"p","services":{"app":{"image":"a","profiles":["dev"]},"db":{"container_name":null,"profiles":null}}}"#;
        let model = ComposeModel::parse(stdout)?;
        assert_eq!(model.digest, <[u8; 32]>::from(Sha256::digest(stdout)));
        let services = model.services.iter().collect::<Vec<_>>();
        let app = ModelService {
            profiles: vec!["dev".into()],
            sets_container_name: false,
            definition: serde_json::from_str(r#"{"image":"a","profiles":["dev"]}"#)?,
        };
        let db = ModelService {
            profiles: Vec::new(),
            sets_container_name: true,
            definition: serde_json::from_str(r#"{"container_name":null,"profiles":null}"#)?,
        };
        assert_eq!(
            services,
            [(&"app".to_owned(), &app), (&"db".to_owned(), &db)]
        );
        assert!(
            ComposeModel::parse(b"{\"name\":\"p\"}")?
                .services
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn malformed_models_fail_with_fixed_text() {
        const SENTINEL: &str = "sentinel-secret-value";
        for stdout in [
            format!(r#"{{"services":{{"app":{{"profiles":"{SENTINEL}"}}}}}}"#).into_bytes(),
            format!(r#"{{"services":["{SENTINEL}"]}}"#).into_bytes(),
            format!(r#"{{"services":{{"app":"{SENTINEL}"}}}}"#).into_bytes(),
            format!(r#"[{{"services":{{}}}}, "{SENTINEL}"]"#).into_bytes(),
            format!(r#"{{"services":{{"app":["{SENTINEL}"]}}}}"#).into_bytes(),
            format!(r#"{{"services":{{"app":{{"profiles":["{SENTINEL}", 1]}}}}}}"#).into_bytes(),
            format!(r#"{{"services":null,"x":"{SENTINEL}"}}"#).into_bytes(),
            format!("{SENTINEL} is not JSON").into_bytes(),
            [b"{\"services\":{\"".as_slice(), &[0xff, 0xfe], b"\":{}}}"].concat(),
        ] {
            let error = ComposeModel::parse(&stdout).map(|_| ()).err();
            let message = error.map(|error| format!("{error:#}")).unwrap_or_default();
            assert!(message.contains("not UTF-8 JSON"), "{message}");
            assert!(!message.contains(SENTINEL), "{message}");
        }
    }

    #[test]
    fn every_file_precedes_the_command_and_the_first_sets_the_directory() -> Result<()> {
        let files = [
            "/src/compose.yaml".to_owned(),
            "/src/.devcontainer/dev yaml".to_owned(),
        ];
        let project = ComposeProject {
            name: "sshpod-p",
            files: &files,
        };
        assert_eq!(
            project.arguments(),
            [
                "compose",
                "--project-name",
                "sshpod-p",
                "--file",
                "/src/compose.yaml",
                "--file",
                "/src/.devcontainer/dev yaml"
            ]
        );
        assert_eq!(project.directory()?, "/src");
        Ok(())
    }
}
