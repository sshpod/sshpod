use std::sync::atomic::AtomicBool;

use anyhow::Result;
use sshpod::cli::{
    self,
    actions::{Action, ssh_config},
    dispatch::Invocation,
};

fn main() -> Result<()> {
    let invocation = cli::start_invocation()?;
    let cancelled = cli::enable_probe_signals();
    match invocation {
        Invocation::Action(action) => run_action(action, cancelled),
        ssh_config @ (Invocation::SshConfigStdio { .. }
        | Invocation::SshConfigAuthorize { .. }
        | Invocation::SshConfigWrite { .. }
        | Invocation::SshConfigRefresh { .. }
        | Invocation::SshConfigVerify { .. }
        | Invocation::SshConfigRemove { .. }) => run_ssh_config(ssh_config),
        Invocation::SshProxyStdio {
            workspace,
            provider,
            sshd_config,
            check,
        } => ssh_config::proxy_stdio_checked(
            &workspace,
            provider.as_deref(),
            sshd_config.as_deref(),
            check,
        ),
        Invocation::SshProxyVerify {
            workspace,
            provider,
            port,
            sshd_config,
        } => ssh_config::proxy_verify(
            &workspace,
            provider.as_deref(),
            port,
            sshd_config.as_deref(),
        ),
        companion @ (Invocation::SshConfigAgent { .. }
        | Invocation::SshProxyAgent { .. }
        | Invocation::StatusHealth { .. }
        | Invocation::Monitor { .. }) => run_companion(companion),
        Invocation::PullWithAgent {
            workspace,
            provider,
            forward_agent,
            git_ref,
            allow,
        } => cli::actions::pull::execute_with_allow(
            &workspace,
            provider.as_deref(),
            forward_agent,
            git_ref.as_deref(),
            &allow,
        ),
    }
}

fn run_ssh_config(invocation: Invocation) -> Result<()> {
    match invocation {
        Invocation::SshConfigStdio {
            workspace,
            provider,
            sshd_config,
            user,
            forward_agent,
            check,
        } => ssh_config::execute_stdio_checked(
            &workspace,
            provider.as_deref(),
            sshd_config.as_deref(),
            user.as_deref(),
            forward_agent,
            check,
        ),
        Invocation::SshConfigAuthorize {
            workspace,
            provider,
            port,
            sshd_config,
            user,
            forward_agent,
            check,
            authorize_agent,
            authorize_keys,
        } => ssh_config::execute_authorized(
            &workspace,
            provider.as_deref(),
            &ssh_config::AuthorizationOptions {
                port,
                sshd_config: sshd_config.as_deref(),
                user: user.as_deref(),
                forward_agent,
                check,
                agent: authorize_agent,
                files: &authorize_keys,
            },
        ),
        Invocation::SshConfigWrite {
            workspace,
            provider,
            file,
            port,
            sshd_config,
            user,
            forward_agent,
            stdio,
            companion,
            check,
            authorize_agent,
            authorize_keys,
        } => ssh_config::execute_managed_update(
            &workspace,
            provider.as_deref(),
            &ssh_config::AuthorizationOptions {
                port,
                sshd_config: sshd_config.as_deref(),
                user: user.as_deref(),
                forward_agent: forward_agent.unwrap_or(false),
                check,
                agent: authorize_agent,
                files: &authorize_keys,
            },
            file.as_deref(),
            stdio,
            companion,
            forward_agent,
        ),
        Invocation::SshConfigRefresh { file } => ssh_config::refresh_managed(file.as_deref()),
        Invocation::SshConfigVerify {
            workspace,
            provider,
            file,
        } => ssh_config::verify_managed(&workspace, provider.as_deref(), file.as_deref()),
        Invocation::SshConfigRemove {
            workspace,
            provider,
            file,
        } => ssh_config::remove_managed(&workspace, provider.as_deref(), file.as_deref()),
        _ => anyhow::bail!("expected an ssh-config invocation"),
    }
}

fn run_companion(invocation: Invocation) -> Result<()> {
    match invocation {
        Invocation::StatusHealth {
            workspace,
            provider,
            secrets,
            json,
        } => cli::actions::status::execute_with_health(
            &workspace,
            provider.as_deref(),
            secrets,
            json,
        ),
        Invocation::Monitor {
            workspace,
            provider,
            options,
        } => cli::actions::monitor::execute(&workspace, provider.as_deref(), &options),
        Invocation::SshConfigAgent {
            workspace,
            provider,
            stdout,
            file,
            user,
            forward_agent,
            check,
            authorize_agent,
            authorize_keys,
        } => ssh_config::execute_companion(
            &workspace,
            provider.as_deref(),
            &ssh_config::AuthorizationOptions {
                port: None,
                sshd_config: None,
                user: user.as_deref(),
                forward_agent,
                check,
                agent: authorize_agent,
                files: &authorize_keys,
            },
            if stdout {
                ssh_config::EntryDestination::Stdout
            } else {
                ssh_config::EntryDestination::Managed(file.as_deref())
            },
        ),
        Invocation::SshProxyAgent {
            workspace,
            provider,
            check,
        } => ssh_config::proxy_companion_checked(&workspace, provider.as_deref(), check),
        _ => anyhow::bail!("expected an sshpod-agent invocation"),
    }
}

fn run_action(action: Action, cancelled: &AtomicBool) -> Result<()> {
    match action {
        Action::Up {
            workspace,
            provider,
            devcontainer,
            repo,
            git_ref,
            subdir,
            forward_agent,
            allow,
        } => cli::actions::up::execute_with_options(
            &workspace,
            provider.as_deref(),
            &cli::actions::up::UpOptions {
                devcontainer: devcontainer.as_deref(),
                repo: repo.as_deref(),
                git_ref: git_ref.as_deref(),
                subdir: subdir.as_deref(),
                allow: &allow,
                forward_agent,
            },
        ),
        Action::Pull {
            workspace,
            provider,
        } => cli::actions::pull::execute(&workspace, provider.as_deref()),
        Action::Rebuild {
            forward_agent,
            workspace,
            provider,
            allow,
        } => cli::actions::rebuild::execute_with_options(
            &workspace,
            provider.as_deref(),
            &allow,
            forward_agent,
        ),
        Action::Exec {
            workspace,
            provider,
            command,
            environment,
            entry,
        } => cli::actions::session::enter(
            &workspace,
            provider.as_deref(),
            Some(&command),
            &environment,
            entry,
        ),
        Action::Shell {
            workspace,
            provider,
            environment,
            entry,
        } => {
            cli::actions::session::enter(&workspace, provider.as_deref(), None, &environment, entry)
        }
        Action::SshConfig {
            workspace,
            provider,
            port,
            user,
            forward_agent,
            check,
        } => ssh_config::execute_checked(
            &workspace,
            provider.as_deref(),
            port,
            user.as_deref(),
            forward_agent,
            check,
        ),
        Action::SshProxy {
            workspace,
            provider,
            port,
            check,
        } => ssh_config::proxy_checked(&workspace, provider.as_deref(), port, check),
        Action::Forward {
            workspace,
            provider,
            mapping,
            close_wait,
        } => cli::actions::forward::execute(
            &workspace,
            provider.as_deref(),
            mapping.as_deref(),
            close_wait,
        ),
        action => inspection_action(action, cancelled),
    }
}

fn inspection_action(action: Action, cancelled: &AtomicBool) -> Result<()> {
    match action {
        Action::List => cli::actions::list::execute(),
        Action::Json(inspection) => cli::actions::json::execute(&inspection),
        Action::SecretMapping {
            workspace,
            provider,
            operation,
        } => operation.execute(&workspace, provider.as_deref()),
        Action::Secret {
            workspace,
            provider,
            to,
            operation,
        } => cli::actions::secret::execute_with_transfer_hook(
            &workspace,
            provider.as_deref(),
            &to,
            &operation,
            cancelled,
            cli::handoff,
        ),
        Action::Status {
            secrets,
            workspace,
            provider,
        } => cli::actions::status::execute_with_secrets(&workspace, provider.as_deref(), secrets),
        Action::Customizations {
            workspace,
            provider,
            tool,
        } => {
            cli::actions::customizations::execute(&workspace, provider.as_deref(), tool.as_deref())
        }
        action => auxiliary_action(action),
    }
}

fn auxiliary_action(action: Action) -> Result<()> {
    match action {
        Action::AgentLifetime(parent) => {
            cli::actions::session::hold_session(parent);
            Ok(())
        }
        Action::AgentRelay(path, private) => cli::actions::session::relay(&path, private),
        Action::Delete {
            purge,
            force,
            workspace,
            provider,
        } => {
            if purge {
                cli::actions::delete::purge(&workspace, provider.as_deref(), force)
            } else {
                cli::actions::delete::execute(&workspace, provider.as_deref())
            }
        }
        Action::Down {
            workspace,
            provider,
        } => cli::actions::down::execute(&workspace, provider.as_deref()),
        Action::ProviderList => cli::actions::provider::list(),
        Action::ProviderShow { name, json, check } => {
            cli::actions::provider::show(&name, json, check)
        }
        Action::ProviderAdd {
            name,
            provider_type,
            host,
            podman,
            ssh_args,
        } => cli::actions::provider::add(
            &name,
            &provider_type,
            host.as_deref(),
            podman.as_deref(),
            &ssh_args,
        ),
        Action::ProviderDelete { name } => cli::actions::provider::delete(&name),
        Action::Doctor => cli::actions::doctor::execute(),
        Action::ProviderDoctor { provider, json } => {
            cli::actions::provider_doctor::execute(&provider, json)
        }
        Action::Check { config, provider } => {
            cli::actions::check::execute_with_provider(config.as_deref(), provider.as_deref())
        }
        Action::Logs {
            workspace,
            provider,
        } => cli::actions::logs::execute(&workspace, provider.as_deref()),
        _ => anyhow::bail!("expected an auxiliary action"),
    }
}
