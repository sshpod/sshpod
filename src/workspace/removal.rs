use anyhow::{Context, Result, ensure};

use super::{
    ResolvedTarget, TargetGuards, container,
    purge::{Guard, PurgePlan, Record, Resource},
};
use crate::{
    config::{ComposeRetention, Config, ReceiptCleanupError, Store, UnsyncedSaveError},
    podman::{self, ContainerLookup},
    progress::{self, Level},
    provider::{Executor, validate_name},
};

pub(crate) fn delete(store: &Store, workspace: &str, provider: Option<&str>) -> Result<String> {
    let Some((_guards, config, target)) = select(store, workspace, provider)? else {
        return Ok(provider.context("missing provider")?.to_owned());
    };
    require_idle(&config, workspace, &target.provider_name)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    super::rebuild::require_idle(&config, workspace, &target.provider_name)?;
    let runtime = inspect_runtime(&executor, &config, workspace, &target)?;
    let (retention, _) = runtime.remove(&executor, &config, workspace, &target)?;
    executor.progress(format_args!("Removing the workspace binding"));
    commit_removal(
        store,
        workspace,
        &target.provider_name,
        retention,
        Delete::Plain,
    )?;
    Ok(target.provider_name)
}

#[derive(Clone, Copy)]
enum Delete {
    Plain,
    Purge,
}

/// Forget the binding. Once the configuration file is replaced the binding is
/// gone, so a later failure, such as trimming the private receipts file or
/// syncing the directory, is only a warning: a retry of the command as typed
/// could select a different target of the workspace.
fn commit_removal(
    store: &Store,
    workspace: &str,
    provider: &str,
    retention: Option<ComposeRetention>,
    operation: Delete,
) -> Result<()> {
    match store.commit_removal(workspace, provider, retention) {
        Err(error) if error.is::<ReceiptCleanupError>() => {
            progress::emit(
                Level::Warn,
                format_args!(
                    "[{provider}] Removed the binding of workspace {workspace:?}, but {error:#}"
                ),
            );
            Ok(())
        }
        Err(error) if error.is::<UnsyncedSaveError>() => {
            let flag = match operation {
                Delete::Plain => "",
                Delete::Purge => " --purge",
            };
            progress::emit(
                Level::Warn,
                format_args!(
                    "[{provider}] Removed the binding of workspace {workspace:?}, but {error:#}; if the binding reappears after a crash, run sshpod delete {workspace} --provider {provider}{flag} again"
                ),
            );
            Ok(())
        }
        result => result,
    }
}

pub(super) fn require_idle(config: &Config, workspace: &str, provider: &str) -> Result<()> {
    ensure!(
        config
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(provider))
            .is_none_or(|t| !t.purge_pending),
        "pending checkout purge; finish sshpod delete {workspace} --provider {provider} --purge first"
    );
    Ok(())
}

fn select(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
) -> Result<Option<(TargetGuards, Config, ResolvedTarget)>> {
    validate_name(workspace, "workspace")?;
    Ok(Some(match provider {
        // An explicitly named target may already be absent after an
        // interrupted delete, so a retry succeeds without runtime commands.
        // Without a provider, an absent or ambiguous target stays an error.
        Some(provider) => {
            // Check first so a mistyped name leaves no lock file behind.
            ensure!(
                store.load()?.providers.contains_key(provider),
                "provider {provider:?} does not exist"
            );
            let guards = TargetGuards::acquire(store, workspace, provider)?;
            let config = store.load_locked()?;
            let configured = config
                .workspaces
                .get(workspace)
                .is_some_and(|binding| binding.targets.contains_key(provider));
            if !configured {
                return Ok(None);
            }
            let target = super::resolve_configured_target(&config, workspace, Some(provider))?;
            (guards, config, target)
        }
        None => super::guard_target(store, workspace, None)?,
    }))
}

struct Runtime {
    current: Option<podman::ManagedContainer>,
    kept: bool,
}

fn inspect_runtime(
    executor: &Executor,
    config: &Config,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<Runtime> {
    executor.progress(format_args!("Checking the workspace container"));
    let names = target.name_record();
    // Deletion is the remedy for two targets that record one container name
    // or checkout leaf. The occupant may then belong to the other target, or
    // to nobody, and must survive: no runtime resource is removed and only
    // this binding is forgotten.
    let sharer = config.recorded_name_sharer(workspace, &target.provider_name);
    let (current, kept) = match (sharer, names.recorded) {
        (Some(sharer), Some(name)) => match podman::lookup_container(executor, name, workspace)? {
            ContainerLookup::Owned(container) => (Some(*container), false),
            ContainerLookup::Absent => (None, false),
            ContainerLookup::Foreign => {
                progress::emit(
                    Level::Notice,
                    format_args!(
                        "[{}] Container {name:?} belongs to workspace {:?} on provider {:?} and was kept",
                        target.provider_name, sharer.workspace, sharer.provider
                    ),
                );
                (None, true)
            }
        },
        _ => (
            container::resolve(executor, workspace, names)?.current,
            false,
        ),
    };
    Ok(Runtime { current, kept })
}

impl Runtime {
    fn remove(
        self,
        executor: &Executor,
        config: &Config,
        workspace: &str,
        target: &ResolvedTarget,
    ) -> Result<(Option<ComposeRetention>, Option<podman::ProjectRemoval>)> {
        let Self { current, kept } = self;
        let mut retention = None;
        let mut project = None;
        let generations = &config
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(&target.provider_name))
            .context("missing workspace target")?
            .agent_generations;
        let mut removed = None;
        if let Some(state) = super::compose_state(config, workspace, &target.provider_name) {
            if !kept {
                project = Some(super::compose::delete(executor, current.as_ref(), state)?);
            }
            retention = Some(ComposeRetention {
                key: super::compose::retention_key(workspace, target, state)?,
                project: state.project.clone(),
            });
        } else if let Some(container) = current {
            executor.progress(format_args!("Removing the container"));
            super::agent::remove_container(executor, &container, generations)?;
            removed = container.agent_generation;
        }
        // These cleanup records survive an interrupted create and external
        // removal of a container. They never authorize a session lease.
        for record in generations
            .iter()
            .filter(|record| removed.as_ref() != Some(&record.name))
        {
            crate::provider::agent::Generation::recorded(&record.name, &record.directory)?
                .remove(executor)?;
        }
        Ok((retention, project))
    }
}

pub(crate) fn delete_with_purge(
    store: &Store,
    workspace: &str,
    provider: Option<&str>,
    force: bool,
    confirm: impl Fn(&str, &str, &str) -> Result<()>,
) -> Result<(String, Option<String>)> {
    let Some((_guards, config, target)) = select(store, workspace, provider)? else {
        return Ok((
            format!("workspace {workspace:?}: already absent (target not configured)"),
            provider.map(str::to_owned),
        ));
    };
    let provider = &target.provider_name;
    let executor = Executor::new(provider, &target.provider);
    super::rebuild::require_idle(&config, workspace, provider)?;
    let pending = config
        .workspaces
        .get(workspace)
        .and_then(|w| w.targets.get(provider))
        .is_some_and(|b| b.purge_pending);
    // A pending journal was committed after runtime removal. A new occupant
    // of the same container name must survive a retry.
    let runtime = if pending {
        None
    } else {
        Some(inspect_runtime(&executor, &config, workspace, &target)?)
    };
    let own_id = runtime
        .as_ref()
        .and_then(|r| r.current.as_ref())
        .map(|c| c.id.as_str());
    let guard = if force { Guard::Force } else { Guard::Ready };
    let record = Record::new(workspace, &target, &config)?;
    let PurgePlan { checkout, volumes } = record.plan(&executor, own_id, guard)?;
    let consent = match checkout {
        Resource::Remove(risk @ (Guard::Risk(_) | Guard::Unverifiable(_))) => {
            confirm(
                workspace,
                provider,
                target
                    .checkout
                    .as_deref()
                    .context("missing checkout leaf")?,
            )?;
            risk
        }
        // An unverified checkout stopped the plan already. The provider
        // reports any other veto of a pending purge only while the checkout
        // was never moved into quarantine, so the retry finishes with it kept.
        _ => guard,
    };
    let kept = runtime.as_ref().is_some_and(|r| r.kept);
    let found = runtime.as_ref().is_some_and(|r| r.current.is_some());
    let (retention, project) = runtime
        .map(|r| r.remove(&executor, &config, workspace, &target))
        .transpose()?
        .unwrap_or_default();
    let container = match project {
        _ if pending => {
            "runtime teardown completed in a previous attempt; current occupant untouched"
                .to_owned()
        }
        _ if kept => "kept (another workspace)".to_owned(),
        Some(removal) => compose_report(removal),
        None if found => "removed".to_owned(),
        None => "already absent".to_owned(),
    };
    let checkout = if matches!(checkout, Resource::Remove(_)) {
        // Install the journal before sending any command that could rename.
        // Re-read aliases changed during consent or shutdown.
        let retry = format!("sshpod delete {workspace} --provider {provider} --purge");
        let fresh = store
            .commit(|fresh| {
                super::binding_mut(fresh, workspace, provider)?.purge_pending = true;
                Ok(())
            })
            // Both a new journal and a no-op retry must be durable before
            // the provider can move the checkout.
            .and_then(|()| store.sync_directory())
            .and_then(|()| store.load_locked().context("could not reload the configuration"))
            .with_context(|| {
                format!(
                    "workspace {workspace:?} on provider {provider:?}; container: {container}; could not establish the checkout purge journal; retry {retry}"
                )
            })?;
        Record::new(workspace, &target, &fresh)
            .and_then(|record| record.remove(&executor, consent))
            .with_context(|| {
                format!("container: {container}; checkout purge pending; retry {retry}")
            })?
    } else {
        checkout
    };
    let report = format!(
        "Workspace {workspace:?} on provider {provider:?}\ncontainer: {container}\ncheckout: {checkout}\nvolumes: {volumes}"
    );
    commit_removal(store, workspace, provider, retention, Delete::Purge).with_context(|| {
        format!("{report}\nbinding removal failed; retry sshpod delete {workspace} --provider {provider} --purge")
    })?;
    Ok((
        format!("{report}\nbinding: removed"),
        Some(target.provider_name),
    ))
}

/// Report the project teardown, whatever the state of the selected service.
/// Podman ignores resources that vanish meanwhile, so counts are what the
/// teardown found.
fn compose_report(removal: podman::ProjectRemoval) -> String {
    let count = |n: usize, noun: &str| format!("{n} {noun}{}", if n == 1 { "" } else { "s" });
    if removal == podman::ProjectRemoval::default() {
        return "already absent".to_owned();
    }
    format!(
        "removed Compose project ({} and {} found before teardown{})",
        count(removal.containers, "Compose container"),
        count(removal.networks, "network"),
        if removal.feature_tag {
            "; Feature image tag removed"
        } else {
            ""
        }
    )
}

impl std::fmt::Display for Resource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Remove(_) => f.write_str("removed"),
            Self::Absent => f.write_str("already absent"),
            Self::Keep(reason) => write!(f, "kept ({reason})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::podman::ProjectRemoval;

    #[test]
    fn compose_report_counts_what_teardown_found_and_the_feature_tag() {
        let report = |containers, networks, feature_tag| {
            super::compose_report(ProjectRemoval {
                containers,
                networks,
                feature_tag,
            })
        };
        assert_eq!(report(0, 0, false), "already absent");
        assert_eq!(
            report(0, 0, true),
            "removed Compose project (0 Compose containers and 0 networks found before teardown; Feature image tag removed)"
        );
        assert_eq!(
            report(1, 2, false),
            "removed Compose project (1 Compose container and 2 networks found before teardown)"
        );
    }
}
