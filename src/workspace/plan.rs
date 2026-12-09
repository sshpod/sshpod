use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    Project, join_path, logs, resolved_container_environment, resolved_mounts,
    substituted_workspace_folder,
};
use crate::{
    devcontainer::{self, ContainerSource},
    podman,
    provider::{Executor, Provider},
};

/// Hash only resolved creation inputs. Per-session environment and user
/// settings are read when a command starts and need no replacement.
#[derive(Serialize)]
pub(super) struct CreationPlan<'a> {
    image: Image,
    #[serde(skip_serializing_if = "Option::is_none")]
    features: Option<super::features::FeaturePlan<'a>>,
    pub(super) mounts: Vec<String>,
    pub(super) environment: BTreeMap<String, String>,
    // Keep the fingerprint compatible with containers created before these
    // workspace markers were added.
    #[serde(skip)]
    workspace_uid: String,
    pub(super) user: Option<&'a str>,
    pub(super) folder: String,
    // Keep the original boolean in v1 fingerprints for existing workspaces.
    keep_id: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    mapped_namespace: Option<&'a str>,
    create_hooks: [Option<&'a crate::devcontainer::LifecycleCommand>; 3],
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

impl<'a> CreationPlan<'a> {
    pub(super) fn resolve(
        executor: &Executor,
        project: &'a Project,
        workspace: &str,
    ) -> Result<Self> {
        let config = project.config();
        let source = project.root();
        let folder = substituted_workspace_folder(executor, config, &source, workspace)?;
        if let Some(reason) = super::environment::workspace_folder_problem(&folder, false) {
            bail!("{reason}");
        }
        let mounts = resolved_mounts(executor, config, &source, &folder, workspace)?;
        let environment = resolved_container_environment(
            executor,
            &config.environment.container,
            &source,
            &folder,
            workspace,
        )?;
        let vars = devcontainer::Variables {
            source: &source,
            folder: &folder,
            workspace,
            provider: executor.provider_name(),
        };
        let resolve = |value: &str| vars.substitute(value, |key| executor.environment(key), None);
        let image = match &config.source {
            ContainerSource::Image(reference) => {
                let image = resolve(reference)?;
                ensure!(
                    !image.is_empty()
                        && !image.starts_with('-')
                        && !image.chars().any(char::is_whitespace),
                    "invalid container image reference"
                );
                Image::Registry(image)
            }
            ContainerSource::Build(build) => {
                let directory = project.config_directory();
                let file = join_path(&directory, &resolve(&build.dockerfile)?);
                let context = join_path(&directory, &resolve(&build.context)?);
                let checksum = dockerfile_checksum(executor, &file)?;
                let args = resolved_container_environment(
                    executor,
                    &build.args,
                    &source,
                    &folder,
                    workspace,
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
                Image::Dockerfile {
                    file,
                    context,
                    checksum,
                    args,
                    target,
                    cache_from,
                    options,
                }
            }
            _ => bail!("workspace needs an image or Dockerfile"),
        };
        let hooks = &config.lifecycle;
        Ok(Self {
            image,
            features: super::features::FeaturePlan::resolve(executor, project, resolve)?,
            mounts,
            environment,
            workspace_uid: vars.devcontainer_id()?,
            user: config.environment.container_user.as_deref(),
            folder,
            keep_id: !config.runtime.run_args.is_empty(),
            mapped_namespace: config
                .runtime
                .run_args
                .first()
                .map(String::as_str)
                .filter(|arg| *arg != "--userns=keep-id"),
            create_hooks: [
                hooks.on_create.as_ref(),
                hooks.update_content.as_ref(),
                hooks.post_create.as_ref(),
            ],
        })
    }

    pub(super) fn fingerprint(&self) -> Result<String> {
        hex_digest("v1:", &Sha256::digest(serde_json::to_vec(self)?))
    }

    pub(super) fn create(
        &self,
        executor: &Executor,
        name: &str,
        workspace: &str,
        image: &str,
        fingerprint: &str,
        rebuild_token: Option<&str>,
    ) -> Result<String> {
        let mut environment = self.environment.clone();
        super::environment::add_workspace_markers(&mut environment, workspace, &self.workspace_uid);
        podman::create(
            executor,
            &podman::ContainerSpec {
                name,
                workspace,
                provider: executor.provider_name(),
                image,
                fingerprint,
                rebuild_token,
                folder: &self.folder,
                mounts: &self.mounts,
                environment: &environment,
                user: self.user,
                user_namespace: self
                    .mapped_namespace
                    .or(self.keep_id.then_some("--userns=keep-id")),
            },
        )
        .inspect_err(|_| logs::record_failure("Podman could not create the workspace container"))
    }

    pub(super) fn image(&self, executor: &Executor) -> Result<String> {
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
        if let Some(features) = &self.features {
            executor.progress(format_args!("Building Dev Container Features"));
            features
                .build(executor, &base)
                .inspect_err(|_| logs::record_failure("Could not build the Dev Container Features"))
        } else {
            Ok(base)
        }
    }
}

fn dockerfile_checksum(executor: &Executor, file: &str) -> Result<String> {
    if matches!(executor.provider(), Provider::Ssh { .. }) {
        let output = executor.run("sha256sum", &["--".into(), file.into()])?;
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
