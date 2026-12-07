mod lifecycle;
mod plan;
mod startup;
mod status;
pub(crate) use status::status;
mod selection;
mod session;
pub(crate) use session::enter;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::{Config, Store, WorkspaceTarget},
    devcontainer::{
        self, ConfigOrigin, ContainerSource, Diagnostic, LifecycleCommand, Mount,
        NormalizedDevContainer,
    },
    podman,
    provider::{Executor, Provider, validate_name},
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ObservedState {
    Running,
    Stopped,
    Missing,
    Unreachable,
    Error,
}

#[derive(Debug)]
pub(crate) struct TargetStatus {
    pub(crate) provider: String,
    pub(crate) state: ObservedState,
}

#[derive(Debug)]
pub(crate) struct WorkspaceStatus {
    pub(crate) workspace: String,
    pub(crate) targets: Vec<TargetStatus>,
}

#[derive(Debug)]
pub(crate) struct UpResult {
    pub(crate) workspace: String,
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) operation: &'static str,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) legacy: bool,
}

#[derive(Debug)]
pub(crate) struct DownResult {
    pub(crate) workspace: String,
    pub(crate) provider: String,
    pub(crate) container: String,
    pub(crate) already_stopped: bool,
}

#[derive(Clone, Debug)]
struct ResolvedTarget {
    provider_name: String,
    provider: Provider,
    source: String,
    devcontainer: Option<String>,
}

#[derive(Debug)]
enum Project {
    Local {
        root: PathBuf,
        config_directory: PathBuf,
        config_path: String,
        config: NormalizedDevContainer,
    },
    Remote {
        root: String,
        config_directory: String,
        config_path: String,
        config: NormalizedDevContainer,
    },
}

impl Project {
    fn root(&self) -> String {
        match self {
            Self::Local { root, .. } => root.display().to_string(),
            Self::Remote { root, .. } => root.clone(),
        }
    }

    fn config_directory(&self) -> String {
        match self {
            Self::Local {
                config_directory, ..
            } => config_directory.display().to_string(),
            Self::Remote {
                config_directory, ..
            } => config_directory.clone(),
        }
    }

    fn config_path(&self) -> &str {
        match self {
            Self::Local { config_path, .. } | Self::Remote { config_path, .. } => config_path,
        }
    }

    const fn config(&self) -> &NormalizedDevContainer {
        match self {
            Self::Local { config, .. } | Self::Remote { config, .. } => config,
        }
    }
}

pub(crate) fn up(
    store: &Store,
    workspace_name: &str,
    requested_provider: Option<&str>,
    requested_devcontainer: Option<&str>,
    current_directory: &Path,
) -> Result<UpResult> {
    validate_name(workspace_name, "workspace")?;
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let target = resolve_up_target(
        &mut config,
        workspace_name,
        requested_provider,
        current_directory,
    )?;

    let executor = Executor::new(&target.provider_name, &target.provider);
    let source = prepare_source(&executor, workspace_name, &target)?;
    let project = load_project(
        &executor,
        &source,
        requested_devcontainer,
        target.devcontainer.as_deref(),
    )?;
    ensure_runtime_supported(project.config())?;
    podman::check_available(&executor)?;
    startup::start_project(store, &mut config, &executor, workspace_name, &project)
}

pub(crate) fn down(
    store: &Store,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<DownResult> {
    validate_name(workspace_name, "workspace")?;
    let _lock = store.lock()?;
    let config = store.load()?;
    let target = resolve_configured_target(&config, workspace_name, requested_provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    podman::check_available(&executor)?;
    let container = container_name(workspace_name, &target.provider_name);
    let current =
        podman::managed_container(&executor, &container, workspace_name)?.with_context(|| {
            format!(
                "workspace {workspace_name:?} has no container on provider {:?}",
                target.provider_name
            )
        })?;
    let already_stopped = current.is_stopped();
    if !already_stopped {
        ensure!(
            current.status == "running",
            "container {container} is {}; cannot stop it",
            current.status
        );
        podman::stop(&executor, &current.id)?;
    }
    Ok(DownResult {
        workspace: workspace_name.to_owned(),
        provider: target.provider_name,
        container,
        already_stopped,
    })
}

pub(crate) fn list(store: &Store) -> Result<Vec<WorkspaceStatus>> {
    let config = store.load()?;
    let mut workspaces = Vec::new();
    for (workspace_name, workspace) in &config.workspaces {
        let mut targets = Vec::new();
        for provider_name in workspace.targets.keys() {
            let state = observe_target(&config, workspace_name, provider_name);
            targets.push(TargetStatus {
                provider: provider_name.clone(),
                state,
            });
        }
        workspaces.push(WorkspaceStatus {
            workspace: workspace_name.clone(),
            targets,
        });
    }
    Ok(workspaces)
}

fn resolve_up_target(
    config: &mut Config,
    workspace_name: &str,
    requested_provider: Option<&str>,
    current_directory: &Path,
) -> Result<ResolvedTarget> {
    let provider_name = if let Some(name) = requested_provider {
        name.to_owned()
    } else {
        let candidates = config.workspaces.get(workspace_name).map_or_else(
            || config.providers.keys().cloned().collect::<Vec<_>>(),
            |workspace| workspace.targets.keys().cloned().collect(),
        );
        ensure!(
            !candidates.is_empty(),
            "no providers configured; run `sshpod provider add local --type local`"
        );
        selection::choose_provider(workspace_name, &candidates, preferred(config, &candidates))?
    };
    let provider = config
        .providers
        .get(&provider_name)
        .with_context(|| format!("provider {provider_name:?} does not exist"))?
        .clone();
    if let Some(target) = config
        .workspaces
        .get(workspace_name)
        .and_then(|workspace| workspace.targets.get(&provider_name))
    {
        return Ok(ResolvedTarget {
            provider_name,
            provider,
            source: target.source.clone(),
            devcontainer: target.devcontainer.clone(),
        });
    }
    let source = infer_source(&provider, current_directory)?;
    insert_target(config, workspace_name, &provider_name, &source);
    Ok(ResolvedTarget {
        provider_name,
        provider,
        source,
        devcontainer: None,
    })
}

fn preferred<'a>(config: &'a Config, candidates: &[String]) -> Option<&'a str> {
    config
        .default_provider
        .as_deref()
        .filter(|name| candidates.iter().any(|candidate| candidate == name))
}

fn resolve_configured_target(
    config: &Config,
    workspace_name: &str,
    requested_provider: Option<&str>,
) -> Result<ResolvedTarget> {
    let workspace = config
        .workspaces
        .get(workspace_name)
        .with_context(|| format!("workspace {workspace_name:?} is not configured; use sshpod up {workspace_name} from its checkout"))?;
    let candidates = workspace.targets.keys().cloned().collect::<Vec<_>>();
    let provider_name = selection::choose_provider(
        workspace_name,
        &candidates,
        requested_provider.or_else(|| preferred(config, &candidates)),
    )?;
    let provider = config
        .providers
        .get(&provider_name)
        .context("workspace target references a missing provider")?
        .clone();
    let target = workspace
        .targets
        .get(&provider_name)
        .context("selected workspace target disappeared")?;
    Ok(ResolvedTarget {
        provider_name,
        provider,
        source: target.source.clone(),
        devcontainer: target.devcontainer.clone(),
    })
}

fn infer_source(provider: &Provider, current_directory: &Path) -> Result<String> {
    match provider {
        Provider::Local { .. } => Ok(current_directory
            .canonicalize()
            .with_context(|| {
                format!(
                    "failed to resolve current directory {}",
                    current_directory.display()
                )
            })?
            .display()
            .to_string()),
        Provider::Ssh { .. } => {
            let output = Command::new("git")
                .current_dir(current_directory)
                .args(["config", "--get", "remote.origin.url"])
                .stdin(Stdio::null())
                .output()
                .context("could not execute git to discover the workspace origin")?;
            ensure!(
                output.status.success(),
                "cannot infer an SSH workspace source: current directory has no Git origin; add the workspace target to {}",
                Store::discover()?.path().display()
            );
            let source = String::from_utf8(output.stdout)
                .context("Git origin URL is not valid UTF-8")?
                .trim()
                .to_owned();
            ensure!(
                is_git_source(&source)
                    && !Path::new(&source).is_absolute()
                    && !source.starts_with("file:"),
                "automatic SSH checkout needs a network Git origin; configure an absolute remote source explicitly"
            );
            Ok(source)
        }
    }
}

fn insert_target(config: &mut Config, workspace: &str, provider: &str, source: &str) {
    config
        .workspaces
        .entry(workspace.to_owned())
        .or_default()
        .targets
        .insert(
            provider.to_owned(),
            WorkspaceTarget {
                source: source.to_owned(),
                devcontainer: None,
                pending_hook: None,
            },
        );
}

fn checkout_path(executor: &Executor, workspace: &str, target: &ResolvedTarget) -> Result<String> {
    if matches!(target.provider, Provider::Ssh { .. }) && is_git_source(&target.source) {
        let home = executor.run("pwd", &[])?;
        return Ok(format!(
            "{home}/.local/share/sshpod/workspaces/{}-{}",
            sanitize(workspace),
            sanitize(&target.provider_name)
        ));
    }
    Ok(target.source.clone())
}

fn prepare_source(executor: &Executor, workspace: &str, target: &ResolvedTarget) -> Result<String> {
    match target.provider {
        Provider::Local { .. } => Ok(target.source.clone()),
        Provider::Ssh { .. } if is_git_source(&target.source) => {
            let destination = checkout_path(executor, workspace, target)?;
            let parent = Path::new(&destination)
                .parent()
                .and_then(Path::to_str)
                .context("invalid checkout path")?;
            let canonical =
                executor.run("realpath", &["-m".into(), "--".into(), destination.clone()])?;
            ensure!(
                canonical == destination,
                "remote checkout path traverses a symbolic link"
            );
            let probe = executor.run_status("test", &["-e".into(), destination.clone()])?;
            match probe.status.code() {
                Some(0) => {
                    let root = executor.run(
                        "git",
                        &[
                            "-C".into(),
                            destination.clone(),
                            "rev-parse".into(),
                            "--show-toplevel".into(),
                        ],
                    )?;
                    ensure!(
                        root == destination,
                        "existing checkout is not the expected repository root"
                    );
                    let origin = executor.run(
                        "git",
                        &[
                            "-C".into(),
                            destination.clone(),
                            "config".into(),
                            "--get".into(),
                            "remote.origin.url".into(),
                        ],
                    )?;
                    ensure!(
                        origin == target.source,
                        "existing remote checkout has a different Git origin; use a different workspace name"
                    );
                }
                Some(1) => {
                    executor.run("mkdir", &["-p".into(), "--".into(), parent.to_owned()])?;
                    executor.run(
                        "git",
                        &[
                            "clone".into(),
                            "--".into(),
                            target.source.clone(),
                            destination.clone(),
                        ],
                    )?;
                }
                _ => bail!(
                    "could not inspect the remote checkout on provider {:?} ({})",
                    target.provider_name,
                    probe.status
                ),
            }
            Ok(destination)
        }
        Provider::Ssh { .. } => {
            ensure!(
                Path::new(&target.source).is_absolute(),
                "SSH workspace source must be a Git URL or an absolute remote path"
            );
            Ok(target.source.clone())
        }
    }
}

fn load_project(
    executor: &Executor,
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
) -> Result<Project> {
    match executor.provider() {
        Provider::Local { .. } => load_local_project(source, requested, persisted),
        Provider::Ssh { .. } => load_remote_project(executor, source, requested, persisted),
    }
}

fn load_local_project(
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
) -> Result<Project> {
    let candidates = devcontainer::discover(Path::new(source))?;
    let paths = candidates
        .iter()
        .map(|candidate| candidate.relative_path.clone())
        .collect::<Vec<_>>();
    ensure_config_candidates(&paths, source)?;
    let choice = selection::choose_config(source, &paths, requested, persisted)?;
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.relative_path == choice.path)
        .context("selected Dev Container configuration disappeared")?;
    let parsed = devcontainer::load_candidate(candidate)?;
    let config_directory = parsed.origin.config_dir.clone();
    let root = candidate.workspace_root.clone();
    let config = parsed.validate()?;
    Ok(Project::Local {
        root,
        config_directory,
        config_path: choice.path,
        config,
    })
}

fn load_remote_project(
    executor: &Executor,
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
) -> Result<Project> {
    let relative = if let Some(path) = requested.or(persisted) {
        ensure!(
            matches!(
                path,
                devcontainer::PRIMARY_CONFIG | devcontainer::ROOT_CONFIG
            ) || is_nested_config_path(path),
            "selected Dev Container configuration must be a workspace-relative discovery path"
        );
        let probe = executor.run_status_in(Some(source), "test", &["-f".into(), path.into()])?;
        ensure!(
            probe.status.success(),
            "cannot read selected Dev Container configuration {path:?} on provider {:?} ({}); use --config to select another",
            executor.provider_name(),
            probe.status
        );
        path.to_owned()
    } else {
        let candidates = remote_config_candidates(executor, source)?;
        ensure_config_candidates(&candidates, source)?;
        selection::choose_config(source, &candidates, None, None)?.path
    };
    let path = join_path(source, &relative);
    let contents = executor.run("cat", &["--".into(), path.clone()])?;
    let origin = ConfigOrigin::from_path(PathBuf::from(&path), Some(PathBuf::from(source)));
    let config = devcontainer::parse_bytes(origin, contents.as_bytes())?.validate()?;
    let config_directory = Path::new(&path)
        .parent()
        .context("remote devcontainer path has no parent")?
        .display()
        .to_string();
    Ok(Project::Remote {
        root: source.to_owned(),
        config_directory,
        config_path: relative,
        config,
    })
}

fn ensure_config_candidates(candidates: &[String], source: &str) -> Result<()> {
    ensure!(
        !candidates.is_empty(),
        "no Dev Container configuration found in workspace source {source:?}; checked {}, {}, and {}",
        devcontainer::PRIMARY_CONFIG,
        devcontainer::ROOT_CONFIG,
        devcontainer::NESTED_CONFIG_PATTERN
    );
    Ok(())
}

fn remote_config_candidates(executor: &Executor, source: &str) -> Result<Vec<String>> {
    let mut candidates = Vec::new();
    for relative in devcontainer::config_relative_paths() {
        let probe = executor.run_status_in(
            Some(source),
            "test",
            &["-f".to_owned(), relative.to_owned()],
        )?;
        if probe.status.success() {
            candidates.push(relative.to_owned());
            continue;
        }
        if probe.status.code() != Some(1) {
            bail!(
                "failed to inspect devcontainer config on provider {:?} ({}): {}",
                executor.provider_name(),
                probe.status,
                probe.stderr.trim()
            );
        }
    }

    let directory_probe = executor.run_status_in(
        Some(source),
        "test",
        &["-d".to_owned(), ".devcontainer".to_owned()],
    )?;
    if directory_probe.status.success() {
        let output = executor.run_in(
            Some(source),
            "find",
            &[
                ".devcontainer".to_owned(),
                "-mindepth".to_owned(),
                "2".to_owned(),
                "-maxdepth".to_owned(),
                "2".to_owned(),
                "-type".to_owned(),
                "f".to_owned(),
                "-name".to_owned(),
                "devcontainer.json".to_owned(),
                "-print".to_owned(),
            ],
        )?;
        candidates.extend(parse_nested_candidates(&output)?);
    } else if directory_probe.status.code() != Some(1) {
        bail!(
            "failed to inspect devcontainer directory on provider {:?} ({}): {}",
            executor.provider_name(),
            directory_probe.status,
            directory_probe.stderr.trim()
        );
    }
    Ok(candidates)
}

fn parse_nested_candidates(output: &str) -> Result<Vec<String>> {
    let mut candidates = output
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            ensure!(
                is_nested_config_path(line),
                "remote Dev Container discovery returned unsupported path {line:?}"
            );
            Ok(line.to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    candidates.sort();
    candidates.dedup();
    Ok(candidates)
}

fn is_nested_config_path(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(".devcontainer"), Some(folder), Some("devcontainer.json"), None)
            if !folder.is_empty() && !matches!(folder, "." | "..")
    )
}

/// Keep schema support separate from runtime support. Parsing a valid Dev
/// Container configuration must not silently discard behavior that the current
/// Podman orchestration layer cannot honor yet.
fn supported_user_namespace(args: &[String]) -> bool {
    let [option] = args else {
        return args.is_empty();
    };
    if option == "--userns=keep-id" {
        return true;
    }
    let Some((uid, gid)) = option
        .strip_prefix("--userns=keep-id:uid=")
        .and_then(|s| s.split_once(",gid="))
    else {
        return false;
    };
    [uid, gid].iter().all(|id| {
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u32>().is_ok()
    })
}

fn ensure_runtime_supported(config: &NormalizedDevContainer) -> Result<()> {
    let mut unsupported = Vec::new();

    match &config.source {
        ContainerSource::Image(_) => {}
        ContainerSource::Build(build) => {
            if !build.cache_from.is_empty() {
                unsupported.push("build.cacheFrom");
            }
            if !build.options.is_empty() {
                unsupported.push("build.options");
            }
            if !build.extensions.is_empty() {
                unsupported.push("unknown legacy build options");
            }
        }
        ContainerSource::Compose(_) => unsupported.push("dockerComposeFile"),
        ContainerSource::Unspecified => unsupported.push("an image or Dockerfile source"),
    }

    if !supported_user_namespace(&config.runtime.run_args) {
        unsupported.push("runArgs");
    }
    if config.runtime.override_command == Some(false) {
        unsupported.push("overrideCommand=false");
    }
    if config.explicitly_set.contains("shutdownAction") {
        unsupported.push("shutdownAction");
    }
    if config.runtime.init {
        unsupported.push("init");
    }
    if config.runtime.privileged {
        unsupported.push("privileged");
    }
    if !config.runtime.cap_add.is_empty() {
        unsupported.push("capAdd");
    }
    if !config.runtime.security_opt.is_empty() {
        unsupported.push("securityOpt");
    }
    if config
        .workspace
        .mounts
        .iter()
        .any(|mount| matches!(mount, Mount::Object { .. }))
    {
        unsupported.push("object-form mounts");
    }
    if !config.ports.forward.is_empty()
        || !config.ports.attributes.is_empty()
        || config.ports.other_attributes.is_some()
        || !config.ports.app.is_empty()
    {
        unsupported.push("port configuration");
    }
    if !config.features.declarations.is_empty()
        || !config.features.override_install_order.is_empty()
    {
        unsupported.push("Features");
    }
    if config.host_requirements.is_some() {
        unsupported.push("hostRequirements");
    }
    if config.lifecycle.post_attach.is_some() {
        unsupported.push("postAttachCommand");
    }
    if config.explicitly_set.contains("waitFor") {
        unsupported.push("waitFor");
    }
    if config.explicitly_set.contains("updateRemoteUserUID") {
        unsupported.push("updateRemoteUserUID");
    }
    if config.explicitly_set.contains("userEnvProbe") {
        unsupported.push("userEnvProbe");
    }
    if config.environment.remote.values().any(Option::is_none) {
        unsupported.push("null remoteEnv values");
    }
    append_parallel_lifecycle(config, &mut unsupported);

    ensure!(
        unsupported.is_empty(),
        "Dev Container configuration parsed successfully, but sshpod's container runtime does not support yet: {}",
        unsupported.join(", ")
    );
    Ok(())
}

fn append_parallel_lifecycle(config: &NormalizedDevContainer, unsupported: &mut Vec<&'static str>) {
    for (name, command) in [
        ("initializeCommand", config.lifecycle.initialize.as_ref()),
        ("onCreateCommand", config.lifecycle.on_create.as_ref()),
        (
            "updateContentCommand",
            config.lifecycle.update_content.as_ref(),
        ),
        ("postCreateCommand", config.lifecycle.post_create.as_ref()),
        ("postStartCommand", config.lifecycle.post_start.as_ref()),
    ] {
        if command.is_some_and(|command| matches!(command, LifecycleCommand::Parallel(_))) {
            unsupported.push(name);
        }
    }
}

fn substituted_workspace_folder(
    executor: &Executor,
    config: &NormalizedDevContainer,
    source: &str,
    workspace: &str,
) -> Result<String> {
    let default = format!("/workspaces/{}", sanitize(workspace));
    let value = config.workspace.folder.as_deref().unwrap_or(&default);
    devcontainer::substitute(
        value,
        source,
        &default,
        workspace,
        |key| executor.environment(key),
        None,
    )
}

fn resolved_mounts(
    executor: &Executor,
    config: &NormalizedDevContainer,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<Vec<String>> {
    ensure!(
        !source.contains(','),
        "workspace source paths containing commas are not supported yet"
    );
    let workspace_mount = if let Some(mount) = &config.workspace.mount {
        devcontainer::substitute(
            mount,
            source,
            workspace_folder,
            workspace,
            |key| executor.environment(key),
            None,
        )?
    } else {
        format!("type=bind,source={source},target={workspace_folder}")
    };
    let mut mounts = vec![workspace_mount];
    for mount in &config.workspace.mounts {
        let Mount::String(mount) = mount else {
            bail!("object-form mounts are not supported by the runtime yet");
        };
        mounts.push(devcontainer::substitute(
            mount,
            source,
            workspace_folder,
            workspace,
            |key| executor.environment(key),
            None,
        )?);
    }
    Ok(mounts)
}

fn resolved_container_environment(
    executor: &Executor,
    environment: &BTreeMap<String, String>,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<BTreeMap<String, String>> {
    environment
        .iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                devcontainer::substitute(
                    value,
                    source,
                    workspace_folder,
                    workspace,
                    |key| executor.environment(key),
                    None,
                )?,
            ))
        })
        .collect()
}

fn resolved_remote_environment(
    executor: &Executor,
    id: &str,
    environment: &BTreeMap<String, Option<String>>,
    source: &str,
    workspace_folder: &str,
    workspace: &str,
) -> Result<BTreeMap<String, Option<String>>> {
    ensure!(
        environment.values().all(Option::is_some),
        "null remoteEnv values are not supported"
    );
    let container_env = if environment
        .values()
        .flatten()
        .any(|v| v.contains("${containerEnv:"))
    {
        podman::environment(executor, id)?
    } else {
        Vec::new()
    };
    environment
        .iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                value
                    .as_deref()
                    .map(|value| {
                        devcontainer::substitute(
                            value,
                            source,
                            workspace_folder,
                            workspace,
                            |key| executor.environment(key),
                            Some(&container_env),
                        )
                    })
                    .transpose()?,
            ))
        })
        .collect()
}

fn observe_target(config: &Config, workspace: &str, provider_name: &str) -> ObservedState {
    let Some(provider) = config.providers.get(provider_name) else {
        return ObservedState::Error;
    };
    let executor = Executor::new(provider_name, provider);
    if let Err(error) = podman::check_available(&executor) {
        return if error.to_string().contains("unreachable") {
            ObservedState::Unreachable
        } else {
            ObservedState::Error
        };
    }
    match podman::managed_container(
        &executor,
        &container_name(workspace, provider_name),
        workspace,
    ) {
        Ok(Some(container)) if container.status == "running" => ObservedState::Running,
        Ok(Some(container)) if container.is_stopped() => ObservedState::Stopped,
        Ok(None) => ObservedState::Missing,
        Err(error) if error.to_string().contains("unreachable") => ObservedState::Unreachable,
        Ok(Some(_)) | Err(_) => ObservedState::Error,
    }
}

pub(crate) fn container_name(workspace: &str, provider: &str) -> String {
    format!("sshpod-{}-{}", sanitize(workspace), sanitize(provider))
}

fn sanitize(value: &str) -> String {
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

fn join_path(base: &str, relative: &str) -> String {
    let relative = Path::new(relative);
    if relative.is_absolute() {
        relative.display().to_string()
    } else {
        PathBuf::from(base).join(relative).display().to_string()
    }
}

fn is_git_source(source: &str) -> bool {
    ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
        || source.split_once(':').is_some_and(|(host, path)| {
            !path.is_empty()
                && !path.starts_with(':')
                && !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use anyhow::Context;

    use crate::devcontainer::{ConfigOrigin, parse_bytes};

    use super::{container_name, ensure_runtime_supported, is_git_source, parse_nested_candidates};

    #[test]
    fn deterministic_container_names_include_provider() {
        assert_eq!(
            container_name("My.Workspace", "sand_box"),
            "sshpod-my-workspace-sand_box"
        );
        assert_eq!(
            container_name("My.Workspace", "sand_box"),
            container_name("My.Workspace", "sand_box")
        );
    }

    #[test]
    fn recognizes_remote_git_sources() {
        assert!(is_git_source("git@github.com:owner/repository.git"));
        assert!(is_git_source("https://github.com/owner/repository"));
        assert!(!is_git_source(".local/share/project"));
    }

    #[test]
    fn parses_sorted_one_level_remote_config_candidates() -> anyhow::Result<()> {
        assert_eq!(
            parse_nested_candidates(
                ".devcontainer/rust/devcontainer.json\n.devcontainer/go/devcontainer.json"
            )?,
            [
                ".devcontainer/go/devcontainer.json",
                ".devcontainer/rust/devcontainer.json"
            ]
        );
        assert!(parse_nested_candidates(".devcontainer/rust/deeper/devcontainer.json").is_err());
        Ok(())
    }

    #[test]
    fn runtime_gate_accepts_simple_images_and_rejects_parsed_features() -> anyhow::Result<()> {
        let simple = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("simple.jsonc"), None),
            br#"{"image":"alpine"}"#,
        )?
        .validate()?;
        ensure_runtime_supported(&simple)?;

        let features = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("features.jsonc"), None),
            br#"{"image":"alpine","features":{"example/feature:1":{}}}"#,
        )?
        .validate()?;
        let error = ensure_runtime_supported(&features)
            .err()
            .context("Features should be rejected by the runtime gate")?;
        assert!(error.to_string().contains("Features"));
        Ok(())
    }
}
