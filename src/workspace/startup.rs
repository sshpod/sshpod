use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};

use super::{
    Project, UpResult, container, lifecycle,
    plan::{CreationPlan, PlanPurpose},
    publish::{self, Failure},
    resolved_remote_environment,
    user_env::{self, ProbeSetting, ProbeTarget, UserEnvCache},
};
use crate::{
    config::{Config, Dotfiles, Hook, PostStartRecord, Store, TargetWrite, WorkspaceTarget},
    devcontainer::RuntimeOptions,
    podman::{self, Liveness, Logs, Sample},
    provider::Executor,
};

/// The in-memory state of one startup and the commits that persist it.
pub(super) struct Checkpoint<'a> {
    store: &'a Store,
    pub(super) config: &'a mut Config,
    pub(super) workspace: &'a str,
    pub(super) provider: &'a str,
    write: TargetWrite,
    /// The dotfiles the latest commit saved for this target. Hooks install
    /// these, so the decision that reached disk is the one that runs.
    dotfiles: Option<Dotfiles>,
}

impl<'a> Checkpoint<'a> {
    pub(super) fn new(
        store: &'a Store,
        config: &'a mut Config,
        workspace: &'a str,
        provider: &'a str,
        write: TargetWrite,
    ) -> Self {
        let dotfiles = config.target_dotfiles(workspace, provider).cloned();
        Self {
            store,
            config,
            workspace,
            provider,
            write,
            dotfiles,
        }
    }

    /// New targets keep their existing approval and subdirectory commit points.
    /// A fresh clone for an existing binding records ownership immediately;
    /// for a new binding only the receipt is saved now, so a failure before
    /// the binding save starts leaves it for the next `up` to present.
    pub(super) fn record_checkout(
        &mut self,
        checkout: &super::source::Checkout,
        adopted_ref: Option<&str>,
    ) -> Result<()> {
        let binding = self.target()?;
        let changed = checkout.record(binding);
        if let Some(reference) = adopted_ref {
            binding.git_ref = Some(reference.to_owned());
        }
        if !changed && adopted_ref.is_none() {
            return Ok(());
        }
        match (self.write, checkout.token()) {
            (TargetWrite::Update, _) => self.commit(),
            (TargetWrite::Insert, Some(token)) => {
                self.store
                    .record_unsaved_receipt(self.workspace, self.provider, token)
            }
            (TargetWrite::Insert, None) => Ok(()),
        }
    }

    /// Persist this target's entry; a new binding is inserted only once.
    pub(super) fn commit(&mut self) -> Result<()> {
        let saved =
            self.store
                .commit_target(self.config, self.workspace, self.provider, self.write)?;
        *self.target()? = saved.target;
        self.dotfiles = saved.dotfiles;
        self.write = TargetWrite::Update;
        Ok(())
    }

    /// Approve the runtime settings, then run `initializeCommand`. A new
    /// subdirectory binding is saved first, once its configuration was found,
    /// validated, and approved, so a failure before then leaves nothing saved.
    /// The hook runs host code that may change the checkout, so the
    /// subdirectory must then still lead where the project was read from.
    fn initialize(
        &mut self,
        executor: &Executor,
        project: &Project,
        runtime: RuntimeOptions,
        preflight: Preflight<'_>,
    ) -> Result<crate::devcontainer::RuntimeOptions> {
        let binds_subdir = self.write == TargetWrite::Insert && self.target()?.subdir.is_some();
        if binds_subdir {
            super::plan::check_configuration(project)?;
        }
        match preflight.existing {
            Some(existing) if binds_subdir => {
                ensure_adoptable(
                    executor,
                    project,
                    self.workspace,
                    preflight,
                    &runtime,
                    existing,
                    self.config.provider_restart(self.provider),
                )?;
            }
            _ if binds_subdir => super::plan::check_configured_inputs(
                executor,
                project,
                self.workspace,
                preflight.purpose,
            )?,
            _ => {}
        }
        if binds_subdir {
            self.target()?.devcontainer = Some(project.config_path().to_owned());
            self.commit()?;
        }
        lifecycle::run_host(
            executor,
            project.root()?,
            project.config().lifecycle.initialize.as_ref(),
        )?;
        project.reverify_root(executor)?;
        Ok(runtime)
    }

    /// A new binding must be approved even if it adopts a managed container.
    fn runtime(
        &self,
        project: &Project,
        approval: &super::runtime_policy::RuntimeApproval,
        purpose: PlanPurpose,
    ) -> Result<crate::devcontainer::RuntimeOptions> {
        if matches!(purpose, PlanPurpose::Create)
            || (self.write == TargetWrite::Insert && project.physical_subdir().is_some())
        {
            super::runtime::authorize_runtime(project, approval, self.provider)
        } else {
            project.runtime_options()
        }
    }

    pub(super) fn dotfiles(&self) -> Option<Dotfiles> {
        self.dotfiles.clone()
    }

    pub(super) fn target(&mut self) -> Result<&mut WorkspaceTarget> {
        self.config
            .workspaces
            .get_mut(self.workspace)
            .and_then(|w| w.targets.get_mut(self.provider))
            .context("workspace target disappeared")
    }

    /// Resolve the container name and record it for the next checkpoint, so
    /// a refused approval leaves the configuration untouched. True when the
    /// recorded name changed.
    pub(super) fn resolve_container(
        &mut self,
        executor: &Executor,
    ) -> Result<(container::TargetContainer, bool)> {
        let workspace = self.workspace;
        let binding = self.target()?;
        let resolved = container::resolve(executor, workspace, (&*binding).into())?;
        let recorded = resolved.record(binding);
        Ok((resolved, recorded))
    }

    pub(super) fn save(&mut self, next: Option<Hook>) -> Result<()> {
        self.target()?.pending_hook = next;
        self.commit()
    }

    /// Save a generation record change at once, so `delete` can remove a
    /// directory even after an interrupted creation.
    pub(super) fn update_generations(
        &mut self,
        change: &super::agent::Inventory<'_>,
    ) -> Result<()> {
        change.apply(&mut self.target()?.agent_generations);
        self.commit()
    }
}
/// The container a startup found, which decides whether it creates or resumes.
#[derive(Clone, Copy)]
struct Preflight<'a> {
    purpose: PlanPurpose,
    existing: Option<&'a podman::ManagedContainer>,
    name: &'a str,
}

impl<'a> Preflight<'a> {
    const fn new(existing: Option<&'a podman::ManagedContainer>, name: &'a str) -> Self {
        let purpose = if existing.is_none() {
            PlanPurpose::Create
        } else {
            PlanPurpose::Resume
        };
        Self {
            purpose,
            existing,
            name,
        }
    }
}

/// A new subdirectory binding saved before its hook would make every later
/// command use the managed container that already holds its name. Accept it
/// only when that container was created for this very directory and
/// configuration, which its fingerprint records, mount source included.
fn ensure_adoptable(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    preflight: Preflight<'_>,
    runtime: &crate::devcontainer::RuntimeOptions,
    existing: &podman::ManagedContainer,
    restart: crate::config::RestartPolicy,
) -> Result<()> {
    ensure!(
        existing.subdir_identity == project.subdir_identity()?,
        "container {} on provider {:?} was not created for this workspace subdirectory and configuration, so the new target was not saved; use --name to choose another workspace name",
        preflight.name,
        executor.provider_name()
    );
    let mut plan = CreationPlan::resolve(
        executor,
        project,
        workspace,
        preflight.purpose,
        runtime.clone(),
        restart,
    )?;
    plan.mapping.clone_from(&existing.mapping);
    plan.apply_image_defaults(
        executor,
        workspace,
        &podman::container_image_defaults(executor, existing)?,
    )?;
    let fingerprint = plan.fingerprint()?;
    ensure!(
        existing.fingerprint.as_deref() == Some(fingerprint.as_str()),
        "container {} on provider {:?} was not created for this workspace subdirectory and configuration, so the new target was not saved; remove that container on the provider after preserving any work in it, or use --name to choose another workspace name",
        preflight.name,
        executor.provider_name()
    );
    Ok(())
}

/// Identity and personal setup for a container lifecycle run.
#[derive(Clone, Copy)]
pub(super) struct HookTarget<'a> {
    pub(super) generation: Option<&'a crate::provider::agent::Generation>,
    pub(super) container: &'a podman::ManagedContainer,
    pub(super) user: Option<&'a str>,
    pub(super) workspace: &'a str,
    pub(super) folder: &'a str,
    pub(super) dotfiles: Option<&'a Dotfiles>,
}

/// Run the pending hooks. The user environment is probed before the first
/// hook that launches a command and again after dotfiles, which may change
/// startup files; a failed explicit probe leaves the hook pending.
pub(super) fn finish_hooks(
    executor: &Executor,
    project: &Project,
    target: HookTarget<'_>,
    mut next: Option<Hook>,
    user_environment: &mut UserEnvCache,
    mut save: impl FnMut(Option<Hook>) -> Result<()>,
) -> Result<()> {
    let HookTarget {
        generation,
        container,
        user,
        workspace,
        folder,
        dotfiles,
    } = target;
    let id = &container.id;
    let config = project.config();
    let defaults = podman::container_image_defaults(executor, container)?;
    let mut remote = user_env::without_markers(resolved_remote_environment(
        executor,
        id,
        &config.environment.remote,
        &defaults.remote,
        project.root()?,
        folder,
        workspace,
    )?);
    remote.insert("SSH_AUTH_SOCK".into(), None);
    let mut lease = None;
    let probe = ProbeTarget {
        executor,
        container: id,
        user,
        workspace,
        setting: ProbeSetting::with_image(config, defaults.probe),
    };
    // Warn only when a command receives the environment, once per invocation.
    let mut warned = false;
    // Record the next hook only after success. A killed hook may have partially
    // run, so retries have at-least-once semantics for that hook.
    while let Some(hook) = next {
        let personal;
        let (stage, command, following) = match hook {
            Hook::OnCreate => (
                "onCreateCommand",
                config.lifecycle.on_create.as_ref(),
                Some(Hook::UpdateContent),
            ),
            Hook::UpdateContent => (
                "updateContentCommand",
                config.lifecycle.update_content.as_ref(),
                Some(Hook::PostCreate),
            ),
            Hook::PostCreate => (
                "postCreateCommand",
                config.lifecycle.post_create.as_ref(),
                Some(if dotfiles.is_some() {
                    Hook::Dotfiles
                } else {
                    Hook::PostStart
                }),
            ),
            Hook::Dotfiles => {
                personal = dotfiles.map(super::dotfiles::installer);
                (
                    "dotfiles installer",
                    personal.as_ref(),
                    Some(Hook::PostStart),
                )
            }
            Hook::PostStart => (
                "postStartCommand",
                config.lifecycle.post_start.as_ref(),
                None,
            ),
        };
        if command.is_some()
            && lease.is_none()
            && let Some(generation) = generation
        {
            let active = crate::provider::agent::Lease::start(executor, generation)?;
            remote.insert("SSH_AUTH_SOCK".into(), Some(active.socket.clone()));
            lease = Some(active);
        }
        if command.is_some_and(lifecycle::launches_command) {
            let environment = user_env::hook_environment(user_environment, &probe, &remote, stage)?;
            if !warned {
                crate::podman::warn_exposed(crate::podman::assigned_environment(&environment));
                warned = true;
            }
            lifecycle::run_container(executor, id, folder, user, &environment, stage, command)?;
            if hook == Hook::Dotfiles {
                user_environment.invalidate();
            }
        } else {
            // Nothing starts, so nothing needs the environment or a probe.
            lifecycle::run_container(executor, id, folder, user, &remote, stage, command)?;
        }
        save(following)?;
        next = following;
    }
    Ok(())
}

/// The runtime options and purpose of this `up`, checked for publishing
/// before `initializeCommand` runs. A retained container is first refused
/// when it cannot be confirmed to match the request, then checked where it
/// publishes.
fn runtime_for(
    checkpoint: &Checkpoint<'_>,
    executor: &Executor,
    project: &Project,
    approval: &super::runtime_policy::RuntimeApproval,
    current: Option<&podman::ManagedContainer>,
    name: &str,
) -> Result<(RuntimeOptions, PlanPurpose)> {
    let (workspace, provider) = (checkpoint.workspace, checkpoint.provider);
    let runtime = checkpoint.runtime(project, approval, Preflight::new(current, name).purpose)?;
    let Some(existing) = current else {
        return Ok((publish::preflight(executor, runtime)?, PlanPurpose::Create));
    };
    refuse_legacy(
        super::plan::container_command(project.config()),
        &runtime,
        existing,
        name,
        workspace,
        provider,
    )?;
    Ok((runtime, PlanPurpose::Resume))
}

/// Plan a resume before host hooks so drift has priority over network checks.
/// A fresh creation still runs initialization first to generate build inputs.
fn plan_for<'a>(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    project: &'a Project,
    approval: &super::runtime_policy::RuntimeApproval,
    current: Option<&podman::ManagedContainer>,
    name: &str,
    defaults: &crate::devcontainer::image_metadata::ImageDefaults,
) -> Result<CreationPlan<'a>> {
    let (workspace, provider) = (checkpoint.workspace, checkpoint.provider);
    let restart = checkpoint.config.provider_restart(provider);
    let preflight = Preflight::new(current, name);
    let (mut runtime, purpose) =
        runtime_for(checkpoint, executor, project, approval, current, name)?;
    // Publishing resumes decide drift before any host hook. Other paths
    // retain initialization before planning to generate creation inputs.
    let publishing_resume = current.is_some() && !runtime.published_ports().is_empty();
    if !publishing_resume {
        runtime = checkpoint.initialize(executor, project, runtime, preflight)?;
    }
    let mut plan = CreationPlan::resolve(executor, project, workspace, purpose, runtime, restart)?;
    if let Some(existing) = current {
        plan.apply_image_defaults(executor, workspace, defaults)?;
        plan.mapping.clone_from(&existing.mapping);
        verify_resume(
            &mut plan,
            project,
            existing,
            name,
            workspace,
            provider,
            checkpoint.store,
        )?;
        if existing.is_stopped() {
            publish::check_retained(executor, &plan.runtime, &existing.id, workspace)?;
        } else {
            publish::check_engine(executor, &plan.runtime)?;
        }
        if publishing_resume {
            let runtime = checkpoint.initialize(executor, project, plan.runtime, preflight)?;
            // Initialization can regenerate Dockerfiles and other creation inputs.
            plan = CreationPlan::resolve(executor, project, workspace, purpose, runtime, restart)?;
            plan.apply_image_defaults(executor, workspace, defaults)?;
            plan.mapping.clone_from(&existing.mapping);
            verify_resume(
                &mut plan,
                project,
                existing,
                name,
                workspace,
                provider,
                checkpoint.store,
            )?;
            publish::check_engine(executor, &plan.runtime)?;
        }
        if existing.fingerprint.is_some() {
            plan.resume_features(existing);
            super::runtime::report_settings_in_effect(plan.effective_runtime());
        }
    }
    Ok(plan)
}

pub(super) fn start_project(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    project: &Project,
    approval: &super::runtime_policy::RuntimeApproval,
    user_environment: &mut UserEnvCache,
    agent: super::agent::Policy,
) -> Result<UpResult> {
    let (workspace, provider) = (checkpoint.workspace, checkpoint.provider);
    let config = project.config();
    executor.progress(format_args!("Checking the workspace container"));
    let (container::TargetContainer { name, current, .. }, name_recorded) =
        checkpoint.resolve_container(executor)?;
    // The ownership inspection finished before this instant, so it can be
    // the first running sample of a reused container.
    let inspected = Instant::now();
    let existing_user = current
        .as_ref()
        .map(|c| super::mapping::session_user(project, c, false, workspace, provider))
        .transpose()?
        .flatten();
    let defaults = current
        .as_ref()
        .map(|container| podman::container_image_defaults(executor, container))
        .transpose()?
        .unwrap_or_default();
    let mut plan = plan_for(
        checkpoint,
        executor,
        project,
        approval,
        current.as_ref(),
        &name,
        &defaults,
    )?;
    // The agent mount is not a fingerprint input, so it never causes drift.
    plan.forward_agent = agent != super::agent::Policy::Off;
    let legacy = current.as_ref().is_some_and(|c| c.fingerprint.is_none());
    let target = checkpoint.target()?;
    plan.mapped_secrets = !target.secret_mappings.is_empty();
    let selection_changed = target.devcontainer.as_deref() != Some(project.config_path());
    if selection_changed {
        target.devcontainer = Some(project.config_path().to_owned());
    }
    let mut next = target.pending_hook;
    let (container, kind, user, sample) = if let Some(existing) = current {
        if existing.is_stopped() {
            next = next.or(Some(Hook::PostStart));
            let user = existing_user.as_deref();
            let sample = restart_stopped(checkpoint, executor, &plan, &existing, user, next)?;
            (existing, StartupKind::Started, existing_user, sample)
        } else {
            ensure!(
                existing.status == "running",
                "container {name} is {}; cannot start",
                existing.status
            );
            if selection_changed || name_recorded {
                checkpoint.save(next)?;
            }
            executor.progress(format_args!("Reusing the running container"));
            let sample = confirm_reused(executor, &existing, plan.command, inspected)?;
            (existing, StartupKind::Reused, existing_user, sample)
        }
    } else {
        next = Some(Hook::OnCreate);
        let (created, user, sample) =
            create_container(checkpoint, executor, project, &mut plan, &name, approval)?;
        (created, StartupKind::Created, user, sample)
    };
    let start = StartedWorkspace {
        name,
        container,
        kind,
        user,
        sample,
        next,
    };
    start.finish(
        checkpoint,
        executor,
        project,
        &plan.folder,
        user_environment,
        agent,
    )?;
    publish::report(executor, &plan.runtime, &start.container.id);
    Ok(UpResult {
        workspace: workspace.to_owned(),
        provider: provider.to_owned(),
        container: start.name,
        operation: start.kind.operation(),
        diagnostics: config.diagnostics.clone(),
        legacy,
    })
}

struct StartedWorkspace {
    name: String,
    container: podman::ManagedContainer,
    kind: StartupKind,
    user: Option<String>,
    sample: Option<Sample>,
    next: Option<Hook>,
}

#[derive(Clone, Copy)]
enum StartupKind {
    Created,
    Started,
    Reused,
}

impl StartupKind {
    const fn operation(self) -> &'static str {
        match self {
            Self::Created => super::CREATED,
            Self::Started => "started",
            Self::Reused => "reused",
        }
    }
}

impl StartedWorkspace {
    fn finish(
        &self,
        checkpoint: &mut Checkpoint<'_>,
        executor: &Executor,
        project: &Project,
        folder: &str,
        user_environment: &mut UserEnvCache,
        agent: super::agent::Policy,
    ) -> Result<()> {
        let workspace = checkpoint.workspace;
        let user = self.user.as_deref();
        let observation = if matches!(self.kind, StartupKind::Reused) {
            StartObservation::AlreadyRunning
        } else {
            StartObservation::StartedAtName(&self.name)
        };
        let mut started = post_start_record(
            executor,
            project,
            workspace,
            &self.container,
            self.sample,
            observation,
        )?;
        let mut next = self.next;
        if next.is_none()
            && let Some(start) = &started
            && checkpoint.target()?.post_start.as_ref() != Some(start)
        {
            next = Some(Hook::PostStart);
            checkpoint.save(next)?;
        }
        super::secrets::provision(
            executor,
            workspace,
            &self.container,
            user,
            super::secrets::Inputs::Client(&checkpoint.target()?.secret_mappings),
        )?;
        let generation = agent.hook_generation(
            executor,
            &self.container,
            !matches!(self.kind, StartupKind::Created),
        )?;
        let dotfiles = checkpoint.dotfiles();
        let hooks = finish_hooks(
            executor,
            project,
            HookTarget {
                generation: generation.as_ref(),
                container: &self.container,
                user,
                workspace,
                folder,
                dotfiles: dotfiles.as_ref(),
            },
            next,
            user_environment,
            |following| {
                // PostStart is the final hook, so this checkpoint records
                // completion for the start observed before it ran.
                if following.is_none()
                    && let Some(start) = started.take()
                {
                    checkpoint.target()?.post_start = Some(start);
                }
                checkpoint.save(following)
            },
        );
        confirm_hooks(
            executor,
            &self.container.id,
            self.sample.as_ref(),
            Logs::Retained,
            hooks,
        )?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum StartObservation<'a> {
    AlreadyRunning,
    StartedAtName(&'a str),
}

/// Capture the start before launching hooks. The confirmed liveness sample or
/// the running ownership inspection already names the instance on reuse.
pub(super) fn post_start_record(
    executor: &Executor,
    project: &Project,
    workspace: &str,
    container: &podman::ManagedContainer,
    mut sample: Option<Sample>,
    observation: StartObservation<'_>,
) -> Result<Option<PostStartRecord>> {
    if !project
        .config()
        .lifecycle
        .post_start
        .as_ref()
        .is_some_and(lifecycle::launches_command)
    {
        return Ok(None);
    }
    if sample.is_none() {
        if let StartObservation::StartedAtName(name) = observation {
            let running = podman::managed_container(executor, name, workspace)?
                .filter(|current| current.id == container.id)
                .context("workspace container changed after start")?;
            if running.status == "running" {
                sample = Sample::observed(running.started_at.as_deref(), Instant::now());
            }
        } else {
            sample = Sample::observed(container.started_at.as_deref(), Instant::now());
        }
    }
    Ok(sample.map(|sample| PostStartRecord {
        container_id: container.id.clone(),
        started_at: sample.started_at().to_string(),
    }))
}

/// Start a stopped container, saving the pending hook checkpoint first and
/// restoring the agent directory its bind needs.
fn restart_stopped(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    plan: &CreationPlan<'_>,
    existing: &podman::ManagedContainer,
    user: Option<&str>,
    next: Option<Hook>,
) -> Result<Option<Sample>> {
    let (workspace, provider) = (checkpoint.workspace, checkpoint.provider);
    if plan.mapped_secrets {
        super::secrets::check_mount_label(existing, user, workspace, provider)?;
    }
    // initializeCommand may have changed the provider's engine.
    publish::check_engine(executor, &plan.runtime)?;
    checkpoint.save(next)?;
    super::agent::ensure_mount_source(executor, existing, &checkpoint.target()?.agent_generations)?;
    start_container(executor, &existing.id, plan.command, Logs::Retained).map_err(|error| {
        publish::advise(
            error,
            &plan.runtime,
            Failure::StartRetained,
            workspace,
            provider,
        )
    })
}

/// Create and start a new container, saving the `onCreateCommand`
/// checkpoint first so an interrupted creation reruns every hook.
fn create_container(
    checkpoint: &mut Checkpoint<'_>,
    executor: &Executor,
    project: &Project,
    plan: &mut CreationPlan<'_>,
    name: &str,
    approval: &super::runtime_policy::RuntimeApproval,
) -> Result<(podman::ManagedContainer, Option<String>, Option<Sample>)> {
    let (workspace, provider) = (checkpoint.workspace, checkpoint.provider);
    let image = plan.prepare(executor, project, workspace, approval)?;
    let fingerprint = plan.fingerprint()?;
    checkpoint.save(Some(Hook::OnCreate))?;
    let options = super::plan::CreationOptions {
        store: checkpoint.store,
        rebuild_token: None,
        inventory: &mut |change| checkpoint.update_generations(&change),
    };
    let created = plan.create(executor, name, workspace, &image, &fingerprint, options)?;
    plan.verify_record(&created)?;
    let user = super::mapping::session_user(project, &created, false, workspace, provider)?;
    report_metadata(&image, project, created.image_metadata.as_deref());
    let sample =
        start_container(executor, &created.id, plan.command, Logs::Retained).map_err(|error| {
            publish::advise(
                error,
                &plan.runtime,
                Failure::StartRetained,
                workspace,
                provider,
            )
        })?;
    Ok((created, user, sample))
}

/// A container without a fingerprint predates `overrideCommand: false` and
/// `appPort` support, so it runs the override shell and publishes none of
/// the requested mappings. Refuse it before any host command runs.
fn refuse_legacy(
    command: podman::ContainerCommand,
    runtime: &RuntimeOptions,
    existing: &podman::ManagedContainer,
    name: &str,
    workspace: &str,
    provider: &str,
) -> Result<()> {
    if existing.fingerprint.is_some() {
        return Ok(());
    }
    let rebuild = format!("run sshpod rebuild {workspace} --provider {provider} to replace it");
    if command == podman::ContainerCommand::Image {
        bail!(
            "container {name} was created without a configuration fingerprint, so sshpod cannot confirm that it runs the image's own command; {rebuild} with overrideCommand set to false. The existing container has been preserved"
        );
    }
    if !runtime.published_ports().is_empty() {
        bail!(
            "container {name} was created without a configuration fingerprint, so it does not publish the requested appPort mappings; {rebuild} with them. The existing container has been preserved"
        );
    }
    Ok(())
}

/// A running container whose image owns the main process must keep running
/// one instance, observed first by the ownership inspection when it carries
/// a start marker.
fn confirm_reused(
    executor: &Executor,
    existing: &podman::ManagedContainer,
    command: podman::ContainerCommand,
    inspected: Instant,
) -> Result<Option<Sample>> {
    Ok(match command {
        podman::ContainerCommand::Override => None,
        podman::ContainerCommand::Image => Some(
            Liveness::new(executor, &existing.id, Logs::Retained)
                .confirm(Sample::observed(existing.started_at.as_deref(), inspected))
                .map_err(remedy)?,
        ),
    })
}

/// Name the Dev Container remedy when the image's own command stopped.
/// The Podman layer reports the failure without knowing the property.
pub(super) fn remedy(error: impl Into<anyhow::Error>) -> anyhow::Error {
    let error = error.into();
    if error
        .downcast_ref::<podman::StartupError>()
        .is_some_and(podman::StartupError::entrypoint_exited)
    {
        return error.context(
            "the image's entrypoint must keep running in the foreground; fix the image, or set overrideCommand to true and rebuild",
        );
    }
    error
}

/// Start a container. When its image owns the main process, also confirm
/// that the started instance keeps running.
pub(super) fn start_container(
    executor: &Executor,
    id: &str,
    command: podman::ContainerCommand,
    logs: Logs,
) -> Result<Option<Sample>> {
    match command {
        podman::ContainerCommand::Override => {
            podman::start(executor, id)?;
            Ok(None)
        }
        podman::ContainerCommand::Image => Ok(Some(
            Liveness::new(executor, id, logs).start().map_err(remedy)?,
        )),
    }
}

/// After the hooks, the confirmed instance must still be running. A failed
/// hook or checkpoint keeps its own error and gains the container's death as
/// context; the hook checkpoint is left as the hooks saved it.
pub(super) fn confirm_hooks(
    executor: &Executor,
    id: &str,
    sample: Option<&Sample>,
    logs: Logs,
    hooks: Result<()>,
) -> Result<Option<Sample>> {
    let Some(sample) = sample else {
        return hooks.map(|()| None);
    };
    let liveness = Liveness::new(executor, id, logs);
    hooks.map_err(|error| remedy(liveness.explain(error, sample)))?;
    Ok(Some(liveness.recheck(sample).map_err(remedy)?))
}

/// Containers from before fingerprints are not verified.
fn verify_resume(
    plan: &mut CreationPlan<'_>,
    project: &Project,
    existing: &podman::ManagedContainer,
    name: &str,
    workspace: &str,
    provider: &str,
    store: &Store,
) -> Result<()> {
    let Some(previous) = existing.fingerprint.as_deref() else {
        return Ok(());
    };
    let fingerprint = plan.fingerprint()?;
    let config = project.config();
    let legacy_default = previous != fingerprint
        && config.workspace.mount.is_none()
        && previous == plan.legacy_default_fingerprint(project.root()?)?;
    let disabled_existing_mapping = config.environment.update_remote_user_uid == Some(false)
        && plan
            .mapping
            .as_ref()
            .and_then(crate::identity::Mapping::automatic)
            .is_some();
    if (previous != fingerprint && !legacy_default) || disabled_existing_mapping {
        let record = existing.creation_details.as_deref();
        let changes = record.map(|record| plan.drift_changes(store, previous, record));
        let unavailable = match &changes {
            None => "the container has no record of them",
            Some(None) => {
                "this client cannot read the container's record. Another client created the container, or the record is damaged"
            }
            Some(Some(_)) => "the record does not cover the setting that changed",
        };
        let mut lines = changes.flatten().unwrap_or_default();
        if disabled_existing_mapping {
            lines.push("  updateRemoteUserUID: automatic mapping is now disabled".into());
        }
        let detail = if lines.is_empty() {
            format!("Creation setting details are unavailable: {unavailable}.")
        } else {
            format!("Changed creation settings:\n{}", lines.join("\n"))
        };
        bail!(
            "configuration drift for {name}; run sshpod rebuild {workspace} --provider {provider} to replace it or restore its creation settings. The existing container has been preserved\n{detail}"
        );
    }
    if legacy_default && plan.default_mount_selinux {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "Existing container {name} was created without shared SELinux relabeling on the default workspace mount; run sshpod rebuild {workspace} --provider {provider} on SELinux-enforcing hosts to replace it (rebuilding discards the writable layer)."
            ),
        );
    }
    Ok(())
}

pub(super) fn report_metadata(
    image: &podman::PreparedImage,
    project: &Project,
    recorded: Option<&str>,
) {
    for line in image.metadata.report(
        project.config().environment.remote_user.as_deref(),
        recorded,
    ) {
        crate::progress::emit(crate::progress::Level::Warn, format_args!("{line}"));
    }
}
