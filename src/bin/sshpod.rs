use anyhow::Result;
use sshpod::cli::{self, actions::Action};

fn main() -> Result<()> {
    let action = cli::start()?;

    match action {
        Action::Up {
            workspace,
            provider,
            devcontainer,
            repo,
            git_ref,
            subdir,
            allow,
        } => cli::actions::up::execute_with_subdir(
            &workspace,
            provider.as_deref(),
            devcontainer.as_deref(),
            repo.as_deref(),
            git_ref.as_deref(),
            subdir.as_deref(),
            &allow,
        ),
        Action::Delete {
            workspace,
            provider,
        } => cli::actions::delete::execute(&workspace, provider.as_deref()),
        Action::Pull {
            workspace,
            provider,
        } => cli::actions::pull::execute(&workspace, provider.as_deref()),
        Action::Rebuild {
            workspace,
            provider,
            allow,
        } => cli::actions::rebuild::execute_with_allow(&workspace, provider.as_deref(), &allow),
        Action::Down {
            workspace,
            provider,
        } => cli::actions::down::execute(&workspace, provider.as_deref()),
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
        } => cli::actions::ssh_config::execute_checked(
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
        } => cli::actions::ssh_config::proxy_checked(&workspace, provider.as_deref(), port, check),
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
        action => inspection_action(action),
    }
}

fn inspection_action(action: Action) -> Result<()> {
    match action {
        Action::List => cli::actions::list::execute(),
        Action::Json(inspection) => cli::actions::json::execute(&inspection),
        Action::Status {
            workspace,
            provider,
        } => cli::actions::status::execute(&workspace, provider.as_deref()),
        Action::Customizations {
            workspace,
            provider,
            tool,
        } => {
            cli::actions::customizations::execute(&workspace, provider.as_deref(), tool.as_deref())
        }
        action => provider_action(action),
    }
}

fn provider_action(action: Action) -> Result<()> {
    match action {
        Action::ProviderList => cli::actions::provider::list(),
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
        _ => anyhow::bail!("expected a provider action"),
    }
}
