//! Reject execution settings that the Podman workspace runtime cannot honor.

use anyhow::{Result, ensure};

use crate::devcontainer::{ContainerSource, NormalizedDevContainer, ShutdownAction};

fn supported_user_namespace(args: &[String]) -> bool {
    let [option] = args else {
        return args.is_empty();
    };
    if option == "--userns=keep-id" {
        return true;
    }
    let Some((uid, gid)) = option
        .strip_prefix("--userns=keep-id:uid=")
        .and_then(|s| s.split_once(",gid="))
    else {
        return false;
    };
    [uid, gid].iter().all(|id| {
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u32>().is_ok()
    })
}

/// Keep schema support separate from runtime support. Parsing a valid Dev
/// Container configuration must not silently discard behavior that the current
/// Podman orchestration layer cannot honor yet.
pub(super) fn ensure_runtime_supported(config: &NormalizedDevContainer) -> Result<()> {
    let unsupported = unsupported_settings(config, VariableState::Resolved);
    ensure!(
        unsupported.is_empty(),
        "Dev Container configuration parsed successfully, but sshpod's container runtime does not support yet: {}",
        unsupported.join(", ")
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VariableState {
    Static,
    Resolved,
}

pub(super) fn run_args_need_provider(config: &NormalizedDevContainer) -> bool {
    let [arg] = config.runtime.run_args.as_slice() else {
        return false;
    };
    !matches!(config.source, ContainerSource::Compose(_)) && arg.contains("${")
}

pub(super) fn unsupported_settings(
    config: &NormalizedDevContainer,
    variables: VariableState,
) -> Vec<&'static str> {
    let mut unsupported = Vec::new();

    let compose = matches!(config.source, ContainerSource::Compose(_));
    match &config.source {
        ContainerSource::Image(_) => {}
        ContainerSource::Build(build) => {
            if !build.extensions.is_empty() {
                unsupported.push("unknown legacy build options");
            }
        }
        ContainerSource::Compose(compose_config) => {
            if compose_config.files.len() != 1 {
                unsupported.push("dockerComposeFile (only one file is supported)");
            }
            if !config.features.declarations.is_empty() {
                unsupported.push("features with Compose");
            }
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

    let defer_run_args = variables == VariableState::Static && run_args_need_provider(config);
    if !defer_run_args
        && (!supported_user_namespace(&config.runtime.run_args)
            || (compose && !config.runtime.run_args.is_empty()))
    {
        unsupported.push("runArgs");
    }
    if !compose && config.runtime.override_command == Some(false) {
        unsupported.push("overrideCommand=false");
    }
    if config.explicitly_set.contains("shutdownAction")
        && config.runtime.shutdown_action != Some(ShutdownAction::None)
    {
        unsupported.push("shutdownAction");
    }
    if config.runtime.init {
        unsupported.push("init");
    }
    if config.runtime.privileged {
        unsupported.push("privileged");
    }
    if !config.runtime.cap_add.is_empty() {
        unsupported.push("capAdd");
    }
    if !config.runtime.security_opt.is_empty() {
        unsupported.push("securityOpt");
    }
    if !config.ports.app.is_empty() {
        unsupported.push("appPort");
    }
    if config.features.declarations.is_empty() && !config.features.override_install_order.is_empty()
    {
        unsupported.push("overrideFeatureInstallOrder without features");
    }
    if config.host_requirements.is_some() {
        unsupported.push("hostRequirements");
    }
    if config.explicitly_set.contains("waitFor") {
        unsupported.push("waitFor");
    }
    if config.explicitly_set.contains("updateRemoteUserUID") {
        unsupported.push("updateRemoteUserUID");
    }
    if config.explicitly_set.contains("userEnvProbe") {
        unsupported.push("userEnvProbe");
    }

    unsupported
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::devcontainer::{ConfigOrigin, parse_bytes};

    use super::ensure_runtime_supported;

    #[test]
    fn accepts_only_bounded_numeric_keep_id_mappings() {
        for invalid in [
            "--userns=host",
            "--userns=keep-id:uid=1,gid=2,size=3",
            "--userns=keep-id:uid=,gid=2",
            "--userns=keep-id:uid=-1,gid=2",
            "--userns=keep-id:uid=4294967296,gid=0",
        ] {
            assert!(
                !super::supported_user_namespace(&[invalid.into()]),
                "{invalid}"
            );
        }
        assert!(!super::supported_user_namespace(&[
            "--userns=keep-id".into(),
            "--privileged".into()
        ]));
        assert!(super::supported_user_namespace(&[
            "--userns=keep-id:uid=1234,gid=5678".into()
        ]));
    }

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
                ensure_runtime_supported(&config).is_ok(),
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
        ensure_runtime_supported(&simple)?;

        let features = parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("features.jsonc"), None),
            br#"{"image":"alpine","features":{"example/feature:1":{}}}"#,
        )?
        .validate()?;
        ensure_runtime_supported(&features)?;
        Ok(())
    }
}
