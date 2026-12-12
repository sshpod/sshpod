use std::collections::BTreeMap;

use anyhow::{Context, Result};

use crate::{
    devcontainer::{LifecycleCommand, LifecycleCommandValue},
    podman,
    provider::Executor,
};

#[cfg(test)]
use crate::devcontainer::NormalizedDevContainer;

pub(crate) fn run_host(
    executor: &Executor,
    workspace_directory: &str,
    command: Option<&LifecycleCommand>,
) -> Result<()> {
    let Some(command) = command else {
        return Ok(());
    };
    executor.progress(format_args!("Running initializeCommand on the provider"));
    run_stage(command, |program, args| {
        executor.run_logged(Some(workspace_directory), program, args)
    })
    .inspect_err(|_| {
        crate::progress::record_progress(
            crate::progress::Level::Error,
            format_args!("initializeCommand failed"),
        );
    })
    .context("initializeCommand failed")?;
    executor.completed(format_args!("Finished initializeCommand on the provider"));
    Ok(())
}

/// Whether running `command` starts any process. An empty parallel object
/// (`{}`) starts none, so it needs no environment.
pub(crate) fn launches_command(command: &LifecycleCommand) -> bool {
    match command {
        LifecycleCommand::Shell(_) | LifecycleCommand::Exec(_) => true,
        LifecycleCommand::Parallel(commands) => !commands.is_empty(),
    }
}

pub(crate) fn run_container(
    executor: &Executor,
    container: &str,
    workspace_folder: &str,
    user: Option<&str>,
    environment: &BTreeMap<String, Option<String>>,
    name: &str,
    command: Option<&LifecycleCommand>,
) -> Result<()> {
    let Some(command) = command else {
        return Ok(());
    };
    executor.progress(format_args!("Running {name} in the container"));
    run_stage(command, |program, args| {
        podman::exec(
            executor,
            container,
            workspace_folder,
            user,
            environment,
            program,
            args,
        )
    })
    .inspect_err(|_| {
        crate::progress::record_progress(
            crate::progress::Level::Error,
            format_args!("{name} failed"),
        );
    })
    .with_context(|| format!("{name} failed"))?;
    executor.completed(format_args!("Finished {name} in the container"));
    Ok(())
}

#[cfg(test)]
pub(crate) fn command_order(
    config: &NormalizedDevContainer,
    new_container: bool,
) -> Vec<&'static str> {
    let mut order = Vec::new();
    if config.lifecycle.initialize.is_some() {
        order.push("initializeCommand");
    }
    if new_container {
        for (name, command) in [
            ("onCreateCommand", config.lifecycle.on_create.as_ref()),
            (
                "updateContentCommand",
                config.lifecycle.update_content.as_ref(),
            ),
            ("postCreateCommand", config.lifecycle.post_create.as_ref()),
        ] {
            if command.is_some() {
                order.push(name);
            }
        }
    }
    if config.lifecycle.post_start.is_some() {
        order.push("postStartCommand");
    }
    order
}

fn run_stage(
    stage: &LifecycleCommand,
    run: impl Fn(&str, &[String]) -> Result<()> + Sync,
) -> Result<()> {
    let run_shell = |s: &String| run("/bin/sh", &["-c".into(), s.clone()]);
    let run_argv = |argv: &[String]| {
        let (program, args) = argv
            .split_first()
            .context("lifecycle command array is empty")?;
        run(program, args)
    };
    match stage {
        LifecycleCommand::Shell(s) => run_shell(s),
        LifecycleCommand::Exec(argv) => run_argv(argv),
        LifecycleCommand::Parallel(commands) => {
            let mut pending = commands.iter().peekable();
            let mut errors = Vec::new();
            while pending.peek().is_some() {
                std::thread::scope(|scope| -> Result<()> {
                    let mut workers = Vec::new();
                    for (label, command) in pending.by_ref().take(16) {
                        let worker = std::thread::Builder::new().spawn_scoped(
                            scope,
                            move || match command {
                                LifecycleCommandValue::Shell(s) => run_shell(s),
                                LifecycleCommandValue::Exec(argv) => run_argv(argv),
                            },
                        )?;
                        workers.push((label, worker));
                    }
                    for (label, worker) in workers {
                        if let Err(e) = worker
                            .join()
                            .map_err(|_| anyhow::anyhow!("worker for {label:?} terminated"))?
                        {
                            errors.push(format!("{label:?}: {e:#}"));
                        }
                    }
                    Ok(())
                })?;
            }
            anyhow::ensure!(
                errors.is_empty(),
                "parallel lifecycle commands failed: {}",
                errors.join(", ")
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::devcontainer::{ConfigOrigin, parse_bytes};

    use super::command_order;

    #[test]
    fn lifecycle_order_distinguishes_create_and_start() -> anyhow::Result<()> {
        let config = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("test.json"), None),
            br#"{
                "image":"alpine",
                "initializeCommand":"true",
                "onCreateCommand":"true",
                "updateContentCommand":["true"],
                "postCreateCommand":"true",
                "postStartCommand":"true"
            }"#,
        )?
        .validate()?;
        assert_eq!(
            command_order(&config, true),
            [
                "initializeCommand",
                "onCreateCommand",
                "updateContentCommand",
                "postCreateCommand",
                "postStartCommand"
            ]
        );
        assert_eq!(
            command_order(&config, false),
            ["initializeCommand", "postStartCommand"]
        );
        Ok(())
    }
}
