//! Plan a Compose workspace: its files, merged model, services, and override.

use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    devcontainer::{ComposeConfig, LifecycleConfig, Variables},
    podman::ComposeProject,
    provider::{Executor, Provider},
};

use super::{
    super::{
        Project, environment::add_workspace_markers, plan::hex_digest,
        resolved_container_environment, substituted_workspace_folder,
    },
    files::ComposeFiles,
    selection,
};

pub(super) struct ComposePlan<'a> {
    pub(super) features: Option<super::super::features::FeaturePlan<'a>>,
    /// Canonical repository files in merge order.
    pub(super) files: Vec<String>,
    pub(super) folder: String,
    pub(super) fingerprint: String,
    service: WorkspaceService,
    service_name: String,
    pub(super) model_digest: [u8; 32],
    pub(super) feature_source: super::source::FeatureSource,
    pub(super) services: Vec<String>,
    pub(super) relabel_checkout: bool,
    pub(super) recovery_user: Option<String>,
    pub(super) agent_mount_available: bool,
}

#[derive(Clone, Serialize)]
struct WorkspaceService {
    container_name: String,
    working_dir: String,
    environment: BTreeMap<String, String>,
    volumes: Vec<Value>,
    labels: BTreeMap<&'static str, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

/// Inputs shared by every fingerprint version.
struct Inputs<'a> {
    resolved: [u8; 32],
    service_name: &'a str,
    service: &'a WorkspaceService,
    lifecycle: &'a LifecycleConfig,
}

impl<'a> ComposePlan<'a> {
    pub(super) fn resolve(
        executor: &Executor,
        project: &'a Project,
        workspace: &str,
        compose: &ComposeConfig,
        namespace: &str,
        container_name: &str,
        saved_relabel: Option<bool>,
    ) -> Result<Self> {
        selection::validate_names(compose)?;
        let source = project.root()?;
        let files = ComposeFiles::read(
            executor,
            source,
            project.config_directory()?,
            &compose.files,
        )?;
        let paths = files.paths();
        // The generated override is not part of the model: it could define a
        // missing workspace service, and its label depends on this result.
        let model = ComposeProject {
            name: namespace,
            files: &paths,
        }
        .model(executor)?;
        let services = selection::select(&model, compose)?;
        let folder = substituted_workspace_folder(executor, project.config(), source, workspace)?;
        if let Some(reason) = super::super::environment::workspace_folder_problem(&folder, true) {
            anyhow::bail!("{reason}");
        }
        let relabel_checkout = relabel_workspace(executor, source, saved_relabel)?;
        let mut service = workspace_service(
            executor,
            project,
            workspace,
            source,
            &folder,
            container_name,
            relabel_checkout,
        )?;
        let definition = &model
            .services
            .get(&compose.service)
            .ok_or(crate::podman::ComposeFeatureError::ImageReference)?
            .definition;
        let feature_source = super::source::FeatureSource::from_model(definition);
        let agent_mount_available = agent_mount_available(definition, &folder);
        let env = &project.config().environment;
        let recovery_user = env
            .remote_user
            .as_deref()
            .or(env.container_user.as_deref())
            .and_then(|user| crate::identity::Selector::parse(user).ok())
            .and_then(crate::identity::Selector::numeric)
            .filter(|ids| ids.uid != 0 && ids.gid != 0)
            .map(|ids| ids.to_string());
        let features = resolve_features(executor, project, workspace, &folder, &feature_source)?;
        let inputs = Inputs {
            resolved: model.digest,
            service_name: &compose.service,
            service: &service,
            lifecycle: &project.config().lifecycle,
        };
        let fingerprint = match files.single() {
            // Earlier releases read the services from the file, not the merged
            // model, so an unchanged workspace keeps that reading.
            Some((contents, declared)) => fingerprint(
                contents,
                &selection::legacy_services(declared, compose),
                &inputs,
            )?,
            None => fingerprint_v3(&files.fingerprint_entries()?, &services, &inputs)?,
        };
        let fingerprint = if let Some(features) = &features {
            features.fingerprint(&fingerprint)?
        } else {
            fingerprint
        };
        service
            .labels
            .insert("sshpod.fingerprint", fingerprint.clone());
        Ok(Self {
            files: paths,
            folder,
            fingerprint,
            service,
            service_name: compose.service.clone(),
            features,
            feature_source,
            model_digest: model.digest,
            services,
            relabel_checkout,
            recovery_user,
            agent_mount_available,
        })
    }

    /// Image selection happens after the fingerprint has been fixed.
    pub(super) fn render(
        &self,
        image: Option<&str>,
        agent: Option<&crate::config::ComposeAgent>,
    ) -> Result<Vec<u8>> {
        render(&self.service_name, &self.service, image, agent)
    }
}

fn relabel_workspace(executor: &Executor, source: &str, saved: Option<bool>) -> Result<bool> {
    if saved == Some(false) {
        return Ok(false);
    }
    let mount = super::super::default_mount::DefaultMountSource::validate(executor, source)?;
    mount.ensure_source(source)?;
    Ok(saved.unwrap_or(mount.selinux_enabled))
}

fn render(
    name: &str,
    service: &WorkspaceService,
    image: Option<&str>,
    agent: Option<&crate::config::ComposeAgent>,
) -> Result<Vec<u8>> {
    let mut service = service.clone();
    if let Some(agent) = agent {
        let bind = if agent.relabel {
            json!({"propagation":"rprivate","selinux":"Z"})
        } else {
            json!({"propagation":"rprivate"})
        };
        service.volumes.push(json!({
            "type":"bind", "source":literal(&agent.generation.directory),
            "target":crate::provider::agent::TARGET, "bind":bind
        }));
        service
            .labels
            .insert("sshpod.agent-generation", agent.generation.name.clone());
    }
    let mut value = serde_json::to_value(service)?;
    if let Some(image) = image {
        let object = value
            .as_object_mut()
            .ok_or(crate::podman::ComposeFeatureError::ImageReference)?;
        object.insert("image".into(), json!(literal(image)));
        object.insert("pull_policy".into(), json!("never"));
    }
    Ok(serde_json::to_vec(&json!({"services": {(name): value}}))?)
}

fn agent_mount_available(service: &serde_json::Map<String, Value>, folder: &str) -> bool {
    let disjoint = |target: &str| {
        let path = Path::new(target);
        path.is_absolute()
            && !path.components().any(|part| part == Component::ParentDir)
            && [crate::provider::agent::TARGET, "/var/run/sshpod-agent"]
                .into_iter()
                .map(Path::new)
                .all(|reserved| !path.starts_with(reserved) && !reserved.starts_with(path))
    };
    disjoint(folder)
        && service
            .get("volumes_from")
            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
        && service.get("volumes").is_none_or(|value| {
            value.as_array().is_some_and(|volumes| {
                volumes.iter().all(|volume| {
                    volume
                        .get("target")
                        .and_then(Value::as_str)
                        .is_some_and(disjoint)
                })
            })
        })
        && service.get("tmpfs").is_none_or(|value| {
            value.as_array().is_some_and(|mounts| {
                mounts.iter().all(|mount| {
                    mount.as_str().is_some_and(|mount| {
                        disjoint(mount.split_once(':').map_or(mount, |(path, _)| path))
                    })
                })
            })
        })
}

fn resolve_features<'a>(
    executor: &Executor,
    project: &'a Project,
    workspace: &str,
    folder: &str,
    source: &super::source::FeatureSource,
) -> Result<Option<super::super::features::FeaturePlan<'a>>> {
    if project.config().features.declarations.is_empty() {
        return Ok(None);
    }
    let user = source.user()?;
    let vars = Variables {
        source: project.root()?,
        folder,
        workspace,
        provider: executor.provider_name(),
    };
    let mut features = super::super::features::FeaturePlan::resolve(executor, project, |text| {
        match executor.provider() {
            Provider::Local { .. } => vars.substitute(text, |key| executor.environment(key), None),
            Provider::Ssh { .. } => Ok(text.to_owned()),
        }
    })?;
    if let Some(features) = &mut features {
        features.compose_user(user)?;
    }
    Ok(features)
}

/// The single-file Compose fingerprint. A legacy binding's service carries its
/// legacy container name, so it keeps the fingerprint an earlier release
/// recorded. Its serialization must not change.
fn fingerprint(contents: &str, services: &[String], inputs: &Inputs<'_>) -> Result<String> {
    let input = serde_json::to_vec(&(
        contents,
        inputs.resolved,
        inputs.service_name,
        inputs.service,
        services,
        lifecycle_inputs(inputs.lifecycle),
    ))?;
    hex_digest("compose-v2:", &Sha256::digest(input))
}

/// The fingerprint for more than one entry. Every occurrence contributes its
/// position, checkout-relative path, and content digest, so adding, removing,
/// reordering, duplicating, or editing a file is drift even when Compose
/// merges to the same model.
fn fingerprint_v3(
    entries: &[(usize, &str, [u8; 32])],
    services: &[String],
    inputs: &Inputs<'_>,
) -> Result<String> {
    let input = serde_json::to_vec(&(
        entries,
        inputs.resolved,
        inputs.service_name,
        inputs.service,
        services,
        lifecycle_inputs(inputs.lifecycle),
    ))?;
    hex_digest("compose-v3:", &Sha256::digest(input))
}

fn lifecycle_inputs(
    lifecycle: &LifecycleConfig,
) -> [&Option<crate::devcontainer::LifecycleCommand>; 3] {
    [
        &lifecycle.on_create,
        &lifecycle.update_content,
        &lifecycle.post_create,
    ]
}

fn workspace_service(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    source: &str,
    folder: &str,
    container_name: &str,
    relabel_checkout: bool,
) -> Result<WorkspaceService> {
    let config = project.config();
    let provider = executor.provider_name();
    let vars = Variables {
        source,
        folder,
        workspace,
        provider,
    };
    let mut environment = resolved_container_environment(
        executor,
        &config.environment.container,
        source,
        folder,
        workspace,
    )?;
    add_workspace_markers(&mut environment, workspace, &vars.devcontainer_id()?);
    for value in environment.values_mut() {
        *value = literal(value);
    }
    let mut checkout = serde_json::Map::from_iter([
        ("type".into(), json!("bind")),
        ("source".into(), json!(literal(source))),
        ("target".into(), json!(literal(folder))),
    ]);
    if relabel_checkout {
        checkout.insert("bind".into(), json!({"selinux":"z"}));
    }
    Ok(WorkspaceService {
        container_name: container_name.to_owned(),
        working_dir: literal(folder),
        environment,
        volumes: vec![Value::Object(checkout)],
        labels: BTreeMap::from([
            ("sshpod.managed", "true".into()),
            ("sshpod.workspace", workspace.into()),
            ("sshpod.provider", provider.into()),
            ("sshpod.folder", literal(folder)),
        ]),
        user: config.environment.container_user.as_deref().map(literal),
    })
}

fn literal(value: &str) -> String {
    // Compose interpolates strings in every input file before merging.
    value.replace('$', "$$")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{super::document, *};
    use crate::{
        devcontainer::{ConfigOrigin, ContainerSource, parse_bytes},
        podman::ComposeModel,
    };

    fn demo_service(container_name: String) -> WorkspaceService {
        WorkspaceService {
            container_name,
            working_dir: "/works".into(),
            environment: BTreeMap::from([
                ("COST".to_owned(), "$$42".to_owned()),
                ("SSHPOD_WORKSPACE_ID".to_owned(), "demo".to_owned()),
            ]),
            volumes: vec![
                json!({"type": "bind", "source": "/home/user/project", "target": "/works"}),
            ],
            labels: BTreeMap::from([
                ("sshpod.managed", "true".into()),
                ("sshpod.workspace", "demo".into()),
                ("sshpod.provider", "local".into()),
                ("sshpod.folder", "/works".into()),
            ]),
            user: None,
        }
    }

    fn inputs<'a>(
        resolved: [u8; 32],
        service: &'a WorkspaceService,
        lifecycle: &'a LifecycleConfig,
    ) -> Inputs<'a> {
        Inputs {
            resolved,
            service_name: "app",
            service,
            lifecycle,
        }
    }

    #[test]
    fn legacy_container_name_keeps_the_fingerprint_of_earlier_releases() -> Result<()> {
        let service = demo_service(crate::naming::legacy_container_name("demo", "local"));
        let lifecycle = LifecycleConfig::default();
        let services = ["app".to_owned(), "db".to_owned()];
        let fingerprint = fingerprint(
            "services:\n  app: {image: alpine}\n  db: {image: alpine}\n",
            &services,
            &inputs([7; 32], &service, &lifecycle),
        )?;
        // Computed by the release before unambiguous names from these inputs.
        assert_eq!(
            fingerprint,
            "compose-v2:7d4572083d64de999ca983f9c8f90132dafe73973a677082c32acecdee2ba20e"
        );
        Ok(())
    }

    #[test]
    fn feature_override_substitutes_only_the_workspace_image_after_planning() -> Result<()> {
        let service = demo_service("workspace".into());
        let lifecycle = LifecycleConfig::default();
        let inputs = inputs([7; 32], &service, &lifecycle);
        let before = fingerprint("compose contents", &[], &inputs)?;
        let plan = ComposePlan {
            features: None,
            files: vec![],
            folder: "/works".into(),
            fingerprint: before.clone(),
            service,
            service_name: "app".into(),
            model_digest: [7; 32],
            feature_source: super::super::source::FeatureSource::from_model(&serde_json::Map::new()),
            services: vec![],
            relabel_checkout: false,
            recovery_user: None,
            agent_mount_available: true,
        };
        let original: Value = serde_json::from_slice(&plan.render(None, None)?)?;
        for tag in ["localhost/private:first", "localhost/private:second"] {
            let mut rendered: Value = serde_json::from_slice(&plan.render(Some(tag), None)?)?;
            assert_eq!(
                rendered
                    .get("services")
                    .and_then(Value::as_object)
                    .map(serde_json::Map::len),
                Some(1)
            );
            let selected = rendered
                .pointer_mut("/services/app")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| anyhow::anyhow!("workspace missing"))?;
            assert_eq!(selected.remove("image"), Some(json!(tag)));
            assert_eq!(selected.remove("pull_policy"), Some(json!("never")));
            assert_eq!(rendered, original);
            assert_eq!(plan.fingerprint, before);
        }
        Ok(())
    }

    #[test]
    fn private_agent_mount_requires_disjoint_targets_and_only_renders_for_the_selected_service()
    -> Result<()> {
        let service = demo_service("workspace".into());
        let agent = crate::config::ComposeAgent {
            generation: crate::config::AgentGeneration {
                name: "1234567890abcdef".into(),
                directory: "/run/user/1234/sshpod-agent/1234567890abcdef".into(),
            },
            relabel: true,
        };
        let value: Value = serde_json::from_slice(&render("app", &service, None, Some(&agent))?)?;
        assert_eq!(
            value.pointer("/services/app/volumes/1/bind/selinux"),
            Some(&json!("Z"))
        );
        assert!(value.pointer("/services/db").is_none());
        assert!(!agent_mount_available(&serde_json::Map::new(), "/run"));
        assert!(agent_mount_available(&serde_json::Map::new(), "/works"));
        for value in [
            json!({"volumes": [{"target": "/run/sshpod-agent/child"}]}),
            json!({"volumes_from": ["db"]}),
            json!({"tmpfs": ["/var/run/sshpod-agent:mode=0700"]}),
        ] {
            assert!(!agent_mount_available(
                value
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("service definition"))?,
                "/works"
            ));
        }
        Ok(())
    }

    const PROFILED: &str = "services:\n  app:\n    image: alpine\n    profiles: [dev]\n  worker:\n    image: alpine\n  db:\n    image: postgres\n  cache:\n    image: redis\n";
    /// Backend output for `PROFILED`, byte for byte, including the final newline.
    const PROFILED_MODEL: &str = r#"{
  "name": "sshpod-0123456789abcdef0123456789abcdef",
  "services": {
    "app": {
      "command": null,
      "entrypoint": null,
      "image": "alpine",
      "networks": {
        "default": null
      },
      "profiles": [
        "dev"
      ]
    },
    "cache": {
      "command": null,
      "entrypoint": null,
      "image": "redis",
      "networks": {
        "default": null
      }
    },
    "db": {
      "command": null,
      "entrypoint": null,
      "image": "postgres",
      "networks": {
        "default": null
      }
    },
    "worker": {
      "command": null,
      "entrypoint": null,
      "image": "alpine",
      "networks": {
        "default": null
      }
    }
  },
  "networks": {
    "default": {
      "name": "sshpod-0123456789abcdef0123456789abcdef_default"
    }
  }
}
"#;

    fn profiled_selection() -> Result<(ComposeModel, Vec<String>)> {
        let model = ComposeModel::parse(PROFILED_MODEL.as_bytes())?;
        let compose = ComposeConfig {
            files: vec!["compose.yaml".into()],
            service: "app".into(),
            run_services: None,
        };
        let services = selection::select(&model, &compose)?;
        let declared =
            document::validate(PROFILED).map_err(|problem| anyhow::anyhow!("{problem}"))?;
        assert_eq!(selection::legacy_services(&declared, &compose), services);
        Ok((model, services))
    }

    #[test]
    fn single_file_fingerprint_matches_the_release_before_multiple_files() -> Result<()> {
        let (model, services) = profiled_selection()?;
        assert_eq!(services, ["app", "cache", "db", "worker"]);
        let service = demo_service(crate::naming::hashed_container_name("demo", "local")?);
        let lifecycle = LifecycleConfig::default();
        // Computed before multiple files were supported, from the same file,
        // the same model bytes, and that release's service selection.
        assert_eq!(
            fingerprint(
                PROFILED,
                &services,
                &inputs(model.digest, &service, &lifecycle)
            )?,
            "compose-v2:3199a6ff15cebb5d8b6196eb08231b6057c7ad6710d6c8566e8c5feae51e6b30"
        );
        Ok(())
    }

    const RESET: &str = "services:\n  app:\n    image: alpine\n    profiles: !reset [dev]\n  db:\n    image: postgres\n";
    /// Backend output for `RESET`: Compose drops the value tagged `!reset`.
    const RESET_MODEL: &str = r#"{
  "name": "sshpod-0123456789abcdef0123456789abcdef",
  "services": {
    "app": {
      "command": null,
      "entrypoint": null,
      "image": "alpine",
      "networks": {
        "default": null
      }
    },
    "db": {
      "command": null,
      "entrypoint": null,
      "image": "postgres",
      "networks": {
        "default": null
      }
    }
  },
  "networks": {
    "default": {
      "name": "sshpod-0123456789abcdef0123456789abcdef_default"
    }
  }
}
"#;

    fn compose_config(devcontainer: &str) -> Result<ComposeConfig> {
        let origin = ConfigOrigin::from_path(PathBuf::from("devcontainer.json"), None);
        match parse_bytes(origin, devcontainer.as_bytes())?
            .validate()?
            .source
        {
            ContainerSource::Compose(compose) => Ok(compose),
            _ => anyhow::bail!("not a Compose configuration"),
        }
    }

    #[test]
    fn unchanged_single_file_keeps_the_fingerprint_of_a_pre_change_binding() -> Result<()> {
        let model = ComposeModel::parse(RESET_MODEL.as_bytes())?;
        let declared = document::validate(RESET).map_err(|problem| anyhow::anyhow!("{problem}"))?;
        let service = demo_service(crate::naming::hashed_container_name("demo", "local")?);
        let lifecycle = LifecycleConfig::default();
        for files in [r#""compose.yaml""#, r#"["compose.yaml"]"#] {
            let compose = compose_config(&format!(
                r#"{{"dockerComposeFile":{files},"service":"app","workspaceFolder":"/works"}}"#
            ))?;
            // Compose starts its defaults, but the binding recorded the file's reading.
            assert_eq!(selection::select(&model, &compose)?, [] as [&str; 0]);
            let services = selection::legacy_services(&declared, &compose);
            assert_eq!(services, ["app", "db"]);
            // Computed by the release before multiple files, from the same file,
            // model bytes, and workspace service.
            assert_eq!(
                fingerprint(
                    RESET,
                    &services,
                    &inputs(model.digest, &service, &lifecycle)
                )?,
                "compose-v2:f5ecf8534d8e03b6ee6ca22a0fedb7e2639ae5e43b392a581da91b0d214c0cad",
                "{files}"
            );
        }
        Ok(())
    }

    #[test]
    fn multiple_file_fingerprint_covers_every_occurrence() -> Result<()> {
        let (model, services) = profiled_selection()?;
        let service = demo_service(crate::naming::hashed_container_name("demo", "local")?);
        let lifecycle = LifecycleConfig::default();
        let inputs = inputs(model.digest, &service, &lifecycle);
        let base: [u8; 32] = Sha256::digest(PROFILED).into();
        let dev: [u8; 32] = Sha256::digest("services:\n  app: {environment: {MODE: dev}}\n").into();
        let entries = [
            (0, "compose.yaml", base),
            (1, ".devcontainer/compose.dev.yml", dev),
        ];
        let fingerprint = fingerprint_v3(&entries, &services, &inputs)?;
        assert_eq!(
            fingerprint,
            "compose-v3:0a6cfd20219435d2cbd08e12d424699988a94a22a756d88afc0f329fb90189d4"
        );
        let edited: [u8; 32] = Sha256::digest("services: {}\n").into();
        for changed in [
            vec![
                (0, ".devcontainer/compose.dev.yml", dev),
                (1, "compose.yaml", base),
            ],
            vec![(0, "compose.yaml", base)],
            vec![
                (0, "compose.yaml", base),
                (1, ".devcontainer/compose.dev.yml", dev),
                (2, ".devcontainer/compose.dev.yml", dev),
            ],
            vec![
                (0, "compose.yaml", base),
                (1, ".devcontainer/compose.dev.yml", edited),
            ],
            vec![(0, "compose.yaml", base), (1, "compose.dev.yml", dev)],
        ] {
            // The merged model digest is unchanged in every case.
            assert_ne!(
                fingerprint_v3(&changed, &services, &inputs)?,
                fingerprint,
                "{changed:?}"
            );
        }
        Ok(())
    }
}
