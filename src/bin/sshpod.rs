use anyhow::Result;
use sshpod::cli;

fn main() -> Result<()> {
    let action = cli::start()?;

    match action {
        cli::actions::Action::List => cli::actions::list::execute(),
        cli::actions::Action::Json(inspection) => cli::actions::json::execute(&inspection),
        cli::actions::Action::Up {
            workspace,
            provider,
            devcontainer,
            repo,
            git_ref,
        } => cli::actions::up::execute_with_ref(
            &workspace,
            provider.as_deref(),
            devcontainer.as_deref(),
            repo.as_deref(),
            git_ref.as_deref(),
        ),
        cli::actions::Action::Delete {
            workspace,
            provider,
        } => cli::actions::delete::execute(&workspace, provider.as_deref()),
        cli::actions::Action::Rebuild {
            workspace,
            provider,
        } => cli::actions::rebuild::execute(&workspace, provider.as_deref()),
        cli::actions::Action::Down {
            workspace,
            provider,
        } => cli::actions::down::execute(&workspace, provider.as_deref()),
        cli::actions::Action::Exec {
            workspace,
            provider,
            command,
        } => cli::actions::session::execute(&workspace, provider.as_deref(), &command),
        cli::actions::Action::Shell {
            workspace,
            provider,
        } => cli::actions::session::shell(&workspace, provider.as_deref()),
        cli::actions::Action::SshConfig {
            workspace,
            provider,
            port,
            user,
            forward_agent,
        } => cli::actions::ssh_config::execute_with_agent(
            &workspace,
            provider.as_deref(),
            port,
            user.as_deref(),
            forward_agent,
        ),
        cli::actions::Action::SshProxy {
            workspace,
            provider,
            port,
        } => cli::actions::ssh_config::proxy(&workspace, provider.as_deref(), port),
        cli::actions::Action::Status {
            workspace,
            provider,
        } => cli::actions::status::execute(&workspace, provider.as_deref()),
        cli::actions::Action::Customizations {
            workspace,
            provider,
            tool,
        } => {
            cli::actions::customizations::execute(&workspace, provider.as_deref(), tool.as_deref())
        }
        cli::actions::Action::Forward {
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
        cli::actions::Action::ProviderList => cli::actions::provider::list(),
        cli::actions::Action::ProviderAdd {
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
        cli::actions::Action::ProviderDelete { name } => cli::actions::provider::delete(&name),
        cli::actions::Action::Doctor => cli::actions::doctor::execute(),
    }
}
