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

pub(crate) struct ContainerSpec<'a> {
    pub(crate) name: &'a str,
    pub(crate) workspace: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) image: &'a str,
    pub(crate) command: ContainerCommand,
    pub(crate) image_user: Option<&'a str>,
    pub(crate) mapping: &'a crate::identity::Mapping,
    pub(crate) fingerprint: &'a str,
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
    let delivery = if session_uses_private_file(executor) {
        Delivery::File
    } else {
        Delivery::Arguments
    };
    let mut invocation = exec_args(
        container,
        folder,
        user,
        environment,
        program,
        rest,
        delivery,
    );
    invocation.insert(1, if tty { "-it" } else { "-i" });
    executor.session(&invocation.args, tty, invocation.private_file())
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
            "sshpod.image-metadata=v1:{}:{}",
            spec.fingerprint,
            spec.image_user.unwrap_or_default()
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
    args
}

fn create_args(spec: &ContainerSpec<'_>) -> Result<Invocation> {
    let mut args = vec![
        "create".to_owned(),
        "--name".to_owned(),
        spec.name.to_owned(),
    ];
    args.extend(labels(spec));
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
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::{
        ContainerSpec, Delivery, UserNamespace, availability_output, create_args, exec_args,
    };
    use crate::devcontainer::capability::GrantableCapability;

    const SENTINEL: &str = "sentinel-4c1d";
    use crate::provider::{CommandOutput, Executor, Provider};

    fn output(code: i32, stderr: &str) -> CommandOutput {
        CommandOutput {
            status: ExitStatus::from_raw(code << 8),
            stdout: String::new(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn create_preserves_mount_argument_boundaries() -> anyhow::Result<()> {
        let capabilities = ["CHOWN", "NET_RAW"]
            .into_iter()
            .map(|name| {
                GrantableCapability::parse(name)
                    .ok_or_else(|| anyhow::anyhow!("invalid test capability"))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let environment = BTreeMap::from([
            ("MODE".to_owned(), SENTINEL.to_owned()),
            ("SSHPOD".to_owned(), "true".to_owned()),
        ]);
        let mounts = vec![
            "type=bind,source=/source two words;$x,target=/workspaces/demo,relabel=shared"
                .to_owned(),
            "type=volume,source=cache,target=/cache".to_owned(),
            "type=bind,source=/host/key with spaces;$x,target=/run/secrets/key,readonly".to_owned(),
        ];
        let invocation = create_args(&ContainerSpec {
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "alpine",
            command: super::ContainerCommand::Override,
            folder: "/workspaces/demo",
            user_namespace: None,
            init: true,
            security_options: &["label=disable", "no-new-privileges"],
            cap_add: &capabilities,
            network_mode: Some(super::NetworkMode::Host),
            published_ports: &[],
            raw_run_args: &[],
            features: None,
            image_user: None,
            mapping: &crate::identity::Mapping::Disabled,
            fingerprint: "v1:test",
            subdir_identity: None,
            rebuild_token: None,
            mounts: &mounts,
            environment: &environment,
            user: Some("developer"),
        })?;
        let args = &invocation.args;
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--name", "sshpod-demo-local"])
        );
        assert!(args.contains(&"sshpod.managed=true".to_owned()));
        assert!(args.contains(&"sshpod.workspace=demo".to_owned()));
        assert!(args.contains(&"sshpod.provider=local".to_owned()));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--label", "sshpod.raw-run-args=v1:v1:test:"])
        );
        assert!(!args.iter().any(|arg| arg.contains(SENTINEL)));
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("MODE") || arg == "--env")
        );
        assert_eq!(
            invocation.env_file,
            format!("MODE={SENTINEL}\nSSHPOD=true\n")
        );
        assert_eq!(
            args.get(invocation.env_at.saturating_sub(2)..invocation.env_at),
            Some(["--cap-add".to_owned(), "NET_RAW".to_owned()].as_slice())
        );
        assert_eq!(args.iter().filter(|arg| *arg == "--network").count(), 1);
        assert!(
            args.windows(3)
                .any(|args| args == ["--network", "host", "--entrypoint"])
        );
        let mounted = args
            .windows(2)
            .filter(|pair| pair.first().is_some_and(|arg| arg == "--mount"))
            .filter_map(|pair| pair.get(1))
            .collect::<Vec<_>>();
        assert_eq!(mounted, mounts.iter().collect::<Vec<_>>());
        let security = args
            .windows(2)
            .take_while(|pair| pair.first().is_some_and(|arg| arg != "--entrypoint"))
            .filter(|pair| pair.first().is_some_and(|arg| arg == "--security-opt"))
            .filter_map(|pair| pair.get(1).map(String::as_str))
            .collect::<Vec<_>>();
        assert_eq!(security, ["label=disable", "no-new-privileges"]);
        let capabilities = args
            .windows(2)
            .take_while(|pair| pair.first().is_some_and(|arg| arg != "--entrypoint"))
            .filter(|pair| pair.first().is_some_and(|arg| arg == "--cap-add"))
            .filter_map(|pair| pair.get(1).map(String::as_str))
            .collect::<Vec<_>>();
        assert_eq!(capabilities, ["CHOWN", "NET_RAW"]);
        Ok(())
    }

    #[test]
    fn create_places_raw_options_between_host_network_and_entrypoint() -> anyhow::Result<()> {
        use crate::devcontainer::{ConfigOrigin, normalize_runtime, parse_bytes};

        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            br#"{"image":"base","runArgs":["--shm-size=1g","--ulimit=nofile=1:2"]}"#,
        )?
        .validate()?;
        let options = normalize_runtime(&config)
            .and_then(|template| template.resolve_with(|_| anyhow::bail!("unexpected variable")))
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        let invocation = create_args(&ContainerSpec {
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "base",
            command: super::ContainerCommand::Override,
            image_user: None,
            mapping: &crate::identity::Mapping::Disabled,
            fingerprint: "v1:test",
            subdir_identity: None,
            rebuild_token: None,
            folder: "/workspace",
            user_namespace: None,
            init: true,
            security_options: &[],
            cap_add: &[],
            network_mode: Some(super::NetworkMode::Host),
            published_ports: &[],
            raw_run_args: options.raw_run_args(),
            features: None,
            mounts: &[],
            environment: &BTreeMap::new(),
            user: None,
        })?;
        // An empty environment needs no private file.
        assert!(invocation.private_file().is_none());
        let args = invocation.args;
        assert!(!args.iter().any(|arg| arg.starts_with("--env")));
        assert!(args.windows(2).any(|pair| pair
            == [
                "--label",
                "sshpod.raw-run-args=v1:v1:test:--shm-size,--ulimit"
            ]));
        let expected = [
            "--init",
            "--network",
            "host",
            "--shm-size=1g",
            "--ulimit=nofile=1:2",
            "--entrypoint",
        ];
        assert!(
            args.windows(expected.len())
                .any(|window| window == expected)
        );
        Ok(())
    }

    #[test]
    fn create_emits_exactly_one_joined_namespace_argument() -> anyhow::Result<()> {
        for (namespace, expected) in [
            (None, None),
            (Some(UserNamespace::KeepId), Some("--userns=keep-id")),
            (
                Some(UserNamespace::KeepIdMapped {
                    uid: "0001",
                    gid: "02",
                }),
                Some("--userns=keep-id:uid=0001,gid=02"),
            ),
        ] {
            for init in [false, true] {
                let args = create_args(&ContainerSpec {
                    name: "sshpod-demo-local",
                    workspace: "demo",
                    provider: "local",
                    image: "base",
                    command: super::ContainerCommand::Override,
                    folder: "/workspace",
                    user_namespace: namespace,
                    init,
                    security_options: &[],
                    cap_add: &[],
                    network_mode: None,
                    published_ports: &[],
                    raw_run_args: &[],
                    features: None,
                    image_user: None,
                    mapping: &crate::identity::Mapping::Explicit,
                    fingerprint: "v1:test",
                    subdir_identity: None,
                    rebuild_token: None,
                    mounts: &[],
                    environment: &BTreeMap::new(),
                    user: None,
                })?
                .args;
                assert_eq!(
                    args.iter()
                        .filter(|arg| arg.starts_with("--userns"))
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    expected.into_iter().collect::<Vec<_>>()
                );
                assert_eq!(
                    args.iter().filter(|arg| arg.starts_with("--init")).count(),
                    usize::from(init)
                );
                assert_eq!(
                    args.iter()
                        .take_while(|arg| *arg != "--")
                        .any(|arg| arg == "--init"),
                    init
                );
                assert!(args.windows(2).any(|pair| pair == ["--", "base"]));
                assert!(!args.iter().any(|arg| arg.starts_with("--net")));
            }
        }
        Ok(())
    }

    #[test]
    fn create_ends_with_the_override_shell_or_only_the_image() -> anyhow::Result<()> {
        use super::ContainerCommand;

        let shell = "trap 'exit 0' TERM INT; while :; do sleep 1000 & wait $!; done";
        for (command, suffix) in [
            (
                ContainerCommand::Override,
                ["--entrypoint", "/bin/sh", "--", "base", "-c", shell].as_slice(),
            ),
            (ContainerCommand::Image, ["--", "base"].as_slice()),
        ] {
            let args = create_args(&ContainerSpec {
                name: "sshpod-demo-local",
                workspace: "demo",
                provider: "local",
                image: "base",
                command,
                image_user: None,
                mapping: &crate::identity::Mapping::Disabled,
                fingerprint: "v1:test",
                subdir_identity: None,
                rebuild_token: None,
                folder: "/workspace",
                user_namespace: None,
                init: true,
                security_options: &[],
                cap_add: &[],
                network_mode: Some(super::NetworkMode::Host),
                published_ports: &[],
                raw_run_args: &[],
                features: None,
                mounts: &[],
                environment: &BTreeMap::new(),
                user: None,
            })?
            .args;
            let tail = args
                .get(args.len().saturating_sub(suffix.len() + 2)..)
                .ok_or_else(|| anyhow::anyhow!("short argument list"))?;
            // Every option precedes the command; nothing follows the image
            // when the image keeps its own ENTRYPOINT and CMD.
            assert_eq!(
                tail.iter().map(String::as_str).collect::<Vec<_>>(),
                [["--network", "host"].as_slice(), suffix].concat(),
                "{command:?}"
            );
            assert_eq!(
                args.iter().any(|arg| arg.starts_with("--entrypoint")),
                command == ContainerCommand::Override
            );
        }
        Ok(())
    }

    #[test]
    fn create_rejects_forbidden_capabilities_even_if_the_type_invariant_is_broken() {
        for capability in GrantableCapability::forbidden_test_values() {
            let spec = ContainerSpec {
                name: "sshpod-demo-local",
                workspace: "demo",
                provider: "local",
                image: "base",
                command: super::ContainerCommand::Override,
                image_user: None,
                mapping: &crate::identity::Mapping::Disabled,
                fingerprint: "v1:test",
                subdir_identity: None,
                rebuild_token: None,
                folder: "/workspace",
                user_namespace: None,
                init: false,
                security_options: &[],
                cap_add: &[capability],
                network_mode: None,
                published_ports: &[],
                raw_run_args: &[],
                features: None,
                mounts: &[],
                environment: &BTreeMap::new(),
                user: None,
            };
            assert!(create_args(&spec).is_err());
        }
    }

    #[test]
    fn exec_keeps_remote_environment_values_out_of_arguments() {
        let environment = BTreeMap::from([
            ("EDITOR".to_owned(), Some(SENTINEL.to_owned())),
            ("REMOVED".to_owned(), None),
        ]);
        let mut invocation = exec_args(
            "sshpod-demo-local",
            "/workspaces/demo",
            Some("developer"),
            &environment,
            "sh",
            &["-c".to_owned(), "true".to_owned()],
            Delivery::File,
        );
        assert!(!invocation.args.iter().any(|arg| arg.contains(SENTINEL)));
        assert!(!invocation.args.iter().any(|arg| arg.contains("EDITOR")));
        assert_eq!(invocation.env_file, format!("EDITOR={SENTINEL}\n"));
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--user", "developer"])
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["-u", "REMOVED"])
        );
        invocation.insert(1, "-i");
        let file = invocation
            .private_file()
            .map(|file| (file.option, file.at, file.contents));
        assert_eq!(
            file,
            Some(("--env-file", 6, format!("EDITOR={SENTINEL}\n").as_bytes()))
        );
        assert_eq!(
            invocation.args.get(6),
            Some(&"sshpod-demo-local".to_owned())
        );
    }

    #[test]
    fn exec_without_values_needs_no_private_file() {
        let environment = BTreeMap::from([("REMOVED".to_owned(), None)]);
        let invocation = exec_args("cid", "/w", None, &environment, "true", &[], Delivery::File);
        assert!(invocation.private_file().is_none());
    }

    #[test]
    fn interactive_ssh_sessions_keep_values_in_arguments() {
        // Documented residual: an SSH session's stdin belongs to the client.
        let environment = BTreeMap::from([("EDITOR".to_owned(), Some(SENTINEL.to_owned()))]);
        let invocation = exec_args(
            "cid",
            "/w",
            None,
            &environment,
            "sh",
            &[],
            Delivery::Arguments,
        );
        assert!(invocation.private_file().is_none());
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--env".to_owned(), format!("EDITOR={SENTINEL}")])
        );
    }

    #[test]
    fn unset_environment_preserves_special_executable_names() -> anyhow::Result<()> {
        for name in ["SSHPOD_X=1", "-"] {
            let args = exec_args(
                "cid",
                "/work",
                None,
                &BTreeMap::from([("INHERITED".into(), None)]),
                name,
                &[],
                Delivery::File,
            )
            .args;
            let mut command = args.iter().skip_while(|word| *word != "cid").skip(1);
            let program = command
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing program"))?;
            let result = std::process::Command::new(program)
                .env_clear()
                .args(command)
                .output()?;
            assert!(!result.status.success(), "missing executable {name:?}");
            assert_eq!(result.stdout, [] as [u8; 0]);
        }
        Ok(())
    }

    #[test]
    fn distinguishes_remote_availability_failures() {
        let executor = Executor::new(
            "sandbox",
            &Provider::Ssh {
                host: "sandbox".to_owned(),
                podman: "podman".to_owned(),
                ssh_args: Vec::new(),
            },
        );
        let unreachable = availability_output(&executor, &output(255, "connection refused"));
        assert!(
            unreachable
                .err()
                .is_some_and(|error| error.to_string().contains("unreachable"))
        );
        let missing = availability_output(&executor, &output(127, "podman: not found"));
        assert!(
            missing
                .err()
                .is_some_and(|error| error.to_string().contains("not installed"))
        );
    }
}
