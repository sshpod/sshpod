//! Turn a validated Dev Container document into typed inputs for planning.
//! Apply provider-independent defaults here and leave variable resolution to
//! workspace orchestration.

use std::collections::BTreeSet;

use super::{
    error::{Diagnostic, json_pointer_escape},
    model::{
        BuildConfig, ComposeConfig, ContainerSource, EnvironmentConfig, Feature, FeaturesConfig,
        LifecycleConfig, MetadataConfig, NormalizedDevContainer, ParsedDevContainer, PortsConfig,
        RuntimeConfig, ShutdownAction, UserEnvProbe, WaitFor, WorkspaceConfig,
    },
    mount::{Mount, RawMount},
    port::normalize_forward_port,
    validation::SourceKind,
};

/// Merge creation options once before planning. Mutating runtime properties
/// after runtime normalization bypasses conflict detection; callers must
/// normalize again after changing them.
pub(crate) fn normalize_runtime(
    config: &NormalizedDevContainer,
) -> Result<super::RuntimeOptionsTemplate, Vec<super::error::RuntimeOptionError>> {
    let mut forbidden = Vec::new();
    if config.runtime.privileged {
        forbidden.push(super::error::RuntimeOptionError::property(
            "/privileged".into(),
            "true",
            super::error::RuntimeErrorKind::Forbidden("privileged"),
        ));
    }
    // Compose has no runArgs execution path. Workspace compatibility reports
    // the blanket rejection without interpreting or resolving these elements.
    let runtime = if matches!(config.source, ContainerSource::Compose(_)) {
        for (index, capability) in config.runtime.cap_add.iter().enumerate() {
            if let Some(setting) = super::capability::forbidden_capability(capability) {
                forbidden.push(super::error::RuntimeOptionError::property(
                    format!("/capAdd/{index}"),
                    capability,
                    super::error::RuntimeErrorKind::Forbidden(setting),
                ));
            }
        }
        Ok(super::RuntimeOptionsTemplate::default())
    } else {
        let property_init = (config.runtime.init || config.explicitly_set.contains("init"))
            .then_some(config.runtime.init);
        let template = super::RuntimeOptionsTemplate::parse(
            &config.runtime.run_args,
            property_init,
            &config.runtime.security_opt,
            &config.runtime.cap_add,
        );
        match (template, super::app_port::normalize(&config.ports.app)) {
            (Ok(template), Ok(ports)) => Ok(template.with_published_ports(ports)),
            (Ok(_), Err(errors)) | (Err(errors), Ok(_)) => Err(errors),
            (Err(mut errors), Err(ports)) => {
                errors.extend(ports);
                Err(errors)
            }
        }
    };
    if let Ok(template) = &runtime
        && template.network_mode().is_some()
    {
        for (conflict, path) in [
            (!config.ports.forward.is_empty(), "/forwardPorts"),
            (!template.published_ports().is_empty(), "/appPort"),
        ] {
            if conflict {
                forbidden.push(super::error::RuntimeOptionError::whole_property(
                    path.into(),
                    super::error::RuntimeErrorKind::NetworkPorts,
                ));
            }
        }
    }
    match runtime {
        Ok(template) if forbidden.is_empty() => Ok(template),
        Ok(_) => Err(forbidden),
        Err(errors) => {
            forbidden.extend(errors);
            Err(forbidden)
        }
    }
}

pub(super) fn normalize(
    parsed: ParsedDevContainer,
    source_kind: SourceKind,
) -> NormalizedDevContainer {
    let document = &parsed.document;
    let diagnostics = normalization_diagnostics(document);
    let explicitly_set = explicit_properties(document);
    let document = parsed.document;
    let source = normalize_source(&document, source_kind);
    let is_compose = matches!(source, ContainerSource::Compose(_));
    let has_source = !matches!(source, ContainerSource::Unspecified);

    let mounts = document
        .mounts
        .into_iter()
        .filter_map(normalize_mount)
        .collect();
    let forward = document
        .forward_ports
        .iter()
        .filter_map(|port| normalize_forward_port(port).ok())
        .collect();
    let app = document.app_port.unwrap_or_default();
    let features = document
        .features
        .into_iter()
        .map(|(reference, options)| Feature { reference, options })
        .collect();

    NormalizedDevContainer {
        origin: parsed.origin,
        source,
        runtime: RuntimeConfig {
            run_args: document.run_args.unwrap_or_default(),
            override_command: document
                .override_command
                .or_else(|| has_source.then_some(!is_compose)),
            shutdown_action: document.shutdown_action.or_else(|| {
                has_source.then_some(if is_compose {
                    ShutdownAction::StopCompose
                } else {
                    ShutdownAction::StopContainer
                })
            }),
            init: document.init.unwrap_or(false),
            privileged: document.privileged.unwrap_or(false),
            cap_add: document.cap_add,
            security_opt: document.security_opt,
        },
        workspace: WorkspaceConfig {
            folder: document.workspace_folder,
            mount: document.workspace_mount,
            mounts,
        },
        environment: EnvironmentConfig {
            container: document.container_env,
            remote: document.remote_env,
            container_user: document.container_user,
            remote_user: document.remote_user,
            update_remote_user_uid: document.update_remote_user_uid,
            user_env_probe: document
                .user_env_probe
                .unwrap_or(UserEnvProbe::LoginInteractiveShell),
        },
        ports: PortsConfig {
            forward,
            attributes: document.ports_attributes,
            other_attributes: document.other_ports_attributes,
            app,
        },
        lifecycle: LifecycleConfig {
            initialize: document.initialize_command,
            on_create: document.on_create_command,
            update_content: document.update_content_command,
            post_create: document.post_create_command,
            post_start: document.post_start_command,
            post_attach: document.post_attach_command,
            wait_for: document.wait_for.unwrap_or(WaitFor::UpdateContent),
        },
        features: FeaturesConfig {
            declarations: features,
            override_install_order: document.override_feature_install_order,
        },
        host_requirements: document
            .host_requirements
            .map(super::host_requirements::normalize),
        metadata: MetadataConfig {
            schema: document.schema,
            name: document.name,
            customizations: document.customizations,
            secrets: document.secrets,
            additional_properties: document.additional_properties,
            extensions: document.extra,
        },
        explicitly_set,
        diagnostics,
    }
}

fn normalization_diagnostics(document: &super::model::RawDevContainer) -> Vec<Diagnostic> {
    let mut diagnostics = document
        .extra
        .keys()
        .map(|property| {
            Diagnostic::warning(
                format!("/{}", json_pointer_escape(property)),
                "unknown-property",
                format!(
                    "unknown top-level property {property:?} was preserved for forward compatibility"
                ),
            )
        })
        .collect::<Vec<_>>();
    if document.docker_file.is_some() {
        diagnostics.push(Diagnostic::warning(
            "/dockerFile",
            "legacy-dockerfile",
            "legacy `dockerFile` syntax was normalized to `build.dockerfile`",
        ));
        if document
            .build
            .as_ref()
            .is_some_and(|build| build.context.is_some())
        {
            diagnostics.push(Diagnostic::warning(
                "/build/context",
                "ignored-legacy-build-context",
                "the reference implementation uses top-level `context` with legacy `dockerFile`; `build.context` was preserved but is not selected",
            ));
        }
        if let Some(build) = &document.build {
            diagnostics.extend(build.extra.keys().map(|property| {
                Diagnostic::warning(
                    format!("/build/{}", json_pointer_escape(property)),
                    "unknown-legacy-build-option",
                    format!(
                        "legacy build option {property:?} is allowed by the base schema and was preserved"
                    ),
                )
            }));
        }
    }

    diagnostics
}

fn normalize_source(
    document: &super::model::RawDevContainer,
    source: SourceKind,
) -> ContainerSource {
    match source {
        SourceKind::Image => document
            .image
            .clone()
            .map_or(ContainerSource::Unspecified, ContainerSource::Image),
        SourceKind::Build => {
            let build = document.build.clone().unwrap_or_default();
            let dockerfile = document
                .docker_file
                .clone()
                .or(build.dockerfile)
                .unwrap_or_default();
            let context = if document.docker_file.is_some() {
                document.context.clone().unwrap_or_else(|| ".".to_owned())
            } else {
                build.context.unwrap_or_else(|| ".".to_owned())
            };
            ContainerSource::Build(BuildConfig {
                dockerfile,
                context,
                target: build.target,
                args: build.args,
                cache_from: build
                    .cache_from
                    .map_or_else(Vec::new, super::model::OneOrMany::into_vec),
                options: build.options,
                extensions: build.extra,
            })
        }
        SourceKind::Compose => ContainerSource::Compose(ComposeConfig {
            files: document
                .docker_compose_file
                .clone()
                .map_or_else(Vec::new, super::model::OneOrMany::into_vec),
            service: document.service.clone().unwrap_or_default(),
            run_services: document.run_services.clone(),
        }),
        SourceKind::Unspecified => ContainerSource::Unspecified,
    }
}

fn normalize_mount(mount: RawMount) -> Option<Mount> {
    match mount {
        RawMount::String(value) => Some(Mount::String(value)),
        RawMount::Object(value) => Some(Mount::Object {
            kind: value.kind?,
            source: value.source,
            target: value.target?,
            // Validation guarantees a boolean sshpod extension on bind objects.
            // Preserve object fields and expressions until planning.
            read_only: match value.extra.get("readonly") {
                Some(readonly) => readonly.as_bool()?,
                None => false,
            },
        }),
    }
}

fn explicit_properties(document: &super::model::RawDevContainer) -> BTreeSet<&'static str> {
    let mut values = BTreeSet::new();
    for (present, name) in [
        (document.image.is_some(), "image"),
        (document.build.is_some(), "build"),
        (document.docker_file.is_some(), "dockerFile"),
        (document.context.is_some(), "context"),
        (document.docker_compose_file.is_some(), "dockerComposeFile"),
        (document.service.is_some(), "service"),
        (document.run_services.is_some(), "runServices"),
        (document.run_args.is_some(), "runArgs"),
        (document.override_command.is_some(), "overrideCommand"),
        (document.shutdown_action.is_some(), "shutdownAction"),
        (document.init.is_some(), "init"),
        (document.privileged.is_some(), "privileged"),
        (!document.cap_add.is_empty(), "capAdd"),
        (!document.security_opt.is_empty(), "securityOpt"),
        (document.workspace_folder.is_some(), "workspaceFolder"),
        (document.workspace_mount.is_some(), "workspaceMount"),
        (!document.mounts.is_empty(), "mounts"),
        (!document.container_env.is_empty(), "containerEnv"),
        (!document.remote_env.is_empty(), "remoteEnv"),
        (document.container_user.is_some(), "containerUser"),
        (document.remote_user.is_some(), "remoteUser"),
        (
            document.update_remote_user_uid.is_some(),
            "updateRemoteUserUID",
        ),
        (document.user_env_probe.is_some(), "userEnvProbe"),
        (!document.forward_ports.is_empty(), "forwardPorts"),
        (!document.ports_attributes.is_empty(), "portsAttributes"),
        (
            document.other_ports_attributes.is_some(),
            "otherPortsAttributes",
        ),
        (document.app_port.is_some(), "appPort"),
        (document.initialize_command.is_some(), "initializeCommand"),
        (document.on_create_command.is_some(), "onCreateCommand"),
        (
            document.update_content_command.is_some(),
            "updateContentCommand",
        ),
        (document.post_create_command.is_some(), "postCreateCommand"),
        (document.post_start_command.is_some(), "postStartCommand"),
        (document.post_attach_command.is_some(), "postAttachCommand"),
        (document.wait_for.is_some(), "waitFor"),
        (!document.features.is_empty(), "features"),
        (
            !document.override_feature_install_order.is_empty(),
            "overrideFeatureInstallOrder",
        ),
        (document.host_requirements.is_some(), "hostRequirements"),
        (!document.customizations.is_empty(), "customizations"),
        (!document.secrets.is_empty(), "secrets"),
    ] {
        if present {
            values.insert(name);
        }
    }
    values
}
