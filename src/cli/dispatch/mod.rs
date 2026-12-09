//! Convert parsed command arguments into explicit operations for the binary.

use anyhow::{Context, Result, bail};
use clap::ArgMatches;

use crate::{
    cli::actions::{Action, json::Inspection, session::Environment},
    workspace,
};

/// Convert parsed command-line arguments into an action.
///
/// # Errors
///
/// Returns an error if the parsed arguments contain no supported subcommand.
pub fn handler(matches: &ArgMatches) -> Result<Action> {
    match matches.subcommand() {
        Some(("list", args)) if json(args) => Ok(Action::Json(Inspection::Workspaces)),
        None | Some(("list", _)) => Ok(Action::List),
        Some(("check", args)) => Ok(Action::Check {
            config: args.get_one::<String>("config").cloned(),
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("up", arguments)) => workspace_action(arguments, true),
        Some(("down", arguments)) => workspace_action(arguments, false),
        Some(("delete", args)) => Ok(Action::Delete {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("pull", args)) => Ok(Action::Pull {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("rebuild", args)) => Ok(Action::Rebuild {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("status", args)) if json(args) => Ok(Action::Json(Inspection::Workspace {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        })),
        Some(("status", args)) => Ok(Action::Status {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("exec", args)) => Ok(Action::Exec {
            environment: Environment::from_matches(args),
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            command: args
                .get_many::<String>("command")
                .context("missing command after --")?
                .cloned()
                .collect(),
        }),
        Some(("ssh", args)) => Ok(Action::Shell {
            environment: Environment::from_matches(args),
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            start: args.get_flag("start"),
        }),
        Some(("logs", args)) => Ok(Action::Logs {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("ssh-config", args)) => Ok(Action::SshConfig {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            port: *args.get_one::<u16>("port").context("missing SSH port")?,
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check: args.get_flag("check"),
        }),
        Some(("ssh-proxy", args)) => Ok(Action::SshProxy {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            port: *args.get_one::<u16>("port").context("missing SSH port")?,
            check: args.get_flag("check"),
        }),
        Some(("customizations", args)) => Ok(Action::Customizations {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            tool: args.get_one::<String>("tool").cloned(),
        }),
        Some(("forward", args)) => Ok(Action::Forward {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            mapping: args.get_one::<String>("mapping").cloned(),
            close_wait: args.get_one::<u8>("close-wait").copied(),
        }),
        Some(("provider", arguments)) => provider_action(arguments),
        Some(("doctor", args)) => Ok(match args.get_one::<String>("provider") {
            Some(provider) => Action::ProviderDoctor {
                provider: provider.clone(),
                json: json(args),
            },
            None if json(args) => Action::Json(Inspection::Doctor),
            None => Action::Doctor,
        }),
        Some((name, _)) => bail!("unsupported command: {name}"),
    }
}

fn workspace_action(matches: &ArgMatches, up: bool) -> Result<Action> {
    let workspace = matches
        .get_one::<String>("workspace")
        .context("workspace argument is missing")?
        .clone();
    let provider = matches.get_one::<String>("provider").cloned();
    if up {
        let repo = matches.get_one::<String>("repo").cloned();
        let name = matches.get_one::<String>("name");
        let (workspace, repo) = workspace::source_input(workspace, name.map(String::as_str), repo)?;
        Ok(Action::Up {
            workspace,
            provider,
            devcontainer: matches.get_one::<String>("config").cloned(),
            repo,
            git_ref: matches.get_one::<String>("git-ref").cloned(),
        })
    } else {
        Ok(Action::Down {
            workspace,
            provider,
        })
    }
}

fn provider_action(matches: &ArgMatches) -> Result<Action> {
    match matches.subcommand() {
        Some(("list", args)) if json(args) => Ok(Action::Json(Inspection::Providers)),
        Some(("list", _)) => Ok(Action::ProviderList),
        Some(("add", arguments)) => Ok(Action::ProviderAdd {
            name: required_string(arguments, "name")?,
            provider_type: required_string(arguments, "type")?,
            host: arguments.get_one::<String>("host").cloned(),
            podman: arguments.get_one::<String>("podman").cloned(),
            ssh_args: arguments
                .get_many::<String>("ssh-arg")
                .map_or_else(Vec::new, |values| values.cloned().collect()),
        }),
        Some(("delete", arguments)) => Ok(Action::ProviderDelete {
            name: required_string(arguments, "name")?,
        }),
        Some((name, _)) => bail!("unsupported provider command: {name}"),
        None => bail!("no provider command selected"),
    }
}

fn json(matches: &ArgMatches) -> bool {
    matches
        .get_one::<String>("output")
        .is_some_and(|format| format == "json")
}

fn required_string(matches: &ArgMatches, name: &str) -> Result<String> {
    matches
        .get_one::<String>(name)
        .cloned()
        .with_context(|| format!("{name} argument is missing"))
}

#[cfg(test)]
mod tests {
    use super::handler;
    use crate::cli::{actions::Action, commands};

    #[test]
    fn dispatches_commands() -> anyhow::Result<()> {
        let matches = commands::new().try_get_matches_from(["sshpod", "doctor"])?;
        assert_eq!(handler(&matches)?, Action::Doctor);
        let matches = commands::new().try_get_matches_from([
            "sshpod",
            "up",
            "demo",
            "--provider",
            "sandbox",
            "--config",
            ".devcontainer/rust/devcontainer.json",
            "--repo",
            "https://example.invalid/project.git",
        ])?;
        assert_eq!(
            handler(&matches)?,
            Action::Up {
                workspace: "demo".to_owned(),
                provider: Some("sandbox".to_owned()),
                devcontainer: Some(".devcontainer/rust/devcontainer.json".to_owned()),
                repo: Some("https://example.invalid/project.git".to_owned()),
                git_ref: None,
            }
        );
        Ok(())
    }

    #[test]
    fn root_dispatches_list() -> anyhow::Result<()> {
        let matches = commands::new().try_get_matches_from(["sshpod"])?;
        assert_eq!(handler(&matches)?, Action::List);
        Ok(())
    }
}
