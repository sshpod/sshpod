use anyhow::{Context, Result};
use serde_json::Value;

use crate::{
    devcontainer::{LifecycleCommand, LifecycleCommandValue, NormalizedDevContainer, Variables},
    provider::Executor,
};

use super::environment::substituted_workspace_folder;

/// Resolve project-level settings before validating runtime options or executing
/// hooks. Creation inputs and remoteEnv use their own phase-specific resolvers.
pub(super) fn resolve_project_fields(
    config: &mut NormalizedDevContainer,
    executor: &Executor,
    source: &str,
    workspace: &str,
) -> Result<()> {
    let folder = substituted_workspace_folder(executor, config, source, workspace)?;
    let vars = Variables {
        source,
        folder: &folder,
        workspace,
        provider: executor.provider_name(),
    };
    let resolve = |s: &str| vars.substitute(s, |key| executor.environment(key), None);
    for field in config
        .runtime
        .run_args
        .iter_mut()
        .chain(&mut config.environment.container_user)
        .chain(&mut config.environment.remote_user)
        .chain(&mut config.metadata.name)
    {
        *field = resolve(field)?;
    }
    for config in config.metadata.customizations.values_mut() {
        resolve_json(config, &resolve)?;
    }
    for feature in &mut config.features.declarations {
        resolve_json(&mut feature.options, &resolve)?;
    }
    for attrs in config
        .ports
        .attributes
        .values_mut()
        .chain(config.ports.other_attributes.iter_mut())
    {
        if let Some(label) = &mut attrs.label {
            *label = resolve(label)?;
        }
    }
    let shell = |s: &mut String| -> Result<()> {
        *s = vars.shell(s, |key| executor.environment(key))?;
        Ok(())
    };
    let resolve_arguments = |args: &mut Vec<String>| -> Result<()> {
        for word in args {
            *word = resolve(word)?;
        }
        Ok(())
    };
    let hooks = &mut config.lifecycle;
    for hook in [
        &mut hooks.initialize,
        &mut hooks.on_create,
        &mut hooks.update_content,
        &mut hooks.post_create,
        &mut hooks.post_start,
        &mut hooks.post_attach,
    ]
    .into_iter()
    .flatten()
    {
        match hook {
            LifecycleCommand::Shell(s) => shell(s)?,
            LifecycleCommand::Exec(args) => resolve_arguments(args)?,
            LifecycleCommand::Parallel(commands) => {
                for cmd in commands.values_mut() {
                    match cmd {
                        LifecycleCommandValue::Shell(s) => shell(s)?,
                        LifecycleCommandValue::Exec(args) => resolve_arguments(args)?,
                    }
                }
            }
        }
    }
    Ok(())
}

fn resolve_json(value: &mut Value, resolve: &impl Fn(&str) -> Result<String>) -> Result<()> {
    match value {
        Value::String(s) => *s = resolve(s)?,
        Value::Object(map) => {
            for child in map.values_mut() {
                resolve_json(child, resolve)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                resolve_json(child, resolve)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn customizations(
    store: &crate::config::Store,
    workspace: &str,
    provider: Option<&str>,
    tool: Option<&str>,
) -> Result<Value> {
    crate::provider::validate_name(workspace, "workspace")?;
    let target = super::resolve_configured_target(&store.load()?, workspace, provider)?;
    let executor = Executor::new(&target.provider_name, &target.provider);
    let source = super::checkout_path(&executor, workspace, &target)?;
    let project = super::load_project(
        &executor,
        &source,
        None,
        target.devcontainer.as_deref(),
        workspace,
    )?;
    let values = &project.config().metadata.customizations;
    if let Some(name) = tool {
        return values
            .get(name)
            .cloned()
            .with_context(|| format!("no project customizations configured for tool {name:?}"));
    }
    Ok(serde_json::to_value(values)?)
}
