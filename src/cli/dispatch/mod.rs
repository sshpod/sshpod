//! Convert parsed command arguments into explicit operations for the binary.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;

use crate::{
    cli::actions::{
        Action,
        json::Inspection,
        secret::{Mapping, Operation},
        session::{Environment, SessionEntry},
    },
    workspace,
};

/// A parsed invocation, including OpenSSH stdio commands.
#[derive(Debug, Eq, PartialEq)]
pub enum Invocation {
    /// An operation using the original action interface.
    Action(Action),
    /// Print an OpenSSH entry for an inetd-mode server.
    SshConfigStdio {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Optional absolute container path to `sshd_config`.
        sshd_config: Option<String>,
        /// OpenSSH login user.
        user: Option<String>,
        /// Enable OpenSSH client agent forwarding.
        forward_agent: bool,
        /// Check for an SSH banner before printing the entry.
        check: bool,
    },
    /// Print an OpenSSH entry and install client public keys for the workspace session user.
    SshConfigAuthorize {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Loopback port, or stdio when omitted.
        port: Option<u16>,
        /// Optional absolute container path to `sshd_config`.
        sshd_config: Option<String>,
        /// OpenSSH login user.
        user: Option<String>,
        /// Enable OpenSSH client agent forwarding.
        forward_agent: bool,
        /// Check for an SSH banner before authorizing keys.
        check: bool,
        /// Read public keys from the client agent.
        authorize_agent: bool,
        /// Read public keys from these client files.
        authorize_keys: Vec<PathBuf>,
    },
    /// Upsert an entry in the managed file.
    SshConfigWrite {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Managed file override.
        file: Option<PathBuf>,
        /// Loopback port, or stdio when omitted.
        port: Option<u16>,
        /// Optional absolute container path to `sshd_config`.
        sshd_config: Option<String>,
        /// OpenSSH login user.
        user: Option<String>,
        /// Enable OpenSSH client agent forwarding.
        forward_agent: bool,
        /// Verify the relay before writing.
        check: bool,
        /// Read public keys from the client agent.
        authorize_agent: bool,
        /// Read public keys from these client files.
        authorize_keys: Vec<PathBuf>,
    },
    /// Remove an entry from the managed file.
    SshConfigRemove {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Managed file override.
        file: Option<PathBuf>,
    },
    /// Connect an OpenSSH client directly to an inetd-mode server.
    SshProxyStdio {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Optional absolute container path to `sshd_config`.
        sshd_config: Option<String>,
        /// Use non-interactive provider SSH for a probe.
        check: bool,
    },
    /// Fast-forward the managed Git checkout with an explicit SSH agent override.
    PullWithAgent {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Explicit agent forwarding override.
        forward_agent: Option<bool>,
    },
}

/// Dispatch a command, including the OpenSSH stdio transport.
///
/// # Errors
///
/// Returns an error if the parsed arguments cannot be dispatched.
pub fn invocation(matches: &ArgMatches) -> Result<Invocation> {
    match matches.subcommand() {
        Some(("ssh-config", args)) if args.get_flag("remove") => Ok(Invocation::SshConfigRemove {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            file: args.get_one::<PathBuf>("file").cloned(),
        }),
        Some(("ssh-config", args)) if !args.get_flag("stdout") => Ok(Invocation::SshConfigWrite {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            file: args.get_one::<PathBuf>("file").cloned(),
            port: args.get_one::<u16>("port").copied(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check: args.get_flag("check"),
            authorize_agent: args.get_flag("authorize-agent"),
            authorize_keys: args
                .get_many::<PathBuf>("authorize-key")
                .map_or_else(Vec::new, |paths| paths.cloned().collect()),
        }),
        Some(("ssh-config", args)) if authorizes_keys(args) => Ok(Invocation::SshConfigAuthorize {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            port: args.get_one::<u16>("port").copied(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check: args.get_flag("check"),
            authorize_agent: args.get_flag("authorize-agent"),
            authorize_keys: args
                .get_many::<PathBuf>("authorize-key")
                .map_or_else(Vec::new, |paths| paths.cloned().collect()),
        }),
        Some(("ssh-config", args)) if uses_stdio(args) => Ok(Invocation::SshConfigStdio {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check: args.get_flag("check"),
        }),
        Some(("ssh-proxy", args)) if uses_stdio(args) => Ok(Invocation::SshProxyStdio {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            check: args.get_flag("check"),
        }),
        Some(("pull", args)) if agent_override(args).is_some() => Ok(Invocation::PullWithAgent {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            forward_agent: agent_override(args),
        }),
        _ => handler(matches).map(Invocation::Action),
    }
}

fn uses_stdio(args: &ArgMatches) -> bool {
    args.get_one::<u16>("port").is_none()
}

fn authorizes_keys(args: &ArgMatches) -> bool {
    args.get_flag("authorize-agent") || args.contains_id("authorize-key")
}

/// Convert parsed command-line arguments into an action.
///
/// # Errors
///
/// Returns an error if the parsed arguments contain no supported subcommand.
/// Use [`invocation`] to dispatch OpenSSH stdio and key authorization commands.
pub fn handler(matches: &ArgMatches) -> Result<Action> {
    match matches.subcommand() {
        Some(("agent-lifetime", args)) => agent_lifetime(args),
        Some(("agent-relay", args)) => agent_relay(args),
        Some(("list", args)) if json(args) => Ok(Action::Json(Inspection::Workspaces)),
        None | Some(("list", _)) => Ok(Action::List),
        Some(("check", args)) => Ok(Action::Check {
            config: args.get_one::<String>("config").cloned(),
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("up", arguments)) => workspace_action(arguments, true),
        Some(("down", arguments)) => workspace_action(arguments, false),
        Some(("delete", args)) => delete_action(args),
        Some(("pull", args)) if agent_override(args).is_some() => {
            bail!("use invocation dispatch for pull agent forwarding overrides")
        }
        Some(("pull", args)) => Ok(Action::Pull {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("rebuild", args)) => Ok(Action::Rebuild {
            forward_agent: agent_override(args),
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            allow: allow_entries(args)?,
        }),
        Some(("secret", args)) => secret_action(args),
        Some(("status", args)) => status_action(args),
        Some(("exec", args)) => Ok(Action::Exec {
            environment: Environment::from_matches(args),
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            command: args
                .get_many::<String>("command")
                .context("missing command after --")?
                .cloned()
                .collect(),
            entry: if args.get_flag("recover") {
                SessionEntry::Recover
            } else {
                SessionEntry::Ordinary
            },
        }),
        Some(("ssh", args)) => Ok(Action::Shell {
            environment: Environment::from_matches(args),
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            // The parser rejects `--start` with `--recover`.
            entry: if args.get_flag("start") {
                SessionEntry::Start
            } else if args.get_flag("recover") {
                SessionEntry::Recover
            } else {
                SessionEntry::Ordinary
            },
        }),
        Some(("logs", args)) => Ok(Action::Logs {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
        }),
        Some(("ssh-config", args)) if authorizes_keys(args) => {
            bail!("use invocation dispatch for OpenSSH key authorization")
        }
        Some(("ssh-config" | "ssh-proxy", args)) if uses_stdio(args) => {
            bail!("use invocation dispatch for OpenSSH --stdio")
        }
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

fn status_action(args: &ArgMatches) -> Result<Action> {
    let workspace = required_string(args, "workspace")?;
    let provider = args.get_one::<String>("provider").cloned();
    let secrets = args.get_flag("secrets");
    Ok(if json(args) {
        Action::Json(Inspection::Workspace {
            workspace,
            provider,
            secrets,
        })
    } else {
        Action::Status {
            workspace,
            provider,
            secrets,
        }
    })
}

fn secret_action(args: &ArgMatches) -> Result<Action> {
    let (name, args) = args.subcommand().context("missing secret operation")?;
    let workspace = required_string(args, "workspace")?;
    let provider = args.get_one::<String>("provider").cloned();
    let operation = match name {
        "put" => Operation::Put(
            args.get_many::<std::path::PathBuf>("paths")
                .context("missing client paths")?
                .cloned()
                .collect(),
        ),
        "rm" => Operation::Remove,
        "map" | "unmap" | "maps" => {
            let operation = match name {
                "map" => Mapping::Map(
                    args.get_one::<std::path::PathBuf>("client")
                        .context("missing client path")?
                        .clone(),
                    required_string(args, "to")?,
                ),
                "unmap" => Mapping::Unmap(required_string(args, "to")?),
                _ => Mapping::List,
            };
            return Ok(Action::SecretMapping {
                workspace,
                provider,
                operation,
            });
        }
        _ => bail!("unsupported secret operation"),
    };
    Ok(Action::Secret {
        operation,
        workspace,
        provider,
        to: required_string(args, "to")?,
    })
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
            forward_agent: agent_override(matches),
            workspace,
            provider,
            devcontainer: matches.get_one::<String>("config").cloned(),
            repo,
            git_ref: matches.get_one::<String>("git-ref").cloned(),
            subdir: matches.get_one::<String>("subdir").cloned(),
            allow: allow_entries(matches)?,
        })
    } else {
        Ok(Action::Down {
            workspace,
            provider,
        })
    }
}

fn allow_entries(matches: &ArgMatches) -> Result<Vec<String>> {
    let entries = matches
        .get_many::<String>("allow")
        .map_or_else(Vec::new, |values| values.cloned().collect());
    ensure!(
        entries.is_empty() || matches.contains_id("provider"),
        "--allow requires --provider"
    );
    Ok(crate::config::parse_allow(&entries)?
        .iter()
        .map(ToString::to_string)
        .collect())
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

fn agent_lifetime(args: &ArgMatches) -> Result<Action> {
    Ok(Action::AgentLifetime(
        *args
            .get_one::<u32>("parent")
            .context("missing session parent")?,
    ))
}

fn agent_relay(args: &ArgMatches) -> Result<Action> {
    Ok(Action::AgentRelay(
        args.get_one::<std::path::PathBuf>("socket")
            .context("missing relay socket")?
            .clone(),
        args.get_flag("private"),
    ))
}

pub(super) fn agent_override(matches: &ArgMatches) -> Option<bool> {
    if matches.get_flag("forward-agent") {
        Some(true)
    } else if matches.get_flag("no-forward-agent") {
        Some(false)
    } else {
        None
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

fn delete_action(args: &ArgMatches) -> Result<Action> {
    Ok(Action::Delete {
        purge: args.get_flag("purge"),
        force: args.get_flag("force"),
        workspace: required_string(args, "workspace")?,
        provider: args.get_one::<String>("provider").cloned(),
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::{SessionEntry, handler};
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
            "--subdir",
            "services/api",
        ])?;
        assert_eq!(
            handler(&matches)?,
            Action::Up {
                forward_agent: None,
                workspace: "demo".to_owned(),
                provider: Some("sandbox".to_owned()),
                devcontainer: Some(".devcontainer/rust/devcontainer.json".to_owned()),
                repo: Some("https://example.invalid/project.git".to_owned()),
                git_ref: None,
                subdir: Some("services/api".to_owned()),
                allow: Vec::new(),
            }
        );
        Ok(())
    }

    #[test]
    fn dispatches_each_session_entry() -> anyhow::Result<()> {
        for (flag, expected) in [
            (None, SessionEntry::Ordinary),
            (Some("--recover"), SessionEntry::Recover),
            (Some("--start"), SessionEntry::Start),
        ] {
            let action = handler(
                &commands::new()
                    .try_get_matches_from(["sshpod", "ssh", "demo"].into_iter().chain(flag))?,
            )?;
            let Action::Shell { entry, .. } = action else {
                anyhow::bail!("expected ssh")
            };
            assert_eq!(entry, expected, "{flag:?}");
            if expected == SessionEntry::Start {
                continue;
            }
            let exec = ["sshpod", "exec", "demo"]
                .into_iter()
                .chain(flag)
                .chain(["--", "true"]);
            let action = handler(&commands::new().try_get_matches_from(exec)?)?;
            let Action::Exec { entry, .. } = action else {
                anyhow::bail!("expected exec")
            };
            assert_eq!(entry, expected, "{flag:?}");
        }
        Ok(())
    }

    #[test]
    fn root_dispatches_list() -> anyhow::Result<()> {
        let matches = commands::new().try_get_matches_from(["sshpod"])?;
        assert_eq!(handler(&matches)?, Action::List);
        Ok(())
    }

    #[test]
    fn validates_grants_and_requires_explicit_provider() -> anyhow::Result<()> {
        for command in ["up", "rebuild"] {
            let missing = commands::new().try_get_matches_from([
                "sshpod",
                command,
                "demo",
                "--allow",
                "host-network",
            ])?;
            assert_eq!(
                handler(&missing)
                    .err()
                    .context("missing provider error")?
                    .to_string(),
                "--allow requires --provider"
            );
            for entry in [
                "unknown",
                "RAW-RUN-ARGS",
                "privileged",
                "cap-add:ALL",
                "cap-add:SYS_ADMIN",
            ] {
                let invalid = commands::new().try_get_matches_from([
                    "sshpod",
                    command,
                    "demo",
                    "--provider",
                    "local",
                    "--allow",
                    entry,
                ])?;
                assert!(handler(&invalid).is_err(), "{entry}");
            }
            let matches = commands::new().try_get_matches_from([
                "sshpod",
                command,
                "demo",
                "--provider",
                "local",
                "--allow",
                "cap-add:net_raw",
                "--allow",
                "cap-add:CAP_NET_RAW",
                "--allow",
                "host-network",
                "--allow",
                "raw-run-args",
            ])?;
            let action = handler(&matches)?;
            let (Action::Up { allow, .. } | Action::Rebuild { allow, .. }) = action else {
                anyhow::bail!("expected creation action")
            };
            assert_eq!(allow, ["cap-add:NET_RAW", "host-network", "raw-run-args"]);
        }
        Ok(())
    }

    #[test]
    fn non_creation_commands_reject_allow_with_valid_positionals() -> anyhow::Result<()> {
        for command in ["check", "ssh", "down", "delete", "exec", "status"] {
            let mut arguments = vec!["sshpod", command];
            if command != "check" {
                arguments.push("demo");
            }
            arguments.extend(["--provider", "local"]);
            let mut valid = arguments.clone();
            if command == "exec" {
                valid.extend(["--", "true"]);
            }
            handler(&commands::new().try_get_matches_from(valid)?)?;

            arguments.extend(["--allow", "host-network"]);
            if command == "exec" {
                arguments.extend(["--", "true"]);
            }
            let error = commands::new()
                .try_get_matches_from(arguments)
                .err()
                .context("this command must reject --allow")?;
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
            assert!(error.to_string().contains("'--allow'"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn public_adapters_validate_before_loading_or_execution() -> anyhow::Result<()> {
        for (provider, entries, expected) in [
            (
                None,
                vec!["host-network".into()],
                "--allow requires --provider",
            ),
            (
                Some("local"),
                vec!["cap-add:SYS_ADMIN".into()],
                "runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
            ),
            (
                None,
                vec!["raw-run-args".into()],
                "--allow requires --provider",
            ),
        ] {
            assert_eq!(
                crate::cli::actions::up::execute_with_allow(
                    "demo", provider, None, None, None, &entries,
                )
                .err()
                .context("up must reject invalid grants")?
                .to_string(),
                expected
            );
            assert_eq!(
                crate::cli::actions::rebuild::execute_with_allow("demo", provider, &entries)
                    .err()
                    .context("rebuild must reject invalid grants")?
                    .to_string(),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn pull_agent_overrides_require_invocation_dispatch() -> anyhow::Result<()> {
        let plain = commands::new().try_get_matches_from(["sshpod", "pull", "demo"])?;
        assert_eq!(
            handler(&plain)?,
            Action::Pull {
                workspace: "demo".to_owned(),
                provider: None,
            }
        );
        for (flag, expected) in [
            ("--forward-agent", Some(true)),
            ("--no-forward-agent", Some(false)),
        ] {
            let matches = commands::new().try_get_matches_from(["sshpod", "pull", "demo", flag])?;
            assert!(handler(&matches).is_err(), "{flag}");
            assert_eq!(
                super::invocation(&matches)?,
                super::Invocation::PullWithAgent {
                    workspace: "demo".to_owned(),
                    provider: None,
                    forward_agent: expected,
                }
            );
        }
        Ok(())
    }
}
