use super::{Project, plan::CreationPlan};
use crate::{
    identity::{Automatic, Mapping, Selector, session_selector},
    podman::{self, PreparedImage},
    provider::Executor,
};
use anyhow::{Context, Result, ensure};

pub(crate) const COMPOSE_NOTICE: &str =
    "automatic user mapping is not applied to Compose workspaces yet";

/// Session entry must not query the image: the selector is the only mutable
/// input, and account files may no longer agree with the creation-time IDs.
pub(super) fn session_user(
    project: &Project,
    container: &podman::ManagedContainer,
    compose: bool,
    workspace: &str,
    provider: &str,
) -> Result<Option<String>> {
    let env = &project.config().environment;
    let remote = env.remote_user.as_deref();
    if compose {
        return Ok(env.remote_user.clone());
    }
    let metadata = container.image_metadata.as_deref();
    if let Some(auto) = container.mapping.as_ref().and_then(Mapping::automatic) {
        let image =
            (auto.origin == crate::identity::Origin::ImageUser).then_some(auto.selector.as_str());
        let user = env
            .container_user
            .as_deref()
            .or_else(|| container.image_defaults.as_ref()?.user.as_deref());
        let (_, current) = session_selector(remote, metadata, user, image);
        ensure!(
            current == auto.selector,
            "remoteUser changed since creation; run sshpod rebuild {workspace} --provider {provider}"
        );
        return Ok(Some(auto.session.to_string()));
    }
    Ok(
        crate::devcontainer::image_metadata::effective_user(remote, metadata)
            .0
            .map(str::to_owned),
    )
}

pub(super) fn resolve(
    executor: &Executor,
    plan: &CreationPlan<'_>,
    project: &Project,
    image: &PreparedImage,
) -> Result<Mapping> {
    let env = &project.config().environment;
    if let Some(reason) = Mapping::skip(
        plan.runtime.user_namespace().is_some(),
        env.update_remote_user_uid,
    ) {
        return Ok(reason);
    }
    let image_user = (!image.process_user.is_empty()).then_some(image.process_user.as_str());
    let (origin, text) = session_selector(
        env.remote_user.as_deref(),
        image.metadata.remote_user.as_deref(),
        plan.effective_user(),
        image_user,
    );
    let session = Selector::parse(text)?;
    if session.literal_root() {
        return Ok(Mapping::Root);
    }
    let facts = podman::mapping_facts(executor)?;
    if !facts.rootless {
        return Ok(Mapping::Rootful);
    }
    let process_text = plan.effective_user().or(image_user).unwrap_or("0:0");
    let automatic = |session, process| -> Result<_> {
        ensure!(
            facts.supports_mapping,
            "automatic user mapping requires Podman 4.3 or later"
        );
        Ok(Mapping::Auto(Automatic {
            session,
            process,
            origin,
            selector: text.into(),
        }))
    };
    if let Some(ids) = session.numeric()
        && let Some(process) = Selector::parse(process_text)?.numeric()
    {
        return automatic(ids, process);
    }
    super::account_mounts::check(&plan.folder, &plan.mounts)?;
    podman::with_image_accounts(executor, &image.id, |passwd, read_group| {
        let mut group = if session.needs_group() {
            read_group()?
        } else {
            Vec::new()
        };
        let ids = session.resolve(passwd, &group)?;
        if ids.uid == 0 {
            return Ok(Mapping::Root);
        }
        let process = Selector::parse(process_text)?;
        if process.needs_group() && !session.needs_group() {
            group = read_group()?;
        }
        automatic(ids, process.resolve(passwd, &group)?)
    })
    .with_context(|| format!("resolve image user {text:?}"))
}
