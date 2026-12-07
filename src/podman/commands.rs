use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::provider::{CommandOutput, Executor, Provider};

pub(crate) struct ContainerSpec<'a> {
    pub(crate) name: &'a str,
    pub(crate) workspace: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) image: &'a str,
    pub(crate) fingerprint: &'a str,
    pub(crate) folder: &'a str,
    pub(crate) user_namespace: Option<&'a str>,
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
    if matches!(executor.provider(), Provider::Ssh { .. }) && output.status.code() == Some(255) {
        bail!(
            "provider {:?} is unreachable: {}",
            executor.provider_name(),
            diagnostic(output)
        );
    }
    if matches!(executor.provider(), Provider::Ssh { .. })
        && (output.status.code() == Some(127)
            || output
                .stderr
                .to_ascii_lowercase()
                .contains("podman: not found")
            || output
                .stderr
                .to_ascii_lowercase()
                .contains("podman: command not found"))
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

pub(crate) fn container_exists(executor: &Executor, name: &str) -> Result<bool> {
    let output = executor.run_status(
        &executor.provider().podman(),
        &["container".to_owned(), "exists".to_owned(), name.to_owned()],
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => command_failure(executor, "podman container exists", &output),
    }
}

pub(crate) fn build_image(
    executor: &Executor,
    dockerfile: &str,
    context: &str,
    target: Option<&str>,
    arguments: &BTreeMap<String, String>,
) -> Result<String> {
    let mut args = vec![
        "build".into(),
        "--quiet".into(),
        "--file".into(),
        dockerfile.into(),
    ];
    if let Some(stage) = target {
        args.extend(["--target".into(), stage.into()]);
    }
    for (key, value) in arguments {
        args.extend(["--build-arg".into(), format!("{key}={value}")]);
    }
    args.extend(["--".into(), context.into()]);
    let id = executor
        .run(&executor.provider().podman(), &args)
        .with_context(|| {
            format!("could not build Dockerfile {dockerfile:?} with context {context:?}")
        })?;
    let hex = id.strip_prefix("sha256:").unwrap_or(&id);
    anyhow::ensure!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "Podman build returned an invalid image ID"
    );
    Ok(id)
}

pub(crate) fn create(executor: &Executor, spec: &ContainerSpec<'_>) -> Result<String> {
    let id = executor.run(&executor.provider().podman(), &create_args(spec))?;
    anyhow::ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Podman create returned an invalid container ID"
    );
    Ok(id)
}

/// Remove only this container. Source mounts and volumes outlive the target.
pub(crate) fn remove(executor: &Executor, id: &str) -> Result<()> {
    executor.run(
        &executor.provider().podman(),
        &["rm".into(), "--force".into(), "--".into(), id.into()],
    )?;
    Ok(())
}

pub(crate) fn start(executor: &Executor, name: &str) -> Result<()> {
    executor.run(
        &executor.provider().podman(),
        &["start".to_owned(), name.to_owned()],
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
    let args = exec_args(
        container,
        working_directory,
        user,
        environment,
        program,
        command_args,
    );
    executor.run(&executor.provider().podman(), &args)?;
    Ok(())
}

pub(crate) fn session(
    executor: &Executor,
    container: &str,
    folder: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    command: &[String],
) -> Result<()> {
    use std::io::{self, IsTerminal};
    let (program, rest) = command.split_first().context("missing container command")?;
    let tty = io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal();
    let mut args = exec_args(container, folder, user, environment, program, rest);
    args.insert(1, if tty { "-it" } else { "-i" }.to_owned());
    executor.session(&args, tty)
}

fn create_args(spec: &ContainerSpec<'_>) -> Vec<String> {
    let mut args = vec![
        "create".to_owned(),
        "--name".to_owned(),
        spec.name.to_owned(),
        "--label".to_owned(),
        "sshpod.managed=true".to_owned(),
        "--label".to_owned(),
        format!("sshpod.workspace={}", spec.workspace),
        "--label".to_owned(),
        format!("sshpod.provider={}", spec.provider),
        "--label".into(),
        format!("sshpod.fingerprint={}", spec.fingerprint),
        "--label".into(),
        format!("sshpod.folder={}", spec.folder),
    ];
    if let Some(namespace) = spec.user_namespace {
        args.push(namespace.into());
    }
    for (key, value) in spec.environment {
        args.extend(["--env".to_owned(), format!("{key}={value}")]);
    }
    if let Some(user) = spec.user {
        args.extend(["--user".to_owned(), user.to_owned()]);
    }
    for mount in spec.mounts {
        args.extend(["--mount".to_owned(), mount.clone()]);
    }
    args.extend([
        "--entrypoint".to_owned(),
        "/bin/sh".to_owned(),
        "--".into(),
        spec.image.to_owned(),
        "-c".to_owned(),
        "trap 'exit 0' TERM INT; while :; do sleep 1000 & wait $!; done".to_owned(),
    ]);
    args
}

pub(super) fn exec_args(
    container: &str,
    working_directory: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    program: &str,
    command_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "exec".to_owned(),
        "--workdir".to_owned(),
        working_directory.to_owned(),
    ];
    if let Some(user) = user {
        args.extend(["--user".to_owned(), user.to_owned()]);
    }
    for (key, value) in environment {
        if let Some(value) = value {
            args.extend(["--env".to_owned(), format!("{key}={value}")]);
        }
    }
    args.push(container.to_owned());
    if environment.values().any(Option::is_none) {
        args.push("env".into());
        for (name, _) in environment.iter().filter(|(_, value)| value.is_none()) {
            args.extend(["-u".into(), name.clone()]);
        }
        args.push("--".into());
        // env parses an argv word containing '=' as an assignment even after '--'.
        // Keep that unusual executable name in a positional parameter.
        if program.contains('=') {
            args.extend(["/bin/sh".into(), "-c".into(), r#"exec "$@""#.into(), "sh".into()]);
        }
    }
    args.push(program.to_owned());
    args.extend_from_slice(command_args);
    args
}

pub(super) fn command_failure<T>(
    executor: &Executor,
    operation: &str,
    output: &CommandOutput,
) -> Result<T> {
    if matches!(executor.provider(), Provider::Ssh { .. }) && output.status.code() == Some(255) {
        bail!(
            "provider {:?} is unreachable: {}",
            executor.provider_name(),
            diagnostic(output)
        );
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
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::{ContainerSpec, availability_output, create_args, exec_args};
    use crate::provider::{CommandOutput, Executor, Provider};

    fn output(code: i32, stderr: &str) -> CommandOutput {
        CommandOutput {
            status: ExitStatus::from_raw(code << 8),
            stdout: String::new(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn constructs_create_command_with_labels_mounts_and_environment() {
        let environment = BTreeMap::from([("MODE".to_owned(), "dev".to_owned())]);
        let mounts = vec!["type=bind,source=/source,target=/workspaces/demo".to_owned()];
        let args = create_args(&ContainerSpec {
            name: "sshpod-demo-local",
            workspace: "demo",
            provider: "local",
            image: "alpine",
            folder: "/workspaces/demo",
            user_namespace: None,
            fingerprint: "v1:test",
            mounts: &mounts,
            environment: &environment,
            user: Some("developer"),
        });
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--name", "sshpod-demo-local"])
        );
        assert!(args.contains(&"sshpod.managed=true".to_owned()));
        assert!(args.contains(&"sshpod.workspace=demo".to_owned()));
        assert!(args.contains(&"sshpod.provider=local".to_owned()));
        assert!(args.contains(&"MODE=dev".to_owned()));
        assert!(args.contains(&"type=bind,source=/source,target=/workspaces/demo".to_owned()));
    }

    #[test]
    fn constructs_exec_command_with_remote_environment() {
        let environment = BTreeMap::from([("EDITOR".to_owned(), Some("vi".to_owned()))]);
        let args = exec_args(
            "sshpod-demo-local",
            "/workspaces/demo",
            Some("developer"),
            &environment,
            "sh",
            &["-c".to_owned(), "true".to_owned()],
        );
        assert!(args.contains(&"EDITOR=vi".to_owned()));
        assert!(args.windows(2).any(|pair| pair == ["--user", "developer"]));
    }

    #[test]
    fn unset_environment_keeps_an_assignment_shaped_program_as_an_executable() -> anyhow::Result<()> {
        let args = exec_args("cid","/work",None,&BTreeMap::from([("INHERITED".into(),None)]),"SSHPOD_X=1",&[]);
        let mut command = args.iter().skip_while(|word| *word != "cid").skip(1);
        let program = command.next().ok_or_else(|| anyhow::anyhow!("missing program"))?;
        let result = std::process::Command::new(program).env_clear().args(command).output()?;
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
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
