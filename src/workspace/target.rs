//! Select and initialize the immutable source of a workspace target.

use super::{
    ResolvedTarget,
    source::{self, infer_source},
};
use crate::{
    config::{Config, TargetWrite, WorkspaceSubdir, WorkspaceTarget},
    naming,
    provider::{Provider, validate_git_ref, validate_network_git_source},
};
use anyhow::{Context, Result, ensure};
use std::path::Path;

/// What `up` asked for about a target's source. Each value is fixed when the
/// target is created and may only be repeated afterwards.
#[derive(Clone, Copy, Default)]
pub(super) struct SourceRequest<'a> {
    pub(super) repo: Option<&'a str>,
    pub(super) git_ref: Option<&'a str>,
    pub(super) subdir: Option<&'a WorkspaceSubdir>,
}

pub(super) fn resolve_up_target(
    config: &mut Config,
    workspace_name: &str,
    provider_name: &str,
    request: SourceRequest<'_>,
    current_directory: &Path,
) -> Result<(ResolvedTarget, TargetWrite)> {
    let SourceRequest {
        repo: requested_repo,
        git_ref,
        subdir,
    } = request;
    let provider = config
        .provider(provider_name)
        .with_context(|| format!("provider {provider_name:?} does not exist"))?
        .clone();
    if let Some(reference) = git_ref {
        validate_git_ref(reference)?;
    }
    if let Some(repo) = requested_repo {
        validate_network_git_source(repo)?;
    }
    if let Some(target) = config
        .workspaces
        .get(workspace_name)
        .and_then(|workspace| workspace.targets.get(provider_name))
    {
        target.require_completed_legacy_sync(workspace_name, provider_name)?;
        ensure!(
            requested_repo.is_none_or(|repo| repo == target.source),
            "workspace {workspace_name:?} already has a different source on provider {provider_name:?}; choose a different workspace name"
        );
        if matches!(provider, Provider::Local { .. }) {
            validate_selectors(&provider, &target.source, request)?;
        }
        ensure!(
            source::uses_checkout(&provider, &target.source)
                || git_ref.is_none_or(|reference| target.git_ref.as_deref() == Some(reference)),
            "workspace {workspace_name:?} already has a different Git ref; choose a new workspace name"
        );
        if let Some(requested) = subdir {
            ensure!(
                target.subdir.as_ref() == Some(requested),
                "workspace {workspace_name:?} on provider {provider_name:?} already uses {}; a workspace keeps the subdirectory it was created with, so use --name to create another workspace for subdirectory {:?}",
                target.subdir.as_ref().map_or_else(
                    || "the checkout root".to_owned(),
                    |current| format!("subdirectory {:?}", current.as_str())
                ),
                requested.as_str()
            );
        }
        let resolved = ResolvedTarget::new(
            config,
            workspace_name,
            provider_name.to_owned(),
            provider,
            target,
        );
        return Ok((resolved, TargetWrite::Update));
    }
    let source = match requested_repo {
        Some(repo) => repo.to_owned(),
        None => infer_source(&provider, current_directory)?,
    };
    validate_selectors(&provider, &source, request)?;
    let target = new_target(
        config,
        workspace_name,
        provider_name,
        &provider,
        source,
        request,
    )?;
    let resolved = ResolvedTarget::new(
        config,
        workspace_name,
        provider_name.to_owned(),
        provider,
        &target,
    );
    config
        .workspaces
        .entry(workspace_name.to_owned())
        .or_default()
        .targets
        .insert(resolved.provider_name.clone(), target);
    Ok((resolved, TargetWrite::Insert))
}

fn validate_selectors(provider: &Provider, source: &str, request: SourceRequest<'_>) -> Result<()> {
    if !source::uses_checkout(provider, source) {
        ensure!(
            request.subdir.is_none(),
            "--subdir requires a managed Git checkout; pass a Git URL or use --repo"
        );
        ensure!(
            request.git_ref.is_none() || matches!(provider, Provider::Ssh { .. }),
            "--ref requires a Git URL on a local provider; pass a Git URL or use --repo"
        );
    }
    Ok(())
}

/// A new binding records the unambiguous names it will use from the start.
fn new_target(
    config: &Config,
    workspace: &str,
    provider_name: &str,
    provider: &Provider,
    source: String,
    request: SourceRequest<'_>,
) -> Result<WorkspaceTarget> {
    let checkout = source::uses_checkout(provider, &source)
        .then(|| naming::hashed_checkout_leaf(workspace, provider_name))
        .transpose()?;
    Ok(WorkspaceTarget {
        // A fresh clone from an earlier, failed first `up` of this target.
        checkout_token: checkout
            .as_ref()
            .and_then(|_| config.unsaved_receipt(workspace, provider_name))
            .cloned(),
        purge_pending: false,
        agent_generations: Vec::new(),
        secret_mappings: Vec::new(),
        source,
        git_ref: request.git_ref.map(str::to_owned),
        dotfiles: None,
        inherit_dotfiles: config.dotfiles.is_some(),
        legacy_sync_from: None,
        legacy_sync_pending: None,
        devcontainer: None,
        pending_hook: None,
        post_start: None,
        rebuild: None,
        compose: None,
        container_name: Some(naming::hashed_container_name(workspace, provider_name)?),
        checkout,
        subdir: request.subdir.cloned(),
        physical_subdir: None,
    })
}
