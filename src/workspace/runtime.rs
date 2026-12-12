//! Reject execution settings that the Podman workspace runtime cannot honor.

use anyhow::{Context, Result, ensure};

use crate::devcontainer::{ContainerSource, NormalizedDevContainer, ShutdownAction};

pub(super) fn authorize_runtime(
    project: &super::Project,
    approval: &super::runtime_policy::RuntimeApproval,
    provider: &str,
) -> Result<crate::devcontainer::RuntimeOptions> {
    ensure_runtime_supported(project)?;
    let options = project.runtime_options()?;
    let requested = approval.check(&super::runtime_policy::RuntimeRequest::from(&options))?;
    for setting in requested {
        crate::progress::emit(
            crate::progress::Level::Info,
            format_args!("Approved runtime setting for provider {provider:?}: {setting}"),
        );
    }
    report_raw_options(&options);
    Ok(options)
}

/// Authorize the project's settings merged with its Features' requests
/// against the client grants captured before the build, so Feature metadata
/// can never grant approval. The Feature installers have already run:
/// build-time code is not gated by runtime approval.
pub(super) fn authorize_features(
    approval: &super::runtime_policy::RuntimeApproval,
    project: &crate::devcontainer::RuntimeOptions,
    features: &crate::devcontainer::feature_metadata::FeatureRuntime,
    provider: &str,
) -> Result<Option<crate::devcontainer::RuntimeOptions>> {
    if !features.contributes() {
        return Ok(None);
    }
    for request in features.requests() {
        let settings: Vec<String> = request.settings().map(|s| s.to_string()).collect();
        crate::progress::emit(
            crate::progress::Level::Info,
            format_args!(
                "Feature {} requests runtime settings: {}",
                request.feature(),
                settings.join(", ")
            ),
        );
    }
    let merged = features.apply(project);
    let requested = approval.check(&super::runtime_policy::RuntimeRequest::from(&merged))?;
    let by_project = super::runtime_policy::RuntimeRequest::from(project).settings;
    for setting in requested.difference(&by_project) {
        crate::progress::emit(
            crate::progress::Level::Info,
            format_args!("Approved runtime setting for provider {provider:?}: {setting}"),
        );
    }
    Ok(Some(merged))
}

fn report_raw_options(options: &crate::devcontainer::RuntimeOptions) {
    for option in options.raw_run_args() {
        crate::progress::emit(
            crate::progress::Level::Info,
            format_args!("Raw runtime option: runArgs[{}] {option}", option.index()),
        );
    }
    if !options.raw_run_args().is_empty() {
        crate::progress::emit(
            crate::progress::Level::Warn,
            format_args!(
                "Raw runtime options require trusted configuration; effects are not fully observed."
            ),
        );
    }
}

pub(super) fn report_settings_in_effect(options: &crate::devcontainer::RuntimeOptions) {
    for setting in super::runtime_policy::RuntimeRequest::from(options).settings {
        crate::progress::emit(
            crate::progress::Level::Info,
            format_args!("Elevated runtime settings in effect: {setting}"),
        );
    }
    report_raw_options(options);
}

/// Keep schema support separate from runtime support. Parsing a valid Dev
/// Container configuration must not silently discard behavior that the current
/// Podman orchestration layer cannot honor yet.
pub(super) fn ensure_runtime_supported(project: &super::Project) -> Result<()> {
    let mut unsupported = project_unsupported_settings(project);
    if matches!(project.runtime(), super::project::RuntimeState::Pending(_)) {
        unsupported.push("runArgs variable resolution requires a provider".to_owned());
    }
    if let super::project::RuntimeState::Invalid(errors) = project.runtime()
        && let Some(error) = errors
            .iter()
            .find(|error| error.resolution_source.is_some())
    {
        return Err(error.clone())
            .with_context(|| format!(
                "Dev Container configuration parsed successfully, but sshpod's container runtime does not support yet: {}",
                unsupported.join(", ")
            ));
    }
    ensure!(
        unsupported.is_empty(),
        "Dev Container configuration parsed successfully, but sshpod's container runtime does not support yet: {}",
        unsupported.join(", ")
    );
    Ok(())
}

pub(super) fn project_unsupported_settings(project: &super::Project) -> Vec<String> {
    let mut unsupported = unsupported_settings(project.config())
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if let ContainerSource::Compose(compose) = &project.config().source
        && let Some(problem) = super::compose::file_count_problem(compose.files.len())
    {
        unsupported.push(problem);
    }
    if let super::project::RuntimeState::Invalid(errors) = project.runtime() {
        unsupported.extend(errors.iter().map(ToString::to_string));
    }
    unsupported
}

fn unsupported_settings(config: &NormalizedDevContainer) -> Vec<&'static str> {
    let mut unsupported = Vec::new();

    let compose = matches!(config.source, ContainerSource::Compose(_));
    match &config.source {
        ContainerSource::Image(_) => {}
        ContainerSource::Build(build) => {
            if !build.extensions.is_empty() {
                unsupported.push("unknown legacy build options");
            }
        }
        ContainerSource::Compose(_) => {
            if config.workspace.mount.is_some() {
                unsupported.push("workspaceMount (use Compose volumes)");
            }
            if !config.workspace.mounts.is_empty() {
                unsupported.push("mounts (use Compose volumes)");
            }
            if config.runtime.override_command == Some(true) {
                unsupported.push("overrideCommand=true with Compose");
            }
        }
        ContainerSource::Unspecified => unsupported.push("an image or Dockerfile source"),
    }

    if compose && (config.explicitly_set.contains("runArgs") || !config.runtime.run_args.is_empty())
    {
        unsupported.push("runArgs");
    }
    if config.explicitly_set.contains("shutdownAction")
        && config.runtime.shutdown_action != Some(ShutdownAction::None)
    {
        unsupported.push("shutdownAction");
    }
    if compose && config.runtime.init {
        unsupported.push("init");
    }
    // Forbidden values already have property-specific runtime diagnostics.
    if compose
        && config.runtime.cap_add.iter().any(|capability| {
            crate::devcontainer::capability::forbidden_capability(capability).is_none()
        })
    {
        unsupported.push("capAdd");
    }
    if compose && !config.runtime.security_opt.is_empty() {
        unsupported.push("securityOpt");
    }
    // Compose has no publishing path; validation already rejects a parsed
    // appPort, and this keeps rejecting one a library caller set later.
    if compose && !config.ports.app.as_slice().is_empty() {
        unsupported.push("appPort");
    }
    if config.features.declarations.is_empty() && !config.features.override_install_order.is_empty()
    {
        unsupported.push("overrideFeatureInstallOrder without features");
    }

    unsupported
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::devcontainer::{ConfigOrigin, DevContainerError, WaitFor, parse_bytes};

    use super::unsupported_settings;

    #[test]
    fn accepts_explicit_persistent_shutdown_for_image_and_compose() -> anyhow::Result<()> {
        for (source, action, supported) in [
            (r#""image":"alpine""#, "none", true),
            (r#""image":"alpine""#, "stopContainer", false),
            (
                r#""dockerComposeFile":"compose.yaml","service":"web","workspaceFolder":"/workspace""#,
                "none",
                true,
            ),
            (
                r#""dockerComposeFile":"compose.yaml","service":"web","workspaceFolder":"/workspace""#,
                "stopCompose",
                false,
            ),
        ] {
            let input = format!(r#"{{{source},"shutdownAction":"{action}"}}"#);
            let config = parse_bytes(
                ConfigOrigin::from_path(PathBuf::from("shutdown.jsonc"), None),
                input.as_bytes(),
            )?
            .validate()?;
            assert_eq!(
                unsupported_settings(&config).is_empty(),
                supported,
                "{input}"
            );
        }
        Ok(())
    }

    #[test]
    fn runtime_gate_accepts_simple_images_and_feature_builds() -> anyhow::Result<()> {
        let simple = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("simple.jsonc"), None),
            br#"{"image":"alpine"}"#,
        )?
        .validate()?;
        assert_eq!(unsupported_settings(&simple), [] as [&str; 0]);

        let features = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("features.jsonc"), None),
            br#"{"image":"alpine","features":{"example/feature:1":{}}}"#,
        )?
        .validate()?;
        assert_eq!(unsupported_settings(&features), [] as [&str; 0]);
        Ok(())
    }

    #[test]
    fn runtime_gate_accepts_compose_features_for_merged_model_validation() -> anyhow::Result<()> {
        let config = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("compose.json"), None),
            br#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/work","features":{"ghcr.io/example/tool:1":{}}}"#,
        )?.validate()?;
        assert_eq!(unsupported_settings(&config), [] as [&str; 0]);
        Ok(())
    }

    const SOURCES: [&str; 3] = [
        r#""image":"alpine""#,
        r#""build":{"dockerfile":"Dockerfile"}"#,
        r#""dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace""#,
    ];

    #[test]
    fn runtime_gate_accepts_every_wait_for_value_for_each_source() -> anyhow::Result<()> {
        let values = [
            (Some("initializeCommand"), WaitFor::Initialize),
            (Some("onCreateCommand"), WaitFor::OnCreate),
            (Some("updateContentCommand"), WaitFor::UpdateContent),
            (Some("postCreateCommand"), WaitFor::PostCreate),
            (Some("postStartCommand"), WaitFor::PostStart),
            (None, WaitFor::UpdateContent),
        ];
        for source in SOURCES {
            for (spelling, expected) in values {
                let property = spelling
                    .map(|value| format!(r#","waitFor":"{value}""#))
                    .unwrap_or_default();
                let config = parse_bytes(
                    ConfigOrigin::from_path(PathBuf::from("wait.json"), None),
                    format!("{{{source}{property}}}").as_bytes(),
                )?
                .validate()?;
                assert_eq!(config.lifecycle.wait_for, expected, "{source} {spelling:?}");
                assert_eq!(
                    config.explicitly_set.contains("waitFor"),
                    spelling.is_some()
                );
                assert_eq!(unsupported_settings(&config), [] as [&str; 0], "{source}");
            }
        }
        Ok(())
    }

    #[test]
    fn runtime_gate_accepts_override_command_false_except_true_with_compose() -> anyhow::Result<()>
    {
        for (source, value, expected) in [
            (SOURCES[0], false, &[] as &[&str]),
            (SOURCES[1], false, &[]),
            (SOURCES[0], true, &[]),
            (SOURCES[1], true, &[]),
            (SOURCES[2], false, &[]),
            (SOURCES[2], true, &["overrideCommand=true with Compose"]),
        ] {
            let config = parse_bytes(
                ConfigOrigin::from_path(PathBuf::from("override.json"), None),
                format!(r#"{{{source},"overrideCommand":{value}}}"#).as_bytes(),
            )?
            .validate()?;
            assert_eq!(config.runtime.override_command, Some(value));
            assert_eq!(unsupported_settings(&config), expected, "{source} {value}");
        }
        Ok(())
    }

    #[test]
    fn invalid_wait_for_values_fail_during_deserialization() -> anyhow::Result<()> {
        for source in SOURCES {
            for value in [
                r#""postAttachCommand""#,
                r#""updatecontentcommand""#,
                r#""""#,
                "1",
                r#"["postStartCommand"]"#,
                "null",
                "true",
                "{}",
            ] {
                let parsed = parse_bytes(
                    ConfigOrigin::from_path(PathBuf::from("wait.json"), None),
                    format!(r#"{{{source},"waitFor":{value}}}"#).as_bytes(),
                );
                let message = match parsed {
                    Err(DevContainerError::Parse { message, .. }) => message,
                    other => anyhow::bail!("{source} {value} parsed as {other:?}"),
                };
                if value == "null" {
                    assert!(message.contains("waitFor"), "{source} {message}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn library_built_compose_rejects_run_args_without_parsing_or_resolving() -> anyhow::Result<()> {
        let mut config = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("compose.json"), None),
            br#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/workspace"}"#,
        )?
        .validate()?;
        // Library callers can mutate normalized configurations after validation.
        config.runtime.run_args = vec!["--unknown=${localEnv:INVALID-NAME}".into()];
        let template = crate::devcontainer::normalize_runtime(&config)
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        assert!(!template.needs_resolution());
        let options = template
            .resolve_with(|_| anyhow::bail!("must not resolve Compose runArgs"))
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        assert!(options.user_namespace().is_none());
        assert_eq!(unsupported_settings(&config), ["runArgs"]);
        config.runtime.init = true;
        config.runtime.security_opt = vec!["label=disable".into()];
        let template = crate::devcontainer::normalize_runtime(&config)
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        let options = template
            .resolve_with(|_| anyhow::bail!("must not resolve Compose runArgs"))
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        assert!(!options.init());
        assert_eq!(options.security_options(), []);
        assert_eq!(
            unsupported_settings(&config),
            ["runArgs", "init", "securityOpt"]
        );
        Ok(())
    }

    #[test]
    fn app_port_is_supported_for_images_and_dockerfiles_but_not_compose() -> anyhow::Result<()> {
        for (source, supported) in [(SOURCES[0], true), (SOURCES[1], true), (SOURCES[2], false)] {
            let mut config = parse_bytes(
                ConfigOrigin::from_path(PathBuf::from("ports.json"), None),
                format!("{{{source}}}").as_bytes(),
            )?
            .validate()?;
            // Library callers can set appPort after validation.
            config.ports.app = serde_json::from_value(serde_json::json!([8080]))?;
            let expected: &[&str] = if supported { &[] } else { &["appPort"] };
            assert_eq!(unsupported_settings(&config), expected, "{source}");
        }
        Ok(())
    }
}
