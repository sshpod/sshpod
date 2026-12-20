use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    Project, default_mount::DefaultMountSource, join_path, logs, resolved_container_environment,
    resolved_mounts, substituted_workspace_folder,
};
use crate::{
    config::{RestartPolicy, Store},
    devcontainer::{self, ContainerSource, RuntimeOptions, feature_metadata::FeatureRuntime},
    identity::{Automatic, Ids},
    podman,
    provider::{Executor, Provider},
};

mod drift;

/// Hash only resolved creation inputs. Per-session environment and user
/// settings are read when a command starts and need no replacement.
pub(super) struct CreationPlan<'a> {
    project: &'a Project,
    pub(super) forward_agent: bool,
    pub(super) mapped_secrets: bool,
    restart: RestartPolicy,
    image: Image,
    features: Option<super::features::FeaturePlan<'a>>,
    pub(super) mounts: Vec<String>,
    pub(super) default_mount_selinux: bool,
    pub(super) environment: BTreeMap<String, String>,
    // Keep the fingerprint compatible with containers created before these
    // workspace markers were added.
    workspace_uid: String,
    user: Option<&'a str>,
    image_user_default: Option<String>,
    pub(super) folder: String,
    /// The project's settings. Only these enter the fingerprint: Feature
    /// contributions derive from fingerprinted inputs.
    pub(super) runtime: RuntimeOptions,
    /// Authorized Feature contributions and the project's settings merged
    /// with them, when any Feature contributes.
    with_features: Option<(FeatureRuntime, RuntimeOptions)>,
    pub(super) command: podman::ContainerCommand,
    pub(super) mapping: Option<crate::identity::Mapping>,
    create_hooks: [Option<&'a crate::devcontainer::LifecycleCommand>; 3],
}

#[derive(Clone, Copy)]
pub(super) enum PlanPurpose {
    Create,
    Resume,
}

// These fields and their order belong to the v1 digest, not the status JSON.
#[derive(Serialize)]
struct FingerprintIds {
    uid: u32,
    gid: u32,
}

impl From<Ids> for FingerprintIds {
    fn from(ids: Ids) -> Self {
        Self {
            uid: ids.uid,
            gid: ids.gid,
        }
    }
}

#[derive(Serialize)]
struct FingerprintMapping<'a> {
    session: FingerprintIds,
    process: FingerprintIds,
    origin: &'static str,
    selector: &'a str,
}

impl<'a> From<&'a Automatic> for FingerprintMapping<'a> {
    fn from(mapping: &'a Automatic) -> Self {
        Self {
            session: mapping.session.into(),
            process: mapping.process.into(),
            origin: mapping.origin.key(),
            selector: &mapping.selector,
        }
    }
}

#[derive(Serialize)]
enum Image {
    Registry(String),
    Dockerfile {
        file: String,
        context: String,
        checksum: String,
        args: BTreeMap<String, String>,
        target: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        cache_from: Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
    },
}

impl Image {
    fn resolve(
        executor: &Executor,
        project: &Project,
        vars: &devcontainer::Variables<'_>,
    ) -> Result<Self> {
        Ok(match ImageInputs::resolve(executor, project, vars)? {
            ImageInputs::Registry(image) => Self::Registry(image),
            ImageInputs::Dockerfile {
                file,
                context,
                args,
                target,
                cache_from,
                options,
            } => Self::Dockerfile {
                checksum: dockerfile_checksum(executor, &file)?,
                file,
                context,
                args,
                target,
                cache_from,
                options,
            },
        })
    }
}

/// The image inputs the configuration alone decides. Only the Dockerfile's
/// contents wait for `initializeCommand`, which may generate the file.
enum ImageInputs {
    Registry(String),
    Dockerfile {
        file: String,
        context: String,
        args: BTreeMap<String, String>,
        target: Option<String>,
        cache_from: Vec<String>,
        options: Vec<String>,
    },
}

impl ImageInputs {
    fn resolve(
        executor: &Executor,
        project: &Project,
        vars: &devcontainer::Variables<'_>,
    ) -> Result<Self> {
        let resolve = |value: &str| vars.substitute(value, |key| executor.environment(key), None);
        Ok(match &project.config().source {
            ContainerSource::Image(reference) => {
                let image = resolve(reference)?;
                ensure!(
                    !image.is_empty()
                        && !image.starts_with('-')
                        && !image.chars().any(char::is_whitespace),
                    "invalid container image reference"
                );
                Self::Registry(image)
            }
            ContainerSource::Build(build) => {
                let directory = project.config_directory()?;
                let path = |name: &str, value: &str| -> Result<String> {
                    let path = resolve(value)?;
                    ensure!(
                        !path.is_empty() && !path.chars().any(char::is_control),
                        "build.{name} must be a non-empty path without control characters"
                    );
                    Ok(join_path(directory, &path))
                };
                let file = path("dockerfile", &build.dockerfile)?;
                let context = path("context", &build.context)?;
                let args = resolved_container_environment(
                    executor,
                    &build.args,
                    vars.source,
                    vars.folder,
                    vars.workspace,
                )?;
                ensure!(
                    args.keys().all(|key| !key.is_empty() && !key.contains('=')),
                    "invalid Dockerfile build argument name"
                );
                let target = build.target.as_deref().map(resolve).transpose()?;
                let cache_from = build
                    .cache_from
                    .iter()
                    .map(|v| resolve(v))
                    .collect::<Result<Vec<_>>>()?;
                let options = build
                    .options
                    .iter()
                    .map(|v| resolve(v))
                    .collect::<Result<Vec<_>>>()?;
                let options = podman::build_options(&options)?;
                podman::validate_cache_sources(&cache_from)?;
                Self::Dockerfile {
                    file,
                    context,
                    args,
                    target,
                    cache_from,
                    options,
                }
            }
            _ => bail!("workspace needs an image or Dockerfile"),
        })
    }
}

/// Validate static declarations with the same resolvers used by the full plan
/// and session environment. Local Feature files and container values may only
/// exist after hooks run, so these checks deliberately do not read them.
pub(super) fn check_configuration(project: &Project) -> Result<()> {
    let config = project.config();
    super::features::configured_declarations(config, &|text| Ok(text.to_owned()))?;
    let source = project.root()?;
    let vars = devcontainer::Variables {
        source,
        folder: "",
        workspace: "",
        provider: "",
    };
    for value in config.environment.container.values() {
        vars.substitute(value, |_| Ok(None), None)?;
    }
    for value in config.environment.remote.values().flatten() {
        vars.substitute(value, |_| Ok(None), Some(&[]))?;
    }
    Ok(())
}

/// Check what a new subdirectory binding can check before it is saved: the
/// default mount, through the operation's own policy, and the image inputs.
pub(super) fn check_configured_inputs(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    purpose: PlanPurpose,
) -> Result<()> {
    let (folder, ..) = workspace_mounts(executor, project, workspace, purpose)?;
    let source = project.root()?;
    let vars = devcontainer::Variables {
        source,
        folder: &folder,
        workspace,
        provider: executor.provider_name(),
    };
    ImageInputs::resolve(executor, project, &vars)?;
    Ok(())
}

/// Resolve mounts and compare each fresh default source with the physical root
/// verified earlier in this operation, before trusting it as a bind source.
pub(super) fn workspace_mounts(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    purpose: PlanPurpose,
) -> Result<(String, Option<DefaultMountSource>, Vec<String>)> {
    let config = project.config();
    project.reverify_root(executor)?;
    let source = project.root()?;
    let folder = substituted_workspace_folder(executor, config, source, workspace)?;
    if let Some(reason) = super::environment::workspace_folder_problem(&folder, false) {
        bail!("{reason}");
    }
    let default_source = if config.workspace.mount.is_none() {
        Some(match purpose {
            PlanPurpose::Create => DefaultMountSource::validate(executor, source)?,
            PlanPurpose::Resume => DefaultMountSource::resolve(executor, source)?,
        })
    } else {
        None
    };
    if project.physical_subdir().is_some()
        && let Some(mount) = &default_source
    {
        mount.ensure_source(source)?;
    }
    let mounts = resolved_mounts(
        executor,
        config,
        source,
        &folder,
        workspace,
        default_source.as_ref(),
    )?;
    Ok((folder, default_source, mounts))
}

impl<'a> CreationPlan<'a> {
    /// The restart policy is part of the fingerprint, so every plan that is
    /// compared with a container or creates one takes it here.
    pub(super) fn resolve(
        executor: &Executor,
        project: &'a Project,
        workspace: &str,
        purpose: PlanPurpose,
        runtime: RuntimeOptions,
        restart: RestartPolicy,
    ) -> Result<Self> {
        let mut plan = Self::without_restart(executor, project, workspace, purpose, runtime)?;
        plan.restart = restart;
        Ok(plan)
    }

    fn without_restart(
        executor: &Executor,
        project: &'a Project,
        workspace: &str,
        purpose: PlanPurpose,
        runtime: RuntimeOptions,
    ) -> Result<Self> {
        let config = project.config();
        let source = project.root()?;
        let (folder, default_source, mounts) =
            workspace_mounts(executor, project, workspace, purpose)?;
        let environment = resolved_container_environment(
            executor,
            &config.environment.container,
            source,
            &folder,
            workspace,
        )?;
        let vars = devcontainer::Variables {
            source,
            folder: &folder,
            workspace,
            provider: executor.provider_name(),
        };
        let resolve = |value: &str| vars.substitute(value, |key| executor.environment(key), None);
        let image = Image::resolve(executor, project, &vars)?;
        // Feature options and users were resolved with the project. On SSH
        // they are not expanded again, so a provider value that holds an
        // expression fails the Feature checks instead of reading another
        // variable. The local provider keeps its second pass.
        let features = match executor.provider() {
            Provider::Local { .. } => {
                super::features::FeaturePlan::resolve(executor, project, resolve)?
            }
            Provider::Ssh { .. } => super::features::FeaturePlan::resolve(
                executor,
                project,
                |text| Ok(text.to_owned()),
            )?,
        };
        let hooks = &config.lifecycle;
        Ok(Self {
            project,
            forward_agent: false,
            mapped_secrets: false,
            restart: RestartPolicy::No,
            image,
            features,
            mounts,
            default_mount_selinux: default_source.is_some_and(|source| source.selinux_enabled),
            environment,
            workspace_uid: vars.devcontainer_id()?,
            user: config.environment.container_user.as_deref(),
            image_user_default: None,
            folder,
            runtime,
            with_features: None,
            command: container_command(config),
            mapping: None,
            create_hooks: [
                hooks.on_create.as_ref(),
                hooks.update_content.as_ref(),
                hooks.post_create.as_ref(),
            ],
        })
    }

    pub(super) fn fingerprint(&self) -> Result<String> {
        hex_digest("v1:", &Sha256::digest(self.fingerprint_bytes()?))
    }

    pub(super) fn verify_record(&self, created: &podman::ManagedContainer) -> Result<()> {
        ensure!(
            self.mapping == created.mapping,
            "created container has an invalid user mapping record"
        );
        if let Some(mapping) = &created.mapping {
            crate::progress::emit(
                crate::progress::Level::Info,
                format_args!("User mapping: {}", mapping.description()),
            );
        }
        Ok(())
    }

    fn fingerprint_bytes(&self) -> Result<Vec<u8>> {
        // Preserve the v1 field order and omissions while reading live mounts:
        // the legacy default-mount comparison temporarily swaps the first mount.
        #[derive(Serialize)]
        struct CompatibilityView<'a, 'b> {
            image: &'a Image,
            #[serde(skip_serializing_if = "Option::is_none")]
            features: Option<&'a super::features::FeaturePlan<'b>>,
            mounts: &'a [String],
            environment: &'a BTreeMap<String, String>,
            user: Option<&'a str>,
            folder: &'a str,
            keep_id: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            mapped_namespace: Option<&'a str>,
            create_hooks: &'a [Option<&'b crate::devcontainer::LifecycleCommand>; 3],
            #[serde(skip_serializing_if = "Option::is_none")]
            init: Option<bool>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            security_options: Vec<&'static str>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            cap_add: Vec<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            network_mode: Option<&'static str>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            raw_run_args: Vec<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            user_mapping: Option<FingerprintMapping<'a>>,
            // Present only for `false`, so earlier v1 fingerprints still match.
            #[serde(skip_serializing_if = "Option::is_none")]
            override_command: Option<bool>,
            // Appended last and omitted when empty, so earlier digests match.
            #[serde(skip_serializing_if = "Vec::is_empty")]
            published_ports: Vec<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            restart: Option<RestartPolicy>,
        }
        // This spelling belongs to the persisted v1 fingerprint format.
        let mapped_namespace = match self.runtime.user_namespace() {
            Some(devcontainer::UserNamespace::KeepId(Some(mapping))) => Some(format!(
                "--userns=keep-id:uid={},gid={}",
                mapping.uid(),
                mapping.gid()
            )),
            Some(devcontainer::UserNamespace::KeepId(None)) | None => None,
        };
        Ok(serde_json::to_vec(&CompatibilityView {
            image: &self.image,
            features: self.features.as_ref(),
            mounts: &self.mounts,
            environment: &self.environment,
            user: self.effective_user(),
            folder: &self.folder,
            keep_id: self.runtime.user_namespace().is_some(),
            mapped_namespace: mapped_namespace.as_deref(),
            create_hooks: &self.create_hooks,
            init: self.runtime.init().then_some(true),
            security_options: self
                .runtime
                .security_options()
                .iter()
                .map(|option| option.as_str())
                .collect(),
            cap_add: self
                .runtime
                .cap_add()
                .iter()
                .map(|capability| capability.as_str())
                .collect(),
            network_mode: self
                .runtime
                .network_mode()
                .map(devcontainer::NetworkMode::as_str),
            raw_run_args: self
                .runtime
                .raw_run_args()
                .iter()
                .map(devcontainer::RawRunArg::argument)
                .collect(),
            user_mapping: self
                .mapping
                .as_ref()
                .and_then(crate::identity::Mapping::automatic)
                .map(FingerprintMapping::from),
            override_command: (self.command == podman::ContainerCommand::Image).then_some(false),
            published_ports: self
                .runtime
                .published_ports()
                .iter()
                .map(ToString::to_string)
                .collect(),
            restart: self.restart.recorded(),
        })?)
    }

    pub(super) fn legacy_default_fingerprint(&mut self, source: &str) -> Result<String> {
        let mount = self.mounts.first_mut().context("workspace mount missing")?;
        let current = std::mem::replace(
            mount,
            format!("type=bind,source={source},target={}", self.folder),
        );
        let fingerprint = self.fingerprint();
        *self.mounts.first_mut().context("workspace mount missing")? = current;
        fingerprint
    }

    /// Create the container under `name` and return it once the name proves
    /// it is the one Podman created: owned by this target and, during a
    /// rebuild, labeled with this transaction's token. Podman's printed ID is
    /// never acted on before that check.
    pub(super) fn create(
        &self,
        executor: &Executor,
        name: &str,
        workspace: &str,
        image: &podman::PreparedImage,
        fingerprint: &str,
        options: CreationOptions<'_>,
    ) -> Result<podman::ManagedContainer> {
        let rebuild_token = options.rebuild_token;
        let inventory = options.inventory;
        // Feature metadata and runArgs reject mount options at parse time.
        // These resolved mounts are the repository mounts that reach create.
        let mounts = self.mounts_for_creation()?;
        let secrets = self
            .mapped_secrets
            .then(|| super::secrets::mount(self.project, self, image))
            .transpose()?;
        let runtime = self.effective_runtime();
        let image_defaults = image.metadata.defaults_record()?;
        let mut environment = self.environment.clone();
        super::environment::add_workspace_markers(&mut environment, workspace, &self.workspace_uid);
        let published_ports = super::publish::podman_ports(&self.runtime)?;
        if !published_ports.is_empty() {
            super::publish::require_local_engine(executor)?;
        }
        let agent = self
            .forward_agent
            .then(|| super::agent::create(executor, self.restart, inventory))
            .transpose()?;
        // Accepted limit: another process can replace a path between this last
        // verification and Podman's own bind resolution: the bind source passed
        // to Podman is still a pathname, not an open directory descriptor.
        let creation_details = self.creation_details(options.store, fingerprint);
        let id = self.project.reverify_root(executor).and_then(|()| {
            podman::create(
                executor,
                &podman::ContainerSpec {
                    secrets: secrets.as_deref(),
                    restart: self.restart,
                    name,
                    workspace,
                    provider: executor.provider_name(),
                    image: &image.id,
                    command: self.command,
                    image_user: image.metadata.remote_user.as_deref(),
                    image_defaults: image_defaults.as_ref(),
                    mapping: self
                        .mapping
                        .as_ref()
                        .context("missing user mapping decision")?,
                    fingerprint,
                    creation_details: creation_details.as_deref(),
                    subdir_identity: self.project.subdir_identity()?.as_deref(),
                    rebuild_token,
                    agent: agent.as_ref().map(|generation| podman::AgentMount {
                        generation: generation.name(),
                        source: generation.directory(),
                        relabel: generation.relabel(),
                    }),
                    folder: &self.folder,
                    mounts: &mounts,
                    environment: &environment,
                    user: self.effective_user(),
                    user_namespace: podman_namespace(runtime),
                    init: runtime.init(),
                    security_options: &runtime
                        .security_options()
                        .iter()
                        .map(|option| option.as_str())
                        .collect::<Vec<_>>(),
                    cap_add: runtime.cap_add(),
                    raw_run_args: runtime.raw_run_args(),
                    features: self.with_features.as_ref().map(|(features, _)| features),
                    network_mode: runtime.network_mode().map(|mode| match mode {
                        devcontainer::NetworkMode::Host => podman::NetworkMode::Host,
                    }),
                    published_ports: &published_ports,
                },
                self.private_mount_setting().as_deref(),
            )
            .inspect_err(|_| {
                logs::record_failure("Podman could not create the workspace container");
            })
            .map_err(|error| {
                let failure = if rebuild_token.is_some() {
                    super::publish::Failure::Rebuild
                } else {
                    super::publish::Failure::Create
                };
                super::publish::advise(
                    error,
                    &self.runtime,
                    failure,
                    workspace,
                    executor.provider_name(),
                )
            })
        });
        // A failed cleanup must not replace the creation error.
        let id = match &agent {
            Some(generation) => {
                id.map_err(|error| super::agent::discard(executor, generation, inventory, error))?
            }
            None => id?,
        };
        let created = claim_created(executor, name, workspace, rebuild_token, &id)?;
        podman::verify_created_image_defaults(executor, &created, image_defaults.as_ref())?;
        if !published_ports.is_empty() {
            super::publish::verify_created(executor, &created.id)?;
        }
        Ok(created)
    }

    fn mounts_for_creation(&self) -> Result<Cow<'_, [String]>> {
        let destinations = super::agent::validate_mounts(&self.mounts, self.mapped_secrets)?;
        if !super::worktrees::has_workspace_parent(&self.folder, &destinations) {
            return Ok(Cow::Borrowed(&self.mounts));
        }
        let mut mounts = self.mounts.clone();
        mounts.push(super::worktrees::PARENT_MOUNT.into());
        Ok(Cow::Owned(mounts))
    }

    /// The settings a container is created with and reported as in effect:
    /// the project's, merged with authorized Feature contributions once
    /// [`Self::prepare`] has built the Features.
    pub(super) fn effective_runtime(&self) -> &RuntimeOptions {
        self.with_features
            .as_ref()
            .map_or(&self.runtime, |(_, merged)| merged)
    }

    pub(super) fn effective_user(&self) -> Option<&str> {
        self.user.or(self.image_user_default.as_deref())
    }

    pub(super) fn apply_image_defaults(
        &mut self,
        executor: &Executor,
        workspace: &str,
        defaults: &devcontainer::image_metadata::ImageDefaults,
    ) -> Result<()> {
        self.image_user_default.clone_from(&defaults.user);
        let vars = devcontainer::Variables {
            source: self.project.root()?,
            folder: &self.folder,
            workspace,
            provider: executor.provider_name(),
        };
        for (name, value) in &defaults.container {
            if !self.environment.contains_key(name) && !super::environment::image_reserved(name) {
                self.environment.insert(
                    name.clone(),
                    super::environment::image_variable(&vars, value, None)?,
                );
            }
        }
        Ok(())
    }

    /// A resumed container is not rebuilt, so the Feature settings it was
    /// created with come from the record sshpod labeled it with. A container
    /// without a valid record contributes nothing beyond the project.
    pub(super) fn resume_features(&mut self, container: &podman::ManagedContainer) {
        self.with_features = container.feature_runtime.clone().map(|features| {
            let merged = features.apply(&self.runtime);
            (features, merged)
        });
    }

    /// Build the image, authorize what its Features request, then resolve
    /// the user mapping. Denial happens before any mapping probe.
    pub(super) fn prepare(
        &mut self,
        executor: &Executor,
        project: &Project,
        workspace: &str,
        approval: &super::runtime_policy::RuntimeApproval,
    ) -> Result<podman::PreparedImage> {
        // Host initialization may have switched the active Podman connection.
        super::publish::check_engine(executor, &self.runtime)?;
        let base = match &self.image {
            Image::Registry(image) => Ok(image.clone()),
            Image::Dockerfile {
                file,
                context,
                args,
                target,
                cache_from,
                options,
                ..
            } => podman::build_image(
                executor,
                file,
                context,
                target.as_deref(),
                args,
                cache_from,
                options,
            )
            .inspect_err(|_| logs::record_failure("Podman could not build the workspace image")),
        }?;
        let mut image =
            podman::inspect_image(executor, &base, matches!(self.image, Image::Registry(_)))?;
        self.apply_image_defaults(executor, workspace, &image.metadata.defaults)?;
        if let Some(features) = &self.features {
            executor.progress(format_args!("Building Dev Container Features"));
            let built = features
                .build(executor, &image.id, &image.metadata)
                .inspect_err(|_| {
                    logs::record_failure("Could not build the Dev Container Features");
                })?;
            (image.id, image.process_user) = (built.id, built.process_user);
            image.metadata.feature_environment_digest = built.environment_digest;
            let merged = super::runtime::authorize_features(
                approval,
                &self.runtime,
                &built.runtime,
                executor.provider_name(),
            )
            .inspect_err(|_| {
                logs::record_failure("Feature runtime settings are not approved");
            })?;
            self.with_features = merged.map(|merged| (built.runtime, merged));
        }
        self.mapping = Some(super::mapping::resolve(executor, self, project, &image)?);
        Ok(image)
    }
}

fn podman_namespace(runtime: &RuntimeOptions) -> Option<podman::UserNamespace<'_>> {
    runtime.user_namespace().map(|namespace| match namespace {
        devcontainer::UserNamespace::KeepId(None) => podman::UserNamespace::KeepId,
        devcontainer::UserNamespace::KeepId(Some(mapping)) => podman::UserNamespace::KeepIdMapped {
            uid: mapping.uid(),
            gid: mapping.gid(),
        },
    })
}

/// Normalization defaults image and Dockerfile sources to `overrideCommand: true`.
pub(super) fn container_command(
    config: &devcontainer::NormalizedDevContainer,
) -> podman::ContainerCommand {
    if config.runtime.override_command == Some(false) {
        podman::ContainerCommand::Image
    } else {
        podman::ContainerCommand::Override
    }
}

/// The container `name` refers to, only if it is the one Podman reported
/// creating as `id`: owned by this target and, during a rebuild, labeled
/// with this transaction's token.
fn claim_created(
    executor: &Executor,
    name: &str,
    workspace: &str,
    rebuild_token: Option<&str>,
    id: &str,
) -> Result<podman::ManagedContainer> {
    match rebuild_token {
        Some(token) => podman::staged_container(executor, name, workspace, token)?,
        None => podman::managed_container(executor, name, workspace)?,
    }
    .filter(|created| created.id == id)
    .with_context(|| {
        format!(
            "container name {name} on provider {:?} does not refer to the container {id} that Podman reported creating; refusing to alter either",
            executor.provider_name()
        )
    })
}

pub(super) struct CreationOptions<'a> {
    pub(super) store: &'a Store,
    pub(super) rebuild_token: Option<&'a str>,
    pub(super) inventory: &'a mut super::agent::Recorder<'a>,
}

fn dockerfile_checksum(executor: &Executor, file: &str) -> Result<String> {
    if matches!(executor.provider(), Provider::Ssh { .. }) {
        // Through stdin, so the record never contains, or escapes, the path.
        let output = executor.run(
            "/bin/sh",
            &[
                "-c".into(),
                r#"exec sha256sum < "$1""#.into(),
                "sshpod-dockerfile-checksum".into(),
                file.into(),
            ],
        )?;
        let digest = output
            .split_whitespace()
            .next()
            .context("missing Dockerfile checksum")?;
        ensure!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Dockerfile checksum"
        );
        return Ok(digest.to_owned());
    }
    let mut f = io::BufReader::new(
        File::open(file).with_context(|| format!("cannot read Dockerfile {file:?}"))?,
    );
    let mut sha = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let n = f.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(buffer.get(..n).context("invalid read length")?);
    }
    hex_digest("", &sha.finalize())
}

pub(super) fn hex_digest(prefix: &str, bytes: &[u8]) -> Result<String> {
    use std::fmt::Write;
    let mut value = String::with_capacity(prefix.len() + bytes.len() * 2);
    value.push_str(prefix);
    for byte in bytes {
        write!(value, "{byte:02x}")?;
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
