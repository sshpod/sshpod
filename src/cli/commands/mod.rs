//! Define command arguments, validation, and help text.

mod examples;

use clap::{
    Arg, ArgAction, ColorChoice, Command,
    builder::styling::{AnsiColor, Effects, Style, Styles},
};

pub(super) const OPTION_STYLE: Style = AnsiColor::Green.on_default();

fn styles() -> Styles {
    Styles::styled()
        .header(AnsiColor::Yellow.on_default() | Effects::BOLD)
        .usage(AnsiColor::Green.on_default() | Effects::BOLD)
        .literal(AnsiColor::Blue.on_default() | Effects::BOLD)
        .placeholder(OPTION_STYLE)
}

/// Build the sshpod command-line interface.
#[must_use]
pub fn new() -> Command {
    Command::new(env!("CARGO_PKG_NAME"))
        .version(env!("CARGO_PKG_VERSION"))
        .long_version(env!("SSHPOD_LONG_VERSION"))
        .author(env!("CARGO_PKG_AUTHORS"))
        .about(env!("CARGO_PKG_DESCRIPTION"))
        .long_about("Start and stop development containers from a project's devcontainer.json using local Podman or Podman on an existing SSH host.")
        .after_help("Examples:\n  sshpod provider add local --type local\n  sshpod up myproject --provider local\n  sshpod ssh myproject --provider local\n  sshpod up git@github.com:org/repo.git --provider vm\n\nRun 'sshpod <COMMAND> --help' for command details. Documentation: https://www.sshpod.com")
        .color(ColorChoice::Auto)
        .styles(styles())
        .subcommand(Command::new("agent-lifetime").hide(true)
            .arg(Arg::new("parent").required(true).value_parser(clap::value_parser!(u32))))
        .subcommand(Command::new("agent-relay").hide(true)
            .arg(Arg::new("socket").required(true).value_parser(clap::value_parser!(std::path::PathBuf)))
            .arg(Arg::new("private").long("private").action(ArgAction::SetTrue)))
        .subcommand(Command::new("check").about("Check Dev Container settings without starting a workspace").arg(config_path()).arg(provider_name()))
        .subcommand(Command::new("list").about("List configured workspaces and their status").arg(output_format()))
        .subcommand(workspace_command("up", "Create or start a workspace", true)
            .arg(allow_setting())
            .arg(Arg::new("repo").long("repo").value_name("URL")
                .help("Git repository to clone on the provider (SSH defaults to the current checkout's origin)"))
            .arg(Arg::new("name").long("name").value_name("WORKSPACE").help("Workspace name when the positional argument is a Git URL"))
            .arg(Arg::new("git-ref").long("ref").value_name("REF").help("Select a new Git checkout's ref or adopt a ref already recorded in an existing checkout"))
            .arg(Arg::new("subdir").long("subdir").value_name("PATH").help("Checkout-relative directory to use as the workspace root of a new managed Git checkout, such as services/api")))
        .subcommand(workspace_command(
            "down",
            "Stop a workspace without deleting it",
            false,
        ))
        .subcommand(session_environment(workspace_command("exec", "Run a command in a running workspace", false))
            .long_about(concat!(
                "Run a command in a running workspace.\n\n",
                "Without a terminal, a local provider with Podman older than 6.2 can leave the command running in the container if SIGINT or SIGTERM stops the client. ",
                "To stop it, open another session on the same workspace and provider and signal the command's container PID."
            ))
            .arg(recover())
            .arg(Arg::new("command").last(true).required(true).num_args(1..).value_name("COMMAND")
                .help("Command and arguments to run inside the workspace, after --")))
        .subcommand(ssh_config_command())
        .subcommand(openssh_transport(workspace_command("ssh-proxy", "Carry an OpenSSH connection to the workspace", false))
            .hide(true).arg(Arg::new("check").long("check").action(ArgAction::SetTrue).help("Use non-interactive SSH to reach the provider for a probe"))
            .arg(Arg::new("verify-only").long("verify-only").hide(true).action(ArgAction::SetTrue).requires("check").conflicts_with("sshpod-agent")))
        .subcommand(session_environment(workspace_command("ssh", "Open a shell in a running workspace", false))
            .arg(Arg::new("start").long("start").action(ArgAction::SetTrue).help("Start or resume the configured target before attaching"))
            .arg(recover().conflicts_with("start")))
        .subcommand(workspace_command("logs", "Read the latest local workspace provisioning log", false))
        .subcommand(workspace_command("pull", "Fast-forward the checked-out branch of a running managed workspace", false)
            .arg(allow_setting())
            .arg(Arg::new("git-ref").long("ref").value_name("BRANCH")
                .help("Record the current branch as the workspace ref after fast-forwarding it from origin")))
        .subcommand(secret_command())
        .subcommand(workspace_command("status", "Inspect a workspace target", false).arg(output_format())
            .arg(Arg::new("health").long("health").action(ArgAction::SetTrue)
                .help("Collect workspace resource health with sshpod-agent"))
            .arg(Arg::new("secrets").long("secrets").action(ArgAction::SetTrue)
                .help("Inspect session secret names and age without reading contents")))
        .subcommand(monitor_command())
        .subcommand(workspace_command("delete", "Remove the workspace container and target binding; keep the checkout and volumes by default", false)
            .arg(Arg::new("purge").long("purge").action(ArgAction::SetTrue).help("Also remove an exclusively owned managed Git checkout"))
            .arg(Arg::new("force").long("force").requires("purge").action(ArgAction::SetTrue).help("Skip the Git data-loss check and confirmation")))
        .subcommand(workspace_command("customizations", "Print project tool customizations as JSON", false)
            .arg(Arg::new("tool").long("tool").value_name("NAME")
                .help("Print only one tool namespace, such as vscode")))
        .subcommand(workspace_command("forward", "Forward configured container TCP ports on local loopback until interrupted", false)
            .arg(Arg::new("close-wait").long("close-wait").value_name("SECONDS")
                .value_parser(clap::value_parser!(u8).range(1..=30))
                .help("Allow 1–30 seconds for a reply after TCP half-close (socat only; default 2)"))
            .arg(Arg::new("mapping").value_name("[LOCAL:]REMOTE").help("Forward one port explicitly (local port 0 selects a free port)")))
        .subcommand(workspace_command("rebuild", "Replace a managed container with one built from its selected configuration", false).arg(allow_setting()))
        .subcommand(provider_command())
        .subcommand(Command::new("doctor").about(
            "Check local Podman or a configured provider",
        ).arg(output_format()).arg(provider_name()))
        .mut_subcommands(examples::attach)
}

fn secret_command() -> Command {
    let destination = Arg::new("to")
        .long("to")
        .required(true)
        .value_name("CONTAINER_FILE")
        .help("Destination /run/sshpod-secrets/files/<name>");
    let to = Arg::new("to")
        .long("to")
        .required(true)
        .value_name("CONTAINER_DIR")
        .help("Managed link under an existing session-user-owned tmpfs directory");
    Command::new("secret")
        .about("Manage session files on container tmpfs")
        .subcommand_required(true)
        .subcommand(
            workspace_command(
                "map",
                "Save a client file path for automatic delivery on startup",
                false,
            )
            .arg(
                Arg::new("client")
                    .value_name("CLIENT_FILE")
                    .required(true)
                    .value_parser(clap::value_parser!(std::path::PathBuf))
                    .help("Local file to deliver on startup"),
            )
            .arg(destination.clone()),
        )
        .subcommand(
            workspace_command(
                "unmap",
                "Forget a mapping; reconcile on the next startup",
                false,
            )
            .arg(destination),
        )
        .subcommand(workspace_command(
            "maps",
            "List configured file paths without contacting the provider",
            false,
        ))
        .subcommand(
            workspace_command(
                "put",
                "Publish or replace a complete set of session files",
                false,
            )
            .arg(to.clone())
            .arg(
                Arg::new("paths")
                    .value_name("CLIENT_PATH")
                    .help("Local file to publish into the workspace destination (repeatable)")
                    .num_args(1..)
                    .required(true)
                    .value_parser(clap::value_parser!(std::path::PathBuf)),
            ),
        )
        .subcommand(workspace_command("rm", "Remove a managed set of session files", false).arg(to))
}

fn session_environment(command: Command) -> Command {
    command
        .arg(Arg::new("git-identity").long("git-identity").action(ArgAction::SetTrue)
            .help("Fill missing workspace Git identity from client global settings for this session")
            .long_help("Supply the client's Git user.name and user.email for this session when the workspace does not configure them; sshpod never writes Git configuration. See https://www.sshpod.com/openssh#git-identity-for-ssh-and-exec"))
        .arg(
            Arg::new("env")
                .long("env")
                .value_name("NAME[=VALUE]")
                .action(ArgAction::Append)
                .help("Set a variable for this session or inherit a named client variable"),
        )
        .arg(
            Arg::new("env-file")
                .long("env-file")
                .value_name("PATH")
                .action(ArgAction::Append)
                .value_parser(clap::value_parser!(std::path::PathBuf))
                .help("Read literal NAME=VALUE settings from a local file"),
        )
}

fn recover() -> Arg {
    Arg::new("recover")
        .long("recover")
        .action(ArgAction::SetTrue)
        .help("If the Dev Container configuration is invalid, enter the running container as its recorded session user and folder, without remoteUser, remoteEnv, userEnvProbe, or postAttachCommand")
}

fn allow_setting() -> Arg {
    Arg::new("allow")
        .long("allow")
        .value_name("SETTING")
        .action(ArgAction::Append)
        .num_args(1)
        .help("Approve one runtime setting for this invocation (repeatable); --allow requires --provider")
}

fn ssh_config_command() -> Command {
    let write_options = [
        "stdout",
        "check",
        "authorize-agent",
        "authorize-key",
        "port",
        "stdio",
        "sshd-config",
        "sshpod-agent",
        "user",
        "forward-agent",
        "no-forward-agent",
    ];
    openssh_transport(Command::new("ssh-config")
        .about("Manage an OpenSSH entry for an SSH server inside the workspace")
        .arg(Arg::new("workspace").value_name("WORKSPACE").required_unless_present("refresh")
            .help("Logical workspace name"))
        .arg(provider_name())
        .arg(Arg::new("stdout").long("stdout").action(ArgAction::SetTrue).conflicts_with("file")
            .help("Print a raw Host entry to stdout"))
        .arg(Arg::new("file").long("file").value_name("PATH")
            .value_parser(clap::value_parser!(std::path::PathBuf))
            .help("Use this managed SSH config file (default: remembered file, sshConfigPath, or ~/.ssh/sshpod)"))
        .arg(Arg::new("remove").long("remove").action(ArgAction::SetTrue)
            .conflicts_with_all(write_options)
            .help("Remove this workspace and provider's Host entry"))
        .arg(Arg::new("refresh").long("refresh").action(ArgAction::SetTrue)
            .conflicts_with_all(write_options)
            .conflicts_with_all(["workspace", "provider", "remove", "verify"])
            .help("Refresh ProxyCommand executables in managed files (restrict to one file with --file)"))
        .arg(Arg::new("verify").long("verify").action(ArgAction::SetTrue)
            .conflicts_with_all(write_options)
            .conflicts_with("remove")
            .help("Verify an existing entry and probe the running workspace without writes or authorization"))
        .arg(Arg::new("check").long("check").action(ArgAction::SetTrue)
            .help("Check the workspace SSH banner before writing or printing the entry"))
        .arg(Arg::new("forward-agent").long("forward-agent").action(ArgAction::SetTrue)
            .help("Allow the workspace SSH session to use the client agent"))
        .arg(Arg::new("no-forward-agent").long("no-forward-agent").action(ArgAction::SetTrue)
            .conflicts_with("forward-agent").help("Disable OpenSSH client agent forwarding"))
        .arg(Arg::new("user").long("user").value_name("USER").help("OpenSSH login user inside the workspace"))
        .arg(Arg::new("authorize-agent").long("authorize-agent").action(ArgAction::SetTrue)
            .help("Authorize public keys from the local SSH agent for the workspace session user"))
        .arg(Arg::new("authorize-key").long("authorize-key").value_name("PATH").action(ArgAction::Append)
            .value_parser(clap::value_parser!(std::path::PathBuf))
            .help("Authorize keys from a local OpenSSH public key file (repeatable)")))
    .long_about("Manage an OpenSSH entry for a workspace. Updates preserve recorded connection options unless you explicitly change them. Use --verify for a read-only check of an existing entry.")
}

fn openssh_transport(command: Command) -> Command {
    command
        .arg(
            Arg::new("port")
                .long("port")
                .value_name("PORT")
                .value_parser(clap::value_parser!(u16).range(1..))
                .help("Relay to this SSH server port on container loopback"),
        )
        .arg(
            Arg::new("stdio")
                .long("stdio")
                .action(ArgAction::SetTrue)
                .conflicts_with("port")
                .help("Run OpenSSH sshd -i directly over container standard input and output (default)"),
        )
        .arg(
            Arg::new("sshpod-agent")
                .long("sshpod-agent")
                .action(ArgAction::SetTrue)
                .conflicts_with_all(["port", "stdio", "sshd-config"])
                .help("Use the embedded SSH server from sshpod-agent over container stdio"),
        )
        .arg(
            Arg::new("sshd-config")
                .long("sshd-config")
                .value_name("PATH")
                .conflicts_with("port")
                .value_parser(clap::builder::ValueParser::new(|path: &str| {
                    super::actions::ssh_config::validate_sshd_config(path).map(|()| path.to_owned())
                }))
                .help("Use this absolute container path to sshd_config in stdio mode"),
        )
}

fn output_format() -> Arg {
    Arg::new("output")
        .long("output")
        .value_name("FORMAT")
        .value_parser(["text", "json"])
        .help("Select human-readable text or JSON output")
}

fn monitor_command() -> Command {
    let threshold = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("PERCENT")
            .value_parser(clap::value_parser!(u8).range(1..=100))
            .help(format!("{help} (1 to 100, default: 90%)"))
    };
    workspace_command(
        "monitor",
        "Monitor workspace resource health with sshpod-agent",
        false,
    )
    .arg(output_format())
    .arg(
        Arg::new("once")
            .long("once")
            .action(ArgAction::SetTrue)
            .help("Sample once and exit"),
    )
    .arg(
        Arg::new("interval")
            .long("interval")
            .value_name("SECONDS")
            .value_parser(clap::value_parser!(u64).range(1..=3600))
            .help("Seconds between samples, 1 to 3600 (default: 5)"),
    )
    .arg(threshold(
        "memory-threshold",
        "Alert at this percentage of the memory limit, or of provider memory without a limit",
    ))
    .arg(threshold(
        "cpu-threshold",
        "Alert at this percentage of the CPU quota, or of provider CPUs without a quota",
    ))
    .arg(threshold(
        "disk-threshold",
        "Alert at this percentage of usable workspace disk space",
    ))
    .arg(threshold(
        "inode-threshold",
        "Alert at this percentage of usable workspace inodes",
    ))
    .arg(
        Arg::new("herdr-machine")
            .long("herdr-machine")
            .value_name("ID_OR_LABEL")
            .value_parser(herdr_machine)
            .help("Send pressure notifications to a saved Herdr machine"),
    )
    .arg(
        Arg::new("herdr-workspace")
            .long("herdr-workspace")
            .value_name("ID")
            .value_parser(herdr_workspace)
            .help("Publish health metadata for a Herdr workspace"),
    )
}

fn herdr_machine(value: &str) -> Result<String, &'static str> {
    crate::companion::herdr::validate_machine(value)?;
    Ok(value.to_owned())
}

fn herdr_workspace(value: &str) -> Result<String, &'static str> {
    crate::companion::herdr::validate_workspace(value)?;
    Ok(value.to_owned())
}

fn workspace_command(name: &'static str, about: &'static str, accepts_config: bool) -> Command {
    let workspace = if name == "up" {
        Arg::new("workspace")
            .value_name("WORKSPACE_OR_URL")
            .help("Workspace name or a Git URL to clone on the provider")
    } else {
        Arg::new("workspace")
            .value_name("WORKSPACE")
            .help("Logical workspace name")
    };
    let command = Command::new(name)
        .about(about)
        .arg(workspace.required(true))
        .arg(provider_name());
    let command = if matches!(name, "up" | "rebuild" | "ssh" | "exec" | "pull") {
        command
            .arg(
                Arg::new("forward-agent")
                    .long("forward-agent")
                    .action(ArgAction::SetTrue)
                    .help("Allow this trusted workspace to use the client SSH agent"),
            )
            .arg(
                Arg::new("no-forward-agent")
                    .long("no-forward-agent")
                    .action(ArgAction::SetTrue)
                    .conflicts_with("forward-agent")
                    .help("Disable agent forwarding for this invocation"),
            )
    } else {
        command
    };
    if accepts_config {
        command.arg(config_path())
    } else {
        command
    }
}

fn provider_name() -> Arg {
    Arg::new("provider")
        .long("provider")
        .value_name("NAME")
        .help("Provider target to use")
}

fn config_path() -> Arg {
    Arg::new("config")
        .long("config")
        .value_name("PATH")
        .help("Select a discovered devcontainer.json by workspace-relative path")
}

fn provider_command() -> Command {
    Command::new("provider")
        .about("Manage local and SSH providers")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("list")
                .about("List configured providers")
                .arg(output_format()),
        )
        .subcommand(
            Command::new("show")
                .about("Show provider settings, SSH configuration and workspace state")
                .arg(
                    Arg::new("name")
                        .value_name("NAME")
                        .required(true)
                        .help("Provider to show"),
                )
                .arg(output_format())
                .arg(
                    Arg::new("check")
                        .long("check")
                        .action(ArgAction::SetTrue)
                        .help("Run provider readiness checks"),
                ),
        )
        .subcommand(
            Command::new("add")
                .about("Add a local or SSH provider")
                .arg(
                    Arg::new("name")
                        .value_name("NAME")
                        .required(true)
                        .help("Name used with --provider"),
                )
                .arg(
                    Arg::new("type")
                        .long("type")
                        .value_name("local|ssh")
                        .value_parser(["local", "ssh"])
                        .required(true)
                        .help("Run Podman on this machine (local) or on an OpenSSH host (ssh)"),
                )
                .arg(
                    Arg::new("host")
                        .long("host")
                        .value_name("SSH_CONFIG_HOST")
                        .help("OpenSSH host or alias; required for an SSH provider"),
                )
                .arg(
                    Arg::new("podman")
                        .long("podman")
                        .value_name("COMMAND")
                        .help("Podman-compatible executable or path (default: podman)"),
                )
                .arg(
                    Arg::new("ssh-arg")
                        .long("ssh-arg")
                        .value_name("ARG")
                        .help("OpenSSH argument to store (repeatable)")
                        .action(ArgAction::Append)
                        .allow_hyphen_values(true),
                ),
        )
        .subcommand(
            Command::new("delete")
                .about("Delete a provider and its workspace target bindings")
                .arg(
                    Arg::new("name")
                        .value_name("NAME")
                        .required(true)
                        .help("Provider to delete; its containers and checkouts are kept"),
                ),
        )
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::new;

    #[test]
    fn git_identity_is_an_invocation_option_only_on_ssh_and_exec() {
        for sub in new().get_subcommands() {
            assert_eq!(
                sub.get_arguments()
                    .any(|arg| arg.get_long() == Some("git-identity")),
                matches!(sub.get_name(), "ssh" | "exec")
            );
        }
        for args in [
            &["ssh", "demo", "--git-identity"][..],
            &["ssh", "demo", "--start", "--git-identity"],
            &["exec", "demo", "--git-identity", "--", "true"],
        ] {
            assert!(
                new()
                    .try_get_matches_from(["sshpod"].into_iter().chain(args.iter().copied()))
                    .is_ok()
            );
        }
        for sub in ["ssh-proxy", "ssh-config"] {
            assert!(
                new()
                    .try_get_matches_from(["sshpod", sub, "demo", "--check", "--git-identity"])
                    .is_err()
            );
        }
    }

    #[test]
    fn command_definition_is_valid() {
        new().debug_assert();
    }

    #[test]
    fn monitor_help_shows_all_threshold_defaults() {
        let help = super::monitor_command().render_long_help().to_string();
        for flag in [
            "--memory-threshold",
            "--cpu-threshold",
            "--disk-threshold",
            "--inode-threshold",
        ] {
            let description = help
                .lines()
                .skip_while(|line| !line.trim_start().starts_with(flag))
                .skip(1)
                .take_while(|line| !line.trim().is_empty())
                .collect::<String>();
            assert!(
                description.contains("default: 90%"),
                "{flag}: {description}"
            );
        }
    }

    #[test]
    fn health_and_monitor_arguments_validate_at_parse_time() -> anyhow::Result<()> {
        let parse = |command, args: &[&str]| {
            new().try_get_matches_from(
                ["sshpod", command, "demo"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        for args in [
            &["--health"][..],
            &["--health", "--secrets"],
            &["--health", "--secrets", "--output", "json"],
            &["--health", "--output", "text"],
        ] {
            assert!(
                parse("status", args)?
                    .subcommand_matches("status")
                    .context("expected status")?
                    .get_flag("health")
            );
        }
        let flags = [
            "--once",
            "--output",
            "json",
            "--interval",
            "3600",
            "--memory-threshold",
            "1",
            "--cpu-threshold",
            "100",
            "--disk-threshold",
            "80",
            "--inode-threshold",
            "70",
            "--herdr-machine",
            "Build machine.1",
            "--herdr-workspace",
            "demo-1.dev",
        ];
        let matches = parse("monitor", &flags)?;
        let args = matches
            .subcommand_matches("monitor")
            .context("expected monitor")?;
        assert_eq!(args.get_one::<u64>("interval"), Some(&3600));
        assert_eq!(args.get_one::<u8>("memory-threshold"), Some(&1));
        assert_eq!(args.get_one::<u8>("cpu-threshold"), Some(&100));
        parse("monitor", &["--interval", "1"])?;
        for value in ["0", "3601"] {
            assert!(parse("monitor", &["--interval", value]).is_err());
        }
        for flag in [
            "--memory-threshold",
            "--cpu-threshold",
            "--disk-threshold",
            "--inode-threshold",
        ] {
            for value in ["0", "101"] {
                assert!(parse("monitor", &[flag, value]).is_err(), "{flag} {value}");
            }
        }
        let max = "a".repeat(128);
        let over = "a".repeat(129);
        for flag in ["--herdr-machine", "--herdr-workspace"] {
            parse("monitor", &[flag, &max])?;
            for value in [
                "", "-flag", "foo;bar", " foo", "foo ", "$HOME", "foo\nbar", "☃", &over,
            ] {
                assert!(
                    parse("monitor", &[flag, value]).is_err(),
                    "{flag} {value:?}"
                );
            }
        }
        assert!(parse("monitor", &["--herdr-workspace", "foo bar"]).is_err());
        assert!(parse("monitor", &["--forward-agent"]).is_err());
        assert!(parse("monitor", &["--no-forward-agent"]).is_err());
        Ok(())
    }

    #[test]
    fn managed_ssh_config_modes_enforce_conflicts() -> anyhow::Result<()> {
        let parse = |extra: &[&str]| {
            new().try_get_matches_from(
                ["sshpod", "ssh-config", "demo"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            )
        };
        parse(&["--remove", "--file", "relative", "--provider", "provider"])?;
        for conflicts in [
            &["--stdout", "--file", "hosts"][..],
            &["--remove", "--stdout"],
            &["--remove", "--check"],
            &["--remove", "--authorize-agent"],
            &["--remove", "--authorize-key", "key.pub"],
            &["--remove", "--port", "22"],
            &["--remove", "--stdio"],
            &["--remove", "--sshpod-agent"],
            &["--remove", "--sshd-config", "/etc/ssh/sshd_config"],
            &["--remove", "--user", "developer"],
            &["--remove", "--forward-agent"],
        ] {
            let error = parse(conflicts)
                .err()
                .context("accepted conflicting flags")?;
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{conflicts:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn companion_transport_is_opt_in_and_conflicts_with_other_transports() -> anyhow::Result<()> {
        for subcommand in ["ssh-config", "ssh-proxy"] {
            let parse = |extra: &[&str]| {
                new().try_get_matches_from(
                    ["sshpod", subcommand, "demo"]
                        .into_iter()
                        .chain(extra.iter().copied()),
                )
            };
            let default = parse(&[])?;
            assert!(
                !default
                    .subcommand_matches(subcommand)
                    .context("missing command")?
                    .get_flag("sshpod-agent")
            );
            parse(&["--sshpod-agent", "--check"])?;
            for flags in [
                &["--stdio"][..],
                &["--port", "22"],
                &["--sshd-config", "/etc/ssh/sshd_config"],
            ] {
                for args in [
                    [&["--sshpod-agent"], flags].concat(),
                    [flags, &["--sshpod-agent"]].concat(),
                ] {
                    let error = parse(&args)
                        .err()
                        .context("accepted conflicting transport flags")?;
                    assert_eq!(
                        error.kind(),
                        clap::error::ErrorKind::ArgumentConflict,
                        "{args:?}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn only_ssh_config_accepts_authorization_flags() -> anyhow::Result<()> {
        for flags in [
            &["--authorize-agent"][..],
            &["--authorize-key", "one.pub", "--authorize-key", "two.pub"],
        ] {
            let parse = |subcommand| {
                new().try_get_matches_from(
                    ["sshpod", subcommand, "demo"]
                        .into_iter()
                        .chain(flags.iter().copied()),
                )
            };
            parse("ssh-config")?;
            assert!(parse("ssh-proxy").is_err());
        }
        Ok(())
    }

    #[test]
    fn openssh_stdio_requires_an_absolute_config_path_and_conflicts_with_port() -> anyhow::Result<()>
    {
        use clap::error::ErrorKind;

        for sub in ["ssh-config", "ssh-proxy"] {
            let parse = |extra: &[&str]| {
                new().try_get_matches_from(
                    ["sshpod", sub, "demo"]
                        .into_iter()
                        .chain(extra.iter().copied()),
                )
            };
            let default = parse(&[])?;
            let (_, default) = default
                .subcommand()
                .ok_or_else(|| anyhow::anyhow!("missing subcommand"))?;
            assert_eq!(default.get_one::<u16>("port"), None);
            assert!(parse(&["--sshd-config", "/etc/ssh/custom"]).is_ok());
            assert!(parse(&["--stdio"]).is_ok());
            assert!(parse(&["--stdio", "--sshd-config", "/etc/ssh/custom", "--check"]).is_ok());
            assert!(parse(&["--stdio", "--sshd-config", &format!("/{}", "é".repeat(511))]).is_ok());
            for (args, kind) in [
                (
                    &["--stdio", "--port", "22"][..],
                    ErrorKind::ArgumentConflict,
                ),
                (
                    &["--sshd-config", "/etc/ssh/custom", "--port", "22"][..],
                    ErrorKind::ArgumentConflict,
                ),
            ] {
                assert_eq!(
                    parse(args).err().as_ref().map(clap::Error::kind),
                    Some(kind)
                );
            }
            let oversized = format!("/{}", "é".repeat(512));
            for path in [
                "",
                "relative",
                "/a\nb",
                "/a\0b",
                "/a\tb",
                "/a\u{85}b",
                &oversized,
            ] {
                assert_eq!(
                    parse(&["--stdio", "--sshd-config", path])
                        .err()
                        .as_ref()
                        .map(clap::Error::kind),
                    Some(ErrorKind::ValueValidation)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn help_uses_reference_palette() {
        let help = new().render_help().ansi().to_string();
        for style in [
            super::styles().get_header(),
            super::styles().get_usage(),
            super::styles().get_literal(),
        ] {
            assert!(help.contains(&style.render().to_string()));
        }
    }

    #[test]
    fn parses_doctor() -> anyhow::Result<()> {
        let matches = new().try_get_matches_from(["sshpod", "doctor"])?;
        assert_eq!(matches.subcommand_name(), Some("doctor"));
        Ok(())
    }

    #[test]
    fn parses_workspace_and_provider_commands() -> anyhow::Result<()> {
        let up = new().try_get_matches_from([
            "sshpod",
            "up",
            "demo",
            "--provider",
            "sandbox",
            "--config",
            ".devcontainer/rust/devcontainer.json",
        ])?;
        assert_eq!(up.subcommand_name(), Some("up"));
        assert!(
            new()
                .try_get_matches_from(["sshpod", "down", "demo", "--config", ".devcontainer.json"])
                .is_err()
        );
        let provider = new().try_get_matches_from([
            "sshpod",
            "provider",
            "add",
            "sandbox",
            "--type",
            "ssh",
            "--host",
            "sandbox",
            "--podman",
            "/usr/bin/podman",
            "--ssh-arg=-A",
        ])?;
        assert_eq!(provider.subcommand_name(), Some("provider"));
        Ok(())
    }

    #[test]
    fn recover_is_a_session_flag_that_cannot_start_the_target() -> anyhow::Result<()> {
        for arguments in [
            ["sshpod", "exec", "demo", "--recover", "--", "true"].as_slice(),
            &["sshpod", "ssh", "demo", "--recover"],
        ] {
            let matches = new().try_get_matches_from(arguments)?;
            let (_, command) = matches.subcommand().context("missing subcommand")?;
            assert!(command.get_flag("recover"), "{arguments:?}");
        }
        let error = new()
            .try_get_matches_from(["sshpod", "ssh", "demo", "--recover", "--start"])
            .err()
            .context("--recover --start must be rejected")?;
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        for command in ["up", "down", "rebuild", "ssh-config", "forward", "status"] {
            let error = new()
                .try_get_matches_from(["sshpod", command, "demo", "--recover"])
                .err()
                .context("only sessions accept --recover")?;
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
        Ok(())
    }

    #[test]
    fn agent_flags_conflict_and_never_reach_commands_without_agent_sessions() -> anyhow::Result<()>
    {
        use clap::error::ErrorKind;
        for command in ["up", "rebuild", "ssh", "exec", "pull"] {
            let mut arguments = vec![
                "sshpod",
                command,
                "demo",
                "--forward-agent",
                "--no-forward-agent",
            ];
            if command == "exec" {
                arguments.extend(["--", "true"]);
            }
            let error = new()
                .try_get_matches_from(arguments)
                .err()
                .context("accepted both agent flags")?;
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{command}");
        }
        // ssh-config keeps its own --forward-agent for the generated entry.
        for (command, flag) in [
            ("ssh-proxy", "--forward-agent"),
            ("ssh-proxy", "--no-forward-agent"),
            ("forward", "--forward-agent"),
            ("forward", "--no-forward-agent"),
            ("down", "--forward-agent"),
            ("delete", "--no-forward-agent"),
        ] {
            let error = new()
                .try_get_matches_from(["sshpod", command, "demo", flag])
                .err()
                .context("accepted an agent flag")?;
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{command} {flag}");
        }
        new().try_get_matches_from(["sshpod", "ssh-config", "demo", "--forward-agent"])?;
        Ok(())
    }

    #[test]
    fn rejects_unknown_commands_and_allows_root_list() {
        assert!(new().try_get_matches_from(["sshpod", "create"]).is_err());
        assert!(
            new()
                .try_get_matches_from(["sshpod", "sync", "demo"])
                .is_err()
        );
        assert!(new().try_get_matches_from(["sshpod"]).is_ok());
    }
}
