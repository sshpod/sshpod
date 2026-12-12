use super::*;
use crate::{
    cli::{actions::Action, commands, dispatch},
    workspace::{SourceRequest, resolve_configured_target, resolve_up_target, select_up_provider},
};

#[test]
fn rebuild_action_grants_authorize_a_constructed_runtime_request() -> Result<()> {
    let config: Config = serde_saphyr::from_str(
        "providers:\n  selected: {type: local, allow: [selinux-label-disable]}\nworkspaces:\n  demo:\n    targets:\n      selected: {source: /checkout}\n",
    )?;
    let store = Store::new("/client/config.yaml".into());
    let request = RuntimeRequest {
        settings: grants(&["host-network", "selinux-label-disable"])?,
        ..RuntimeRequest::default()
    };
    for granted in [false, true] {
        let mut args = vec!["sshpod", "rebuild", "demo", "--provider", "selected"];
        if granted {
            args.extend(["--allow", "host-network"]);
        }
        let Action::Rebuild {
            workspace,
            provider,
            allow,
            ..
        } = dispatch::handler(&commands::new().try_get_matches_from(args)?)?
        else {
            anyhow::bail!("expected rebuild action");
        };
        let target = resolve_configured_target(&config, &workspace, provider.as_deref())?;
        let approval = RuntimeApproval::for_provider(
            &config,
            &store,
            &target.provider_name,
            &parse_allow(&allow)?,
            ApprovalCommand::Create,
        )?;
        // This request also exercises grants for settings not executable yet.
        if granted {
            assert_eq!(approval.check(&request)?, request.settings);
        } else {
            let ApprovalError::Missing { settings, .. } = approval
                .check(&request)
                .err()
                .context("one-run grant is required")?
            else {
                anyhow::bail!("expected missing approval");
            };
            assert_eq!(settings, grants(&["host-network"])?);
        }
    }
    Ok(())
}

#[test]
fn implicit_default_and_single_provider_grants_authorize_without_cli_grants() -> Result<()> {
    for extra_provider in [false, true] {
        let mut config: Config = serde_saphyr::from_str(
            "providers:\n  selected: {type: local, allow: [host-network]}\n",
        )?;
        if extra_provider {
            config.add_provider(
                "other",
                crate::provider::Provider::Local {
                    podman: "unused".into(),
                },
            )?;
            config.default_provider = Some("selected".into());
        }
        let Action::Up {
            workspace,
            provider,
            allow,
            ..
        } = dispatch::handler(&commands::new().try_get_matches_from(["sshpod", "up", "demo"])?)?
        else {
            anyhow::bail!("expected up action");
        };
        assert!(provider.is_none());
        assert_eq!(allow, [] as [String; 0]);
        let selected = select_up_provider(&config, &workspace, provider.as_deref())?;
        let (target, _) = resolve_up_target(
            &mut config,
            &workspace,
            &selected,
            SourceRequest::default(),
            &std::env::current_dir()?,
        )?;
        assert_eq!(target.provider_name, "selected");
        let store = Store::new("/client/config.yaml".into());
        let request = RuntimeRequest {
            settings: grants(&["host-network"])?,
            ..RuntimeRequest::default()
        };
        let approval = RuntimeApproval::for_provider(
            &config,
            &store,
            &target.provider_name,
            &parse_allow(&allow)?,
            ApprovalCommand::Create,
        )?;
        assert_eq!(approval.check(&request)?, request.settings);
        config
            .providers
            .get_mut("selected")
            .context("selected provider")?
            .allow
            .clear();
        assert!(
            RuntimeApproval::for_provider(
                &config,
                &store,
                &target.provider_name,
                &parse_allow(&allow)?,
                ApprovalCommand::Create,
            )?
            .check(&request)
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn repository_allow_property_does_not_authorize_a_runtime_request() -> Result<()> {
    let config = crate::devcontainer::parse_bytes(
        crate::devcontainer::ConfigOrigin::from_path("devcontainer.json".into(), None),
        br#"{"image":"base","allow":["host-network"]}"#,
    )?
    .validate()?;
    assert_eq!(
        config.metadata.extensions.get("allow"),
        Some(&serde_json::json!(["host-network"]))
    );
    let runtime = crate::devcontainer::normalize_runtime(&config)
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?
        .resolve_with(|value| Ok(value.to_owned()))
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    let policy = approval(&[], &[], ApprovalCommand::Create)?;
    assert!(policy.check(&RuntimeRequest::from(&runtime))?.is_empty());
    let request = RuntimeRequest {
        settings: grants(&["host-network"])?,
        ..RuntimeRequest::default()
    };
    assert!(matches!(
        policy.check(&request),
        Err(ApprovalError::Missing { .. })
    ));
    Ok(())
}
