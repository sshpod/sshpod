use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use super::environment_file::{self, Delivery, EnvironmentArgs};
use crate::provider::{
    CommandOutput, Executor, PrivateFile, Provider,
    facts::{self, HostFacts, StorageTarget},
};

mod lifecycle;
pub(crate) use lifecycle::{InvalidCreatedId, LifecycleCommandFailed, create, start};

const FACTS_OUTPUT_LIMIT: usize = 64 * 1024;

/// Podman arguments plus the private environment file, whose path the
/// executor inserts before argument `env_at`. Deliberately not `Debug`.
pub(super) struct Invocation {
    pub(super) args: Vec<String>,
    env_at: usize,
    env_file: String,
}

impl Invocation {
    fn private_file(&self) -> Option<PrivateFile<'_>> {
        (!self.env_file.is_empty()).then_some(PrivateFile {
            option: environment_file::OPTION,
            at: self.env_at,
            contents: self.env_file.as_bytes(),
        })
    }

    fn insert(&mut self, index: usize, arg: &str) {
        self.args.insert(index, arg.to_owned());
        if index <= self.env_at {
            self.env_at += 1;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum UserNamespace<'a> {
    KeepId,
    KeepIdMapped { uid: &'a str, gid: &'a str },
}

#[derive(Clone, Copy)]
pub(crate) enum NetworkMode {
    Host,
}

/// Which program the container runs as its main process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContainerCommand {
    /// A shell that waits for a stop signal replaces the image's entrypoint
    /// and command (`overrideCommand: true`, the image and Dockerfile default).
    Override,
    /// The prepared image's own ENTRYPOINT and CMD run unchanged
    /// (`overrideCommand: false`).
    Image,
}

/// The agent directory a new container binds at `/run/sshpod-agent`.
#[derive(Clone, Copy)]
pub(crate) struct AgentMount<'a> {
    pub(crate) generation: &'a str,
    pub(crate) source: &'a str,
    /// Apply a private `SELinux` label to the bind.
    pub(crate) relabel: bool,
}

pub(crate) struct ContainerSpec<'a> {
    pub(crate) secrets: Option<&'a str>,
    pub(crate) restart: crate::config::RestartPolicy,
    pub(crate) agent: Option<AgentMount<'a>>,
    pub(crate) name: &'a str,
    pub(crate) workspace: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) image: &'a str,
    pub(crate) command: ContainerCommand,
    pub(crate) image_user: Option<&'a str>,
    pub(crate) image_defaults: Option<&'a crate::devcontainer::image_metadata::DefaultsRecord>,
    pub(crate) mapping: &'a crate::identity::Mapping,
    pub(crate) fingerprint: &'a str,
    pub(crate) creation_details: Option<&'a str>,
    pub(crate) subdir_identity: Option<&'a str>,
    pub(crate) rebuild_token: Option<&'a str>,
    pub(crate) folder: &'a str,
    pub(crate) user_namespace: Option<UserNamespace<'a>>,
    pub(crate) init: bool,
    pub(crate) security_options: &'a [&'static str],
    pub(crate) cap_add: &'a [crate::devcontainer::capability::GrantableCapability],
    pub(crate) network_mode: Option<NetworkMode>,
    pub(crate) published_ports: &'a [super::PublishedPort],
    pub(crate) raw_run_args: &'a [crate::devcontainer::RawRunArg],
    /// The Feature contributions included in the settings above, recorded
    /// for reporting on resume.
    pub(crate) features: Option<&'a crate::devcontainer::feature_metadata::FeatureRuntime>,
    pub(crate) mounts: &'a [String],
    pub(crate) environment: &'a BTreeMap<String, String>,
    pub(crate) user: Option<&'a str>,
}

pub(crate) fn check_available(executor: &Executor) -> Result<String> {
    let output = executor
        .run_status(&executor.provider().podman(), &["--version".to_owned()])
        .with_context(|| {
            format!(
                "Podman is not installed on provider {:?} or cannot be executed",
                executor.provider_name()
            )
        })?;
    availability_output(executor, &output)
}

/// Check Podman like [`check_available`], over the same interactive
/// transport, and read host facts in the same invocation. Facts never change
/// the result; output beyond 64 KiB leaves every fact unknown.
pub(crate) fn check_available_with_facts(
    executor: &Executor,
    storage: &StorageTarget,
) -> Result<HostFacts> {
    let arguments = facts::version_arguments(&executor.provider().podman(), storage);
    let (output, exceeded) = executor
        .bounded_output("/bin/sh", &arguments, FACTS_OUTPUT_LIMIT)
        .with_context(|| {
            format!(
                "Podman is not installed on provider {:?} or cannot be executed",
                executor.provider_name()
            )
        })?;
    let (version, facts) = facts::split_version(&String::from_utf8_lossy(&output.stdout));
    availability_output(
        executor,
        &CommandOutput {
            status: output.status,
            stdout: version,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
    )?;
    Ok(if exceeded {
        HostFacts::default()
    } else {
        facts
    })
}

fn availability_output(executor: &Executor, output: &CommandOutput) -> Result<String> {
    if output.status.success() {
        let version = output.stdout.trim();
        if version.is_empty() {
            bail!(
                "Podman returned an empty version on provider {:?}",
                executor.provider_name()
            );
        }
        return Ok(version.to_owned());
    }
    if let Some(error) = executor.disconnected(output) {
        return Err(error.into());
    }
    // A missing executable reaches a shell on both providers: the remote login
    // shell, or the local `/bin/sh` that also reads host facts.
    let stderr = output.stderr.to_ascii_lowercase();
    if output.status.code() == Some(127)
        || stderr.contains("podman: not found")
        || stderr.contains("podman: command not found")
    {
        bail!(
            "Podman is not installed on provider {:?}: {}",
            executor.provider_name(),
            diagnostic(output)
        );
    }
    bail!(
        "Podman command failed on provider {:?} ({}): {}",
        executor.provider_name(),
        output.status,
        diagnostic(output)
    )
}

pub(crate) fn rename(executor: &Executor, id: &str, name: &str) -> Result<()> {
    executor.run(
        &executor.provider().podman(),
        &["rename".into(), "--".into(), id.into(), name.into()],
    )?;
    Ok(())
}

pub(crate) fn stop(executor: &Executor, name: &str) -> Result<()> {
    executor.run(
        &executor.provider().podman(),
        &["stop".to_owned(), name.to_owned()],
    )?;
    Ok(())
}

pub(crate) fn exec(
    executor: &Executor,
    container: &str,
    working_directory: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    program: &str,
    command_args: &[String],
) -> Result<()> {
    let invocation = exec_args(
        container,
        working_directory,
        user,
        environment,
        program,
        command_args,
        Delivery::File,
    );
    let podman = executor.provider().podman();
    match invocation.private_file() {
        Some(file) => executor.run_logged_private(&podman, &invocation.args, file),
        None => executor.run_logged(None, &podman, &invocation.args),
    }
}

/// Whether [`exec`] can deliver `environment` privately on this provider.
pub(crate) fn exec_environment_fits(
    executor: &Executor,
    environment: &BTreeMap<String, Option<String>>,
) -> bool {
    executor.private_file_fits(environment_file::file_len(environment_file::assigned(
        environment,
    )))
}

#[derive(Clone, Copy)]
pub(crate) enum SessionIo {
    Terminal,
    Binary,
}

pub(crate) fn session(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    command: &[String],
    io: SessionIo,
) -> Result<()> {
    use std::io::{self, IsTerminal};
    let (program, rest) = command.split_first().context("missing container command")?;
    let tty = matches!(io, SessionIo::Terminal)
        && io::stdin().is_terminal()
        && io::stdout().is_terminal();
    let mut invocation = exec_args(
        container,
        folder,
        user,
        environment,
        program,
        rest,
        session_delivery(executor),
    );
    invocation.insert(1, if tty { "-it" } else { "-i" });
    executor.session(&invocation.args, tty, invocation.private_file())
}

fn session_delivery(executor: &Executor) -> Delivery {
    if session_uses_private_file(executor) {
        Delivery::File
    } else {
        Delivery::Arguments
    }
}

pub(crate) fn monitor_lines(
    executor: &Executor,
    container: &str,
    location: (&str, Option<&str>),
    environment: &BTreeMap<String, Option<String>>,
    command: &[String],
    interval: std::time::Duration,
    receive: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let (program, rest) = command.split_first().context("missing monitor command")?;
    let mut invocation = exec_args(
        container,
        location.0,
        location.1,
        environment,
        program,
        rest,
        session_delivery(executor),
    );
    invocation.insert(1, "-i");
    executor.session_lines(
        &invocation.args,
        invocation.private_file(),
        interval + std::time::Duration::from_secs(30),
        crate::companion::telemetry::MAX_BYTES,
        receive,
    )
}

/// Capture a short, read-only container status command with no terminal.
pub(crate) fn capture_status(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    command: &[String],
    limit: usize,
) -> Result<crate::provider::WithheldOutput> {
    let (program, rest) = command
        .split_first()
        .context("missing container status command")?;
    let invocation = exec_args(
        container,
        folder,
        user,
        environment,
        program,
        rest,
        Delivery::Arguments,
    );
    executor.withheld_output(
        &executor.provider().podman(),
        &invocation.args,
        "collect sshpod-agent status",
        limit,
        super::time_limit(std::time::Duration::from_secs(10)),
    )
}

/// Best-effort retirement of staging left by a failed session launch.
pub(crate) fn cleanup_session(
    executor: &Executor,
    container: &str,
    user: Option<&str>,
    command: &[String],
) {
    let Some((program, rest)) = command.split_first() else {
        return;
    };
    let invocation = exec_args(
        container,
        "/",
        user,
        &BTreeMap::new(),
        program,
        rest,
        Delivery::Arguments,
    );
    let result = executor.timed_quiet_status(
        &executor.provider().podman(),
        &invocation.args,
        super::time_limit(std::time::Duration::from_secs(5)),
    );
    if !result.is_ok_and(|status| status.success()) {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "could not clean up the temporary sshpod-agent staging directory on provider {:?}",
                executor.provider_name()
            ),
        );
    }
}

pub(crate) fn git_identity_probe(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
) -> Result<crate::provider::WithheldOutput> {
    let args = [
        "-s",
        "TERM",
        "5",
        "/bin/sh",
        "-c",
        // BusyBox timeout signals only its direct child. An asynchronous
        // setsid child is not a group leader, so its PID remains the PGID.
        // Pin the original environment before another shell can filter it.
        r#"exec 3<"/proc/$$/environ" || exit 2
trap 'if [ -n "$!" ]; then kill -KILL "$!" 2>/dev/null; kill -KILL "-$!" 2>/dev/null; wait "$!"; fi; exit 124' TERM
setsid /bin/sh -c "$1" sshpod-git-identity <&3 3<&- &
wait "$!""#,
        "sshpod-git-identity",
        include_str!("git_identity.sh"),
    ]
    .map(str::to_owned);
    let invocation = exec_args(
        container,
        folder,
        user,
        environment,
        "timeout",
        &args,
        session_delivery(executor),
    );
    executor.capture_session_probe(
        &invocation.args,
        invocation.private_file(),
        256,
        super::time_limit(std::time::Duration::from_secs(15)),
    )
}

/// Whether [`session`] delivers environment values in a private file. An SSH
/// session's stdin belongs to the interactive client, so values stay in
/// arguments there. This is a documented residual; delivering them on stdin
/// would break job control and the terminal model.
pub(crate) fn session_uses_private_file(executor: &Executor) -> bool {
    matches!(executor.provider(), Provider::Local { .. })
}

fn labels(spec: &ContainerSpec<'_>) -> Vec<String> {
    let mut args = vec![
        "--label".to_owned(),
        "sshpod.managed=true".to_owned(),
        "--label".to_owned(),
        format!("sshpod.workspace={}", spec.workspace),
        "--label".to_owned(),
        format!("sshpod.provider={}", spec.provider),
        "--label".into(),
        "com.docker.compose.project=".into(),
        "--label".into(),
        format!("sshpod.fingerprint={}", spec.fingerprint),
        "--label".into(),
        format!(
            "sshpod.user-mapping=v1:{}:{}",
            spec.fingerprint, spec.mapping
        ),
        "--label".into(),
        format!(
            "sshpod.image-metadata={}",
            spec.image_defaults.map_or_else(
                || format!(
                    "v1:{}:{}",
                    spec.fingerprint,
                    spec.image_user.unwrap_or_default()
                ),
                |defaults| defaults.encode(spec.fingerprint, spec.image_user),
            )
        ),
        "--label".into(),
        format!("sshpod.folder={}", spec.folder),
        "--label".into(),
        format!(
            "sshpod.raw-run-args=v1:{}:{}",
            spec.fingerprint,
            spec.raw_run_args
                .iter()
                .map(|arg| arg.name().as_str())
                .collect::<Vec<_>>()
                .join(",")
        ),
    ];
    // Clear any claim inherited from the base image even when details
    // were unavailable at creation.
    args.extend([
        "--label".into(),
        format!(
            "sshpod.creation-details={}",
            spec.creation_details.unwrap_or_default()
        ),
    ]);
    if let Some(identity) = spec.subdir_identity {
        args.extend([
            "--label".into(),
            format!("sshpod.subdir-identity={identity}"),
        ]);
    }
    if let Some(token) = spec.rebuild_token {
        args.extend(["--label".into(), format!("sshpod.rebuild={token}")]);
    }
    // Always override image-inherited records, including when no Feature
    // contributes. Only an absent label on an existing container is legacy.
    let record = spec.features.map_or_else(
        || format!("v1:{}:", spec.fingerprint),
        |features| features.record(spec.fingerprint),
    );
    args.extend(["--label".into(), format!("sshpod.feature-runtime={record}")]);
    // Likewise, an empty value overrides an image's claim to a generation.
    args.extend([
        "--label".into(),
        format!("sshpod.secret-user={}", spec.secrets.unwrap_or_default()),
    ]);
    args.extend([
        "--label".into(),
        format!(
            "sshpod.agent-generation={}",
            spec.agent.map_or("", |agent| agent.generation)
        ),
    ]);
    args
}

fn operator_mounts(args: &mut Vec<String>, spec: &ContainerSpec<'_>) {
    if spec.secrets.is_some() {
        args.extend([
            "--mount".into(),
            format!(
                "type=tmpfs,destination={},tmpfs-mode=0700,U=true",
                crate::file_manifest::MOUNT
            ),
        ]);
    }
    if let Some(agent) = spec.agent {
        args.extend([
            "--mount".into(),
            format!(
                "type=bind,source={},target={},bind-propagation=rprivate{}",
                agent.source,
                crate::provider::agent::TARGET,
                if agent.relabel {
                    ",relabel=private"
                } else {
                    ""
                }
            ),
        ]);
    }
}

fn create_args(spec: &ContainerSpec<'_>) -> Result<Invocation> {
    let mut args = vec![
        "create".to_owned(),
        "--name".to_owned(),
        spec.name.to_owned(),
    ];
    if spec.restart == crate::config::RestartPolicy::UnlessStopped {
        args.push("--restart=unless-stopped".to_owned());
    }
    args.extend(labels(spec));
    operator_mounts(&mut args, spec);
    if let Some(auto) = spec.mapping.automatic() {
        anyhow::ensure!(
            spec.user_namespace.is_none(),
            "conflicting user namespace settings"
        );
        args.push(format!(
            "--userns=keep-id:uid={},gid={}",
            auto.session.uid, auto.session.gid
        ));
    } else if let Some(namespace) = spec.user_namespace {
        args.push(match namespace {
            UserNamespace::KeepId => "--userns=keep-id".to_owned(),
            UserNamespace::KeepIdMapped { uid, gid } => {
                format!("--userns=keep-id:uid={uid},gid={gid}")
            }
        });
    }
    if spec.init {
        args.push("--init".to_owned());
    }
    for option in spec.security_options {
        args.extend(["--security-opt".to_owned(), (*option).to_owned()]);
    }
    for capability in spec.cap_add {
        // Defend the execution boundary even against incorrectly constructed specs.
        anyhow::ensure!(
            crate::devcontainer::capability::GrantableCapability::parse(capability.as_str())
                .is_some(),
            "invalid or forbidden capability in container specification"
        );
        args.extend(["--cap-add".to_owned(), capability.as_str().to_owned()]);
    }
    let environment = EnvironmentArgs::new(
        spec.environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        Delivery::File,
    );
    let env_at = args.len();
    args.extend(environment.exposed);
    if let Some(auto) = spec.mapping.automatic() {
        args.extend(["--user".to_owned(), auto.process.to_string()]);
    } else if let Some(user) = spec.user {
        args.extend(["--user".to_owned(), user.to_owned()]);
    }
    for mount in spec.mounts {
        args.extend(["--mount".to_owned(), mount.clone()]);
    }
    if let Some(NetworkMode::Host) = spec.network_mode {
        // Defend the execution boundary: host mode cannot publish ports.
        anyhow::ensure!(
            spec.published_ports.is_empty(),
            "host networking cannot publish ports"
        );
        args.extend(["--network".to_owned(), "host".to_owned()]);
    }
    for port in spec.published_ports {
        args.extend(["--publish".to_owned(), publish_argument(*port)]);
    }
    args.extend(
        spec.raw_run_args
            .iter()
            .map(|arg| arg.argument().to_owned()),
    );
    match spec.command {
        ContainerCommand::Override => args.extend([
            "--entrypoint".to_owned(),
            "/bin/sh".to_owned(),
            "--".into(),
            spec.image.to_owned(),
            "-c".to_owned(),
            "trap 'exit 0' TERM INT; while :; do sleep 1000 & wait $!; done".to_owned(),
        ]),
        // Nothing follows the image, so Podman keeps its ENTRYPOINT and CMD.
        ContainerCommand::Image => args.extend(["--".into(), spec.image.to_owned()]),
    }
    Ok(Invocation {
        args,
        env_at,
        env_file: environment.file,
    })
}

fn publish_argument(port: super::PublishedPort) -> String {
    let span = |(start, end): (u16, u16)| {
        if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        }
    };
    format!(
        "{}:{}:{}/tcp",
        super::PublishedPort::BIND_ADDRESS,
        span(port.host),
        span(port.container)
    )
}

pub(super) fn exec_args(
    container: &str,
    working_directory: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    program: &str,
    command_args: &[String],
    delivery: Delivery,
) -> Invocation {
    let mut args = vec![
        "exec".to_owned(),
        "--workdir".to_owned(),
        working_directory.to_owned(),
    ];
    if let Some(user) = user {
        args.extend(["--user".to_owned(), user.to_owned()]);
    }
    let values = EnvironmentArgs::new(environment_file::assigned(environment), delivery);
    let env_at = args.len();
    args.extend(values.exposed);
    args.push(container.to_owned());
    if environment.values().any(Option::is_none) {
        args.push("env".into());
        for (name, _) in environment.iter().filter(|(_, value)| value.is_none()) {
            args.extend(["-u".into(), name.clone()]);
        }
        args.push("--".into());
        // Even after '--', env interprets '-' and assignments as environment operations.
        if program == "-" || program.contains('=') {
            args.extend([
                "/bin/sh".into(),
                "-c".into(),
                r#"exec "$@""#.into(),
                "sh".into(),
            ]);
        }
    }
    args.push(program.to_owned());
    args.extend_from_slice(command_args);
    Invocation {
        args,
        env_at,
        env_file: values.file,
    }
}

pub(super) fn command_failure<T>(
    executor: &Executor,
    operation: &str,
    output: &CommandOutput,
) -> Result<T> {
    if let Some(error) = executor.disconnected(output) {
        return Err(error.into());
    }
    if matches!(executor.provider(), Provider::Ssh { .. }) && output.status.code() == Some(127) {
        bail!(
            "Podman is not installed or the configured executable cannot be found on provider {:?}",
            executor.provider_name()
        );
    }
    bail!(
        "{operation} failed on provider {:?} ({}): {}",
        executor.provider_name(),
        output.status,
        diagnostic(output)
    )
}

fn diagnostic(output: &CommandOutput) -> &str {
    let stderr = output.stderr.trim();
    if stderr.is_empty() {
        "no diagnostic output"
    } else {
        stderr
    }
}

#[cfg(test)]
mod publish_tests;

#[cfg(test)]
mod tests;
