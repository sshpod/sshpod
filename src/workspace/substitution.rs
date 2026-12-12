use std::fmt;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{
    devcontainer::{
        ContainerSource, LifecycleCommand, LifecycleCommandValue, LifecycleConfig, Mount,
        NormalizedDevContainer, Variables,
    },
    provider::{Executor, VariableError},
};

use super::{environment::substituted_workspace_folder, project::RuntimeState};

/// The property a configuration text came from, such as `runArgs[1]` or
/// `containerEnv.FOO`. It lets an error say where a provider variable was
/// referenced without showing its value. Customizations and Feature options
/// are named by their top-level entry.
#[derive(Clone, Copy, Debug)]
pub(super) enum Reference<'a> {
    Property(&'static str),
    Entry(&'static str, &'a str),
    Element(&'static str, usize),
    EntryElement(&'static str, &'a str, usize),
}

impl fmt::Display for Reference<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Property(path) => out.write_str(path),
            Self::Entry(path, key) => write!(out, "{path}.{}", key.escape_debug()),
            Self::Element(path, index) => write!(out, "{path}[{index}]"),
            Self::EntryElement(path, key, index) => {
                write!(out, "{path}.{}[{index}]", key.escape_debug())
            }
        }
    }
}

/// The provider variables an operation on this project reads, in reading
/// order with repeats, each with the property that references it. It visits
/// exactly the texts the resolvers substitute: the workspace folder and
/// mounts, `containerEnv`, non-null `remoteEnv`, the image or build, users,
/// name, customizations, Feature options, port labels, lifecycle commands, and
/// pending `runArgs` values. Inert and unknown properties are never read, so
/// they cannot request provider secrets.
pub(super) fn provider_variables<'a>(
    config: &'a NormalizedDevContainer,
    runtime: &'a RuntimeState,
) -> Vec<(&'a str, Reference<'a>)> {
    use Reference::{Element, Entry, Property};

    let environment = &config.environment;
    let workspace = &config.workspace;
    let mut texts = Vec::new();
    texts.extend(
        workspace
            .folder
            .as_deref()
            .map(|text| (Property("workspaceFolder"), text)),
    );
    texts.extend(
        workspace
            .mount
            .as_deref()
            .map(|text| (Property("workspaceMount"), text)),
    );
    for (index, mount) in workspace.mounts.iter().enumerate() {
        let at = Element("mounts", index);
        match mount {
            Mount::String(value) => texts.push((at, value.as_str())),
            Mount::Object { source, target, .. } => {
                texts.push((at, target));
                texts.extend(source.as_deref().map(|text| (at, text)));
            }
        }
    }
    for (name, value) in &environment.container {
        texts.push((Entry("containerEnv", name), value));
    }
    for (name, value) in &environment.remote {
        texts.extend(
            value
                .as_deref()
                .map(|text| (Entry("remoteEnv", name), text)),
        );
    }
    source_texts(&config.source, &mut texts);
    for (path, text) in [
        ("containerUser", &environment.container_user),
        ("remoteUser", &environment.remote_user),
        ("name", &config.metadata.name),
    ] {
        texts.extend(text.as_deref().map(|text| (Property(path), text)));
    }
    for (tool, value) in &config.metadata.customizations {
        json_texts(value, Entry("customizations", tool), &mut texts);
    }
    for feature in &config.features.declarations {
        json_texts(
            &feature.options,
            Entry("features", &feature.reference),
            &mut texts,
        );
    }
    for (port, attrs) in &config.ports.attributes {
        texts.extend(
            attrs
                .label
                .as_deref()
                .map(|text| (Entry("portsAttributes", port), text)),
        );
    }
    if let Some(attrs) = &config.ports.other_attributes {
        texts.extend(
            attrs
                .label
                .as_deref()
                .map(|text| (Property("otherPortsAttributes"), text)),
        );
    }
    lifecycle_texts(&config.lifecycle, &mut texts);
    if let RuntimeState::Pending(template) = runtime {
        texts.extend(
            template
                .pending_values()
                .map(|(index, text)| (Element("runArgs", index), text)),
        );
    }
    let mut names = Vec::new();
    for (reference, text) in texts {
        Variables::provider_variables(text, |name| names.push((name, reference)));
    }
    names
}

type Texts<'a> = Vec<(Reference<'a>, &'a str)>;

fn source_texts<'a>(source: &'a ContainerSource, texts: &mut Texts<'a>) {
    use Reference::{Element, Entry, Property};

    match source {
        ContainerSource::Image(reference) => texts.push((Property("image"), reference)),
        ContainerSource::Build(build) => {
            texts.push((Property("build.dockerfile"), &build.dockerfile));
            texts.push((Property("build.context"), &build.context));
            for (name, value) in &build.args {
                texts.push((Entry("build.args", name), value));
            }
            texts.extend(
                build
                    .target
                    .as_deref()
                    .map(|text| (Property("build.target"), text)),
            );
            for (index, value) in build.cache_from.iter().enumerate() {
                texts.push((Element("build.cacheFrom", index), value));
            }
            for (index, value) in build.options.iter().enumerate() {
                texts.push((Element("build.options", index), value));
            }
        }
        ContainerSource::Compose(_) | ContainerSource::Unspecified => {}
    }
}

fn lifecycle_texts<'a>(hooks: &'a LifecycleConfig, texts: &mut Texts<'a>) {
    use Reference::{Element, Entry, EntryElement, Property};

    for (path, hook) in [
        ("initializeCommand", &hooks.initialize),
        ("onCreateCommand", &hooks.on_create),
        ("updateContentCommand", &hooks.update_content),
        ("postCreateCommand", &hooks.post_create),
        ("postStartCommand", &hooks.post_start),
        ("postAttachCommand", &hooks.post_attach),
    ] {
        match hook {
            None => {}
            Some(LifecycleCommand::Shell(text)) => texts.push((Property(path), text)),
            Some(LifecycleCommand::Exec(args)) => {
                for (index, arg) in args.iter().enumerate() {
                    texts.push((Element(path, index), arg));
                }
            }
            Some(LifecycleCommand::Parallel(commands)) => {
                for (name, command) in commands {
                    match command {
                        LifecycleCommandValue::Shell(text) => {
                            texts.push((Entry(path, name), text));
                        }
                        LifecycleCommandValue::Exec(args) => {
                            for (index, arg) in args.iter().enumerate() {
                                texts.push((EntryElement(path, name, index), arg));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn json_texts<'a>(value: &'a Value, reference: Reference<'a>, texts: &mut Texts<'a>) {
    match value {
        Value::String(text) => texts.push((reference, text)),
        Value::Object(map) => {
            for child in map.values() {
                json_texts(child, reference, texts);
            }
        }
        Value::Array(items) => {
            for child in items {
                json_texts(child, reference, texts);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Name the first property that references a variable the provider read
/// rejected, such as one that is not UTF-8 or over its limit. Only the
/// property path is added, never the value.
pub(super) fn with_reference(
    error: anyhow::Error,
    variables: &[(&str, Reference<'_>)],
) -> anyhow::Error {
    let reference = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<VariableError>())
        .and_then(|invalid| {
            variables
                .iter()
                .find(|(name, _)| *name == invalid.name())
                .map(|(_, reference)| *reference)
        });
    match reference {
        Some(reference) => error.context(format!(
            "could not resolve a provider variable referenced by {reference}"
        )),
        None => error,
    }
}

/// Resolve project-level settings before validating runtime options or executing
/// hooks. Creation inputs and remoteEnv use their own phase-specific resolvers.
pub(super) fn resolve_project_fields(
    config: &mut NormalizedDevContainer,
    runtime: &mut RuntimeState,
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
    runtime.resolve_with(resolve)?;
    for field in config
        .environment
        .container_user
        .iter_mut()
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
    let project = super::load_target_project(&executor, workspace, &target)?;
    let values = &project.config().metadata.customizations;
    if let Some(name) = tool {
        return values
            .get(name)
            .cloned()
            .with_context(|| format!("no project customizations configured for tool {name:?}"));
    }
    Ok(serde_json::to_value(values)?)
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::{Reference, VariableError, with_reference};

    #[test]
    fn a_rejected_variable_names_its_first_reference_through_contexts() {
        let variables = [
            ("OTHER", Reference::Property("name")),
            ("NS", Reference::Element("runArgs", 1)),
            ("NS", Reference::Entry("containerEnv", "VALUE")),
        ];
        let error = Err::<(), _>(VariableError::not_utf8("NS"))
            .context("cannot read variables on provider \"remote\"")
            .context("loading the project")
            .err();
        let text = error
            .map(|error| format!("{:#}", with_reference(error, &variables)))
            .unwrap_or_default();
        assert!(
            text.starts_with("could not resolve a provider variable referenced by runArgs[1]: "),
            "{text}"
        );
        assert!(!text.contains("containerEnv"), "{text}");
        assert!(
            text.ends_with("provider variable \"NS\" is not valid UTF-8"),
            "{text}"
        );

        let unrelated = with_reference(anyhow::anyhow!("other failure"), &variables);
        assert_eq!(format!("{unrelated:#}"), "other failure");
    }
}
