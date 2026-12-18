//! Convert parsed command arguments into explicit operations for the binary.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;

use crate::{
    cli::actions::{
        Action,
        json::Inspection,
        monitor,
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
        forward_agent: Option<bool>,
        /// Explicitly select the default OpenSSH stdio transport.
        stdio: bool,
        /// Explicitly select the embedded server transport.
        companion: bool,
        /// Verify the relay before writing.
        check: bool,
        /// Read public keys from the client agent.
        authorize_agent: bool,
        /// Read public keys from these client files.
        authorize_keys: Vec<PathBuf>,
    },
    /// Repair executable paths in a managed file.
    SshConfigRefresh {
        /// Managed file override.
        file: Option<PathBuf>,
    },
    /// Verify an existing entry without making changes.
    SshConfigVerify {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Managed file override.
        file: Option<PathBuf>,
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
    /// Probe a recorded entry without staging or creating workspace files.
    SshProxyVerify {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Optional loopback port.
        port: Option<u16>,
        /// Optional absolute container path to `sshd_config`.
        sshd_config: Option<String>,
    },
    /// Generate an OpenSSH entry for the embedded SSH server.
    SshConfigAgent {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Print the entry instead of updating a managed file.
        stdout: bool,
        /// Managed file override.
        file: Option<PathBuf>,
        /// OpenSSH login user.
        user: Option<String>,
        /// Enable OpenSSH client agent forwarding.
        forward_agent: bool,
        /// Verify the relay after installing any requested public keys.
        check: bool,
        /// Read public keys from the client agent.
        authorize_agent: bool,
        /// Read public keys from these client files.
        authorize_keys: Vec<PathBuf>,
    },
    /// Connect an OpenSSH client to the embedded SSH server over stdio.
    SshProxyAgent {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Use non-interactive provider SSH for a probe.
        check: bool,
    },
    /// Inspect a workspace with a companion health snapshot.
    StatusHealth {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Also include session secret metadata.
        secrets: bool,
        /// Write JSON output.
        json: bool,
    },
    /// Stream workspace resource health with the companion monitor.
    Monitor {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Sampling, thresholds, and optional Herdr target.
        options: monitor::Options,
    },
    /// Fast-forward the managed Git checkout with an explicit SSH agent override.
    PullWithAgent {
        /// Logical workspace name.
        workspace: String,
        /// Optional provider target selection.
        provider: Option<String>,
        /// Explicit agent forwarding override.
        forward_agent: Option<bool>,
        /// Record this checked-out branch after updating it.
        git_ref: Option<String>,
        /// Runtime settings explicitly approved for this pull.
        allow: Vec<String>,
    },
}

/// Dispatch a command, including the OpenSSH stdio transport.
///
/// # Errors
///
/// Returns an error if the parsed arguments cannot be dispatched.
pub fn invocation(matches: &ArgMatches) -> Result<Invocation> {
    match matches.subcommand() {
        Some(("status", args)) if args.get_flag("health") => Ok(Invocation::StatusHealth {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            secrets: args.get_flag("secrets"),
            json: json(args),
        }),
        Some(("monitor", args)) => monitor_action(args),
        Some(("ssh-config", args)) => ssh_config(args),
        Some(("ssh-proxy", args)) if args.get_flag("sshpod-agent") => {
            Ok(Invocation::SshProxyAgent {
                workspace: required_string(args, "workspace")?,
                provider: args.get_one::<String>("provider").cloned(),
                check: args.get_flag("check"),
            })
        }
        Some(("ssh-proxy", args)) if args.get_flag("verify-only") => {
            Ok(Invocation::SshProxyVerify {
                workspace: required_string(args, "workspace")?,
                provider: args.get_one::<String>("provider").cloned(),
                port: args.get_one::<u16>("port").copied(),
                sshd_config: args.get_one::<String>("sshd-config").cloned(),
            })
        }
        Some(("ssh-proxy", args)) if uses_stdio(args) => Ok(Invocation::SshProxyStdio {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            check: args.get_flag("check"),
        }),
        Some(("pull", args))
            if agent_override(args).is_some()
                || args.contains_id("git-ref")
                || args.contains_id("allow") =>
        {
            Ok(Invocation::PullWithAgent {
                workspace: required_string(args, "workspace")?,
                provider: args.get_one::<String>("provider").cloned(),
                forward_agent: agent_override(args),
                git_ref: args.get_one::<String>("git-ref").cloned(),
                allow: allow_entries(args)?,
            })
        }
        _ => handler(matches).map(Invocation::Action),
    }
}

fn ssh_config(args: &ArgMatches) -> Result<Invocation> {
    match () {
        () if args.get_flag("sshpod-agent") && args.get_flag("stdout") => {
            Ok(Invocation::SshConfigAgent {
                workspace: required_string(args, "workspace")?,
                provider: args.get_one::<String>("provider").cloned(),
                stdout: args.get_flag("stdout"),
                file: args.get_one::<PathBuf>("file").cloned(),
                user: args.get_one::<String>("user").cloned(),
                forward_agent: args.get_flag("forward-agent"),
                check: args.get_flag("check"),
                authorize_agent: args.get_flag("authorize-agent"),
                authorize_keys: args
                    .get_many::<PathBuf>("authorize-key")
                    .map_or_else(Vec::new, |paths| paths.cloned().collect()),
            })
        }
        () if args.get_flag("refresh") => Ok(Invocation::SshConfigRefresh {
            file: args.get_one::<PathBuf>("file").cloned(),
        }),
        () if args.get_flag("verify") => Ok(Invocation::SshConfigVerify {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            file: args.get_one::<PathBuf>("file").cloned(),
        }),
        () if args.get_flag("remove") => Ok(Invocation::SshConfigRemove {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            file: args.get_one::<PathBuf>("file").cloned(),
        }),
        () if !args.get_flag("stdout") => Ok(Invocation::SshConfigWrite {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            file: args.get_one::<PathBuf>("file").cloned(),
            port: args.get_one::<u16>("port").copied(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            user: args.get_one::<String>("user").cloned(),
            forward_agent: agent_override(args),
            stdio: args.get_flag("stdio"),
            companion: args.get_flag("sshpod-agent"),
            check: args.get_flag("check"),
            authorize_agent: args.get_flag("authorize-agent"),
            authorize_keys: args
                .get_many::<PathBuf>("authorize-key")
                .map_or_else(Vec::new, |paths| paths.cloned().collect()),
        }),
        () if authorizes_keys(args) => Ok(Invocation::SshConfigAuthorize {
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
        () if uses_stdio(args) => Ok(Invocation::SshConfigStdio {
            workspace: required_string(args, "workspace")?,
            provider: args.get_one::<String>("provider").cloned(),
            sshd_config: args.get_one::<String>("sshd-config").cloned(),
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check: args.get_flag("check"),
        }),
        () => openssh_action("ssh-config", args).map(Invocation::Action),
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
/// Use [`invocation`] to dispatch stdio transports and key authorization commands.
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
        Some(("pull", args))
            if agent_override(args).is_some()
                || args.contains_id("git-ref")
                || args.contains_id("allow") =>
        {
            bail!("use invocation dispatch for pull approval, agent forwarding or ref overrides")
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
        Some(("monitor", _)) => bail!("use invocation dispatch for monitor"),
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
        Some((command @ ("ssh-config" | "ssh-proxy"), args)) => openssh_action(command, args),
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

fn openssh_action(command: &str, args: &ArgMatches) -> Result<Action> {
    ensure!(
        !args.get_flag("sshpod-agent"),
        "use invocation dispatch for OpenSSH --sshpod-agent"
    );
    let config = command == "ssh-config";
    ensure!(
        !config || !(args.get_flag("verify") || args.get_flag("refresh")),
        "use invocation dispatch for OpenSSH verification or refresh"
    );
    ensure!(
        !config || !authorizes_keys(args),
        "use invocation dispatch for OpenSSH key authorization"
    );
    ensure!(
        !uses_stdio(args),
        "use invocation dispatch for OpenSSH --stdio"
    );
    let workspace = required_string(args, "workspace")?;
    let provider = args.get_one::<String>("provider").cloned();
    let port = *args.get_one::<u16>("port").context("missing SSH port")?;
    let check = args.get_flag("check");
    Ok(if config {
        Action::SshConfig {
            workspace,
            provider,
            port,
            user: args.get_one::<String>("user").cloned(),
            forward_agent: args.get_flag("forward-agent"),
            check,
        }
    } else {
        Action::SshProxy {
            workspace,
            provider,
            port,
            check,
        }
    })
}

fn status_action(args: &ArgMatches) -> Result<Action> {
    ensure!(
        !args.get_flag("health"),
        "use invocation dispatch for status --health"
    );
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

fn monitor_action(args: &ArgMatches) -> Result<Invocation> {
    let threshold = |key| args.get_one::<u8>(key).copied();
    Ok(Invocation::Monitor {
        workspace: required_string(args, "workspace")?,
        provider: args.get_one::<String>("provider").cloned(),
        options: monitor::Options {
            once: args.get_flag("once"),
            json: json(args),
            interval: args.get_one::<u64>("interval").copied(),
            memory_threshold: threshold("memory-threshold"),
            cpu_threshold: threshold("cpu-threshold"),
            disk_threshold: threshold("disk-threshold"),
            inode_threshold: threshold("inode-threshold"),
            herdr_machine: args.get_one::<String>("herdr-machine").cloned(),
            herdr_workspace: args.get_one::<String>("herdr-workspace").cloned(),
        },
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
        Some(("show", arguments)) => Ok(Action::ProviderShow {
            name: required_string(arguments, "name")?,
            json: json(arguments),
            check: arguments.get_flag("check"),
        }),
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
mod tests;
