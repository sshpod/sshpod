//! Validate the provider-side Compose file and prepare the workspace service override.

use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    devcontainer::{ComposeConfig, Variables},
    podman::ComposeProject,
    provider::{Executor, Provider},
};

use super::super::{
    Project, container_name, environment::add_workspace_markers, join_path, plan::hex_digest,
    resolved_container_environment, substituted_workspace_folder,
};

const MAX_COMPOSE_BYTES: usize = 1024 * 1024;

pub(super) struct ComposePlan {
    pub(super) file: String,
    pub(super) folder: String,
    pub(super) fingerprint: String,
    pub(super) override_file: Vec<u8>,
    pub(super) services: Vec<String>,
}

#[derive(Serialize)]
struct WorkspaceService {
    container_name: String,
    working_dir: String,
    environment: BTreeMap<String, String>,
    volumes: [Value; 1],
    labels: BTreeMap<&'static str, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

impl ComposePlan {
    pub(super) fn resolve(
        executor: &Executor,
        project: &Project,
        workspace: &str,
        compose: &ComposeConfig,
        namespace: &str,
    ) -> Result<Self> {
        let [relative] = compose.files.as_slice() else {
            anyhow::bail!("sshpod supports one dockerComposeFile per workspace");
        };
        let source = project.root();
        let file = compose_file(executor, &source, &project.config_directory(), relative)?;
        let contents = read_compose(executor, &file)?;
        let services = selected_services(&contents, compose)?;
        let resolved = ComposeProject {
            name: namespace,
            file: &file,
        }
        .model_digest(executor)?;
        let folder = substituted_workspace_folder(executor, project.config(), &source, workspace)?;
        ensure!(
            Path::new(&folder).is_absolute() && !folder.chars().any(char::is_control),
            "workspaceFolder must resolve to an absolute path"
        );
        let mut service = workspace_service(executor, project, workspace, &source, &folder)?;
        let lifecycle = &project.config().lifecycle;
        let input = serde_json::to_vec(&(
            &contents,
            resolved,
            &compose.service,
            &service,
            &services,
            [
                &lifecycle.on_create,
                &lifecycle.update_content,
                &lifecycle.post_create,
            ],
        ))?;
        let fingerprint = hex_digest("compose-v2:", &Sha256::digest(input))?;
        service
            .labels
            .insert("sshpod.fingerprint", fingerprint.clone());
        let override_file =
            serde_json::to_vec(&json!({"services": {(&compose.service): service}}))?;
        Ok(Self {
            file,
            folder,
            fingerprint,
            override_file,
            services,
        })
    }
}

fn workspace_service(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    source: &str,
    folder: &str,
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
    Ok(WorkspaceService {
        container_name: container_name(workspace, provider),
        working_dir: literal(folder),
        environment,
        volumes: [json!({
            "type": "bind",
            "source": literal(source),
            "target": literal(folder),
        })],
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

fn compose_file(
    executor: &Executor,
    root: &str,
    directory: &str,
    relative: &str,
) -> Result<String> {
    let file = canonical(executor, &join_path(directory, relative))?;
    let root = canonical(executor, root)?;
    ensure!(
        Path::new(&file).starts_with(&root) && file != root,
        "dockerComposeFile must resolve to a file within the workspace checkout"
    );
    Ok(file)
}

fn canonical(executor: &Executor, path: &str) -> Result<String> {
    let path = match executor.provider() {
        Provider::Local { .. } => {
            let path = std::fs::canonicalize(path).context("resolve Compose path")?;
            path.into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("Compose path is not UTF-8"))?
        }
        Provider::Ssh { .. } => {
            let output = executor.run_status("realpath", &["--".into(), path.into()])?;
            ensure!(
                output.status.success(),
                "could not resolve Compose path on provider {:?}",
                executor.provider_name()
            );
            output
                .stdout
                .strip_suffix('\n')
                .unwrap_or(&output.stdout)
                .to_owned()
        }
    };
    ensure!(
        Path::new(&path).is_absolute() && !path.chars().any(char::is_control),
        "invalid Compose path"
    );
    Ok(path)
}

fn read_compose(executor: &Executor, path: &str) -> Result<String> {
    let limit = MAX_COMPOSE_BYTES + 1;
    let contents = match executor.provider() {
        Provider::Local { .. } => {
            ensure!(
                Path::new(path).is_file(),
                "dockerComposeFile must be a regular file"
            );
            let mut contents = String::new();
            File::open(path)?
                .take(limit as u64)
                .read_to_string(&mut contents)?;
            contents
        }
        Provider::Ssh { .. } => {
            let file = executor.run_status("test", &["-f".into(), path.into()])?;
            ensure!(
                file.status.success(),
                "dockerComposeFile must be a regular file"
            );
            let result = executor.run_status(
                "head",
                &["-c".into(), limit.to_string(), "--".into(), path.into()],
            )?;
            ensure!(
                result.status.success(),
                "could not read dockerComposeFile on provider {:?}",
                executor.provider_name()
            );
            result.stdout
        }
    };
    ensure!(
        contents.len() <= MAX_COMPOSE_BYTES,
        "dockerComposeFile exceeds the 1 MiB limit"
    );
    Ok(contents)
}

fn selected_services(contents: &str, compose: &ComposeConfig) -> Result<Vec<String>> {
    let doc = serde_saphyr::from_str::<Value>(contents)
        .map_err(|_| anyhow::anyhow!("dockerComposeFile must be a valid YAML mapping"))?;
    ensure!(
        doc.get("include").is_none(),
        "Compose include is not supported"
    );
    let declared = doc
        .get("services")
        .and_then(Value::as_object)
        .context("dockerComposeFile has no services mapping")?;
    for service in declared.values() {
        ensure!(
            service.get("container_name").is_none() && service.get("extends").is_none(),
            "Compose container_name and extends are not supported"
        );
    }
    let validate = |service: &str| {
        ensure!(
            !service.starts_with('-')
                && service
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && declared.contains_key(service),
            "invalid or undefined Compose service {service:?}"
        );
        Ok(())
    };
    validate(&compose.service)?;
    let default_services;
    let services = if let Some(services) = &compose.run_services {
        services
    } else if has_profiles(declared.get(&compose.service)) {
        // An explicit service target enables its profile while still starting
        // the services Compose would select by default.
        default_services = declared
            .iter()
            .filter(|(_, service)| !has_profiles(Some(service)))
            .map(|(name, _)| name.clone())
            .collect();
        &default_services
    } else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::with_capacity(services.len() + 1);
    selected.push(compose.service.clone());
    for service in services {
        validate(service)?;
        if !selected.contains(service) {
            selected.push(service.clone());
        }
    }
    Ok(selected)
}

fn has_profiles(service: Option<&Value>) -> bool {
    service
        .and_then(|value| value.get("profiles"))
        .and_then(Value::as_array)
        .is_some_and(|profiles| !profiles.is_empty())
}
