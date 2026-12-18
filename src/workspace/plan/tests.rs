use super::*;
use crate::devcontainer::{ConfigOrigin, parse_bytes};

mod app_port;
mod capabilities;
mod forwarding;
mod host_requirements;
mod network;
mod override_command;
mod raw;
mod security_options;
mod user_env_probe;

fn namespace_project(document: &serde_json::Value, resolved: Option<&str>) -> Result<Project> {
    let config = parse_bytes(
        ConfigOrigin::from_path("/src/devcontainer.json".into(), Some("/src".into())),
        &serde_json::to_vec(document)?,
    )?
    .validate()?;
    let mut runtime = super::super::project::RuntimeState::normalize(&config);
    if let Some(namespace) = resolved {
        runtime.resolve_with(|_| Ok(namespace.to_owned()))?;
    }
    Ok(Project::Local {
        root: "/src".into(),
        subdir_root: None,
        config_directory: "/src".into(),
        config_path: "devcontainer.json".into(),
        config,
        runtime,
    })
}

#[test]
fn automatic_mapping_preserves_its_v1_fingerprint() -> Result<()> {
    let project = namespace_project(
        &serde_json::json!({
            "image":"base", "workspaceMount":"type=bind,source=/src,target=/workspace"
        }),
        None,
    )?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let mut plan = CreationPlan::without_restart(
        &executor,
        &project,
        "project",
        PlanPurpose::Create,
        project.runtime_options()?,
    )?;
    plan.mapping = Some(crate::identity::Mapping::Auto(Automatic {
        session: Ids { uid: 123, gid: 456 },
        process: Ids { uid: 81, gid: 82 },
        origin: crate::identity::Origin::ImageMetadata,
        selector: "dev".into(),
    }));
    assert_eq!(
        plan.fingerprint()?,
        "v1:0e6e139f2f9082098014ba514c3a0fd673fed2cf1ad3f281c17022f70daa5926"
    );
    Ok(())
}

#[test]
fn namespace_fingerprint_baselines() -> Result<()> {
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    for (namespace, expected) in [
        (
            None,
            "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b",
        ),
        (
            Some("--userns=keep-id"),
            "v1:07b167deed874068653fe26e2aa1b110bac434d987f490aa6a4fe2484c4190d0",
        ),
        (
            Some("--userns=keep-id:uid=1000,gid=1000"),
            "v1:e488adaed8481f88eac2d41055c1964565d164313144e2d1e59c77d668780ebe",
        ),
        (
            Some("--userns=keep-id:uid=0001,gid=02"),
            "v1:9d04bec4a725e8ceaa4e23d17a61f7b4bde7f174bfcadb088582db7cb090e91d",
        ),
    ] {
        let mut document = serde_json::json!({
            "image":"base",
            "workspaceMount":"type=bind,source=/src,target=/workspace"
        });
        if let Some(namespace) = namespace {
            document
                .as_object_mut()
                .context("config object")?
                .insert("runArgs".into(), serde_json::json!([namespace]));
        }
        let project = namespace_project(&document, None)?;
        let plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?;
        assert_eq!(plan.fingerprint()?, expected, "{namespace:?}");
        let mapped = namespace
            .filter(|value| *value != "--userns=keep-id")
            .map_or_else(String::new, |value| {
                format!(r#","mapped_namespace":"{value}""#)
            });
        assert_eq!(
            String::from_utf8(plan.fingerprint_bytes()?)?,
            format!(
                r#"{{"image":{{"Registry":"base"}},"mounts":["type=bind,source=/src,target=/workspace"],"environment":{{}},"user":null,"folder":"/workspaces/project","keep_id":{}{mapped},"create_hooks":[null,null,null]}}"#,
                namespace.is_some()
            )
        );
        document
            .as_object_mut()
            .context("config object")?
            .insert("init".into(), false.into());
        let explicit_false = namespace_project(&document, None)?;
        let false_plan = CreationPlan::without_restart(
            &executor,
            &explicit_false,
            "project",
            PlanPurpose::Create,
            explicit_false.runtime_options()?,
        )?;
        assert_eq!(false_plan.fingerprint()?, expected);
        assert_eq!(false_plan.fingerprint_bytes()?, plan.fingerprint_bytes()?);
        if let Some(namespace) = namespace {
            for args in [
                serde_json::json!(["--userns", namespace.trim_start_matches("--userns=")]),
                serde_json::json!(["${localEnv:PROVIDER_RUN_ARG}"]),
            ] {
                document
                    .as_object_mut()
                    .context("config object")?
                    .insert("runArgs".into(), args);
                let equivalent = namespace_project(&document, Some(namespace))?;
                let equivalent_plan = CreationPlan::without_restart(
                    &executor,
                    &equivalent,
                    "project",
                    PlanPurpose::Create,
                    equivalent.runtime_options()?,
                )?;
                assert_eq!(equivalent_plan.fingerprint()?, expected);
                assert_eq!(
                    equivalent_plan.fingerprint_bytes()?,
                    plan.fingerprint_bytes()?
                );
            }
        }
    }
    Ok(())
}

#[test]
fn provider_and_invocation_grants_have_zero_fingerprint_effect() -> Result<()> {
    use crate::{
        config::{Config, Store, parse_allow},
        workspace::runtime_policy::{ApprovalCommand, RuntimeApproval},
    };
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let store = Store::new("/client/config.yaml".into());
    for init in [false, true] {
        let project = namespace_project(
            &serde_json::json!({
                "image":"base", "init":init, "runArgs":["--userns=keep-id"],
                "workspaceMount":"type=bind,source=/src,target=/workspace"
            }),
            None,
        )?;
        let baseline = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?
        .fingerprint_bytes()?;
        for (configured, temporary) in [
            ("[]", vec![]),
            ("[host-network, 'cap-add:NET_RAW']", vec![]),
            ("[]", vec!["cap-add:net_raw".into(), "host-network".into()]),
            (
                "[host-network]",
                vec!["host-network".into(), "seccomp-unconfined".into()],
            ),
        ] {
            let config: Config = serde_saphyr::from_str(&format!(
                "providers:\n  local: {{type: local, allow: {configured}}}\n"
            ))?;
            let approval = RuntimeApproval::for_provider(
                &config,
                &store,
                "local",
                &parse_allow(&temporary)?,
                ApprovalCommand::Create,
            )?;
            let authorized =
                crate::workspace::runtime::authorize_runtime(&project, &approval, "local")?;
            let plan = CreationPlan::without_restart(
                &executor,
                &project,
                "project",
                PlanPurpose::Create,
                authorized,
            )?;
            assert_eq!(plan.fingerprint_bytes()?, baseline);
        }
    }
    Ok(())
}

#[test]
fn init_fingerprints_share_effective_value_and_preserve_legacy_mount_drift() -> Result<()> {
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let fingerprints = |property: Option<bool>, flag: bool| -> Result<_> {
        let mut document = serde_json::json!({
            "image":"base",
            "workspaceFolder":"/workspace",
            "workspaceMount":"type=bind,source=/src,target=/workspace,relabel=shared"
        });
        if let Some(property) = property {
            document
                .as_object_mut()
                .context("config object")?
                .insert("init".into(), property.into());
        }
        if flag {
            document
                .as_object_mut()
                .context("config object")?
                .insert("runArgs".into(), serde_json::json!(["--init"]));
        }
        let project = namespace_project(&document, None)?;
        let mut plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?;
        let bytes = plan.fingerprint_bytes()?;
        let fingerprint = plan.fingerprint()?;
        let legacy = plan.legacy_default_fingerprint("/src")?;
        assert_eq!(plan.fingerprint_bytes()?, bytes);
        Ok((bytes, fingerprint, legacy))
    };
    let disabled = fingerprints(None, false)?;
    assert_eq!(fingerprints(Some(false), false)?, disabled);
    let enabled = fingerprints(Some(true), false)?;
    assert_eq!(fingerprints(None, true)?, enabled);
    assert_eq!(fingerprints(Some(true), true)?, enabled);
    assert_eq!(
        String::from_utf8(enabled.0)?,
        r#"{"image":{"Registry":"base"},"mounts":["type=bind,source=/src,target=/workspace,relabel=shared"],"environment":{},"user":null,"folder":"/workspace","keep_id":false,"create_hooks":[null,null,null],"init":true}"#
    );
    assert!(enabled.1.starts_with("v1:"));
    assert_ne!(enabled.1, disabled.1);
    assert_ne!(enabled.2, disabled.2);
    assert_ne!(enabled.2, disabled.1);
    assert_ne!(disabled.2, enabled.1);
    Ok(())
}

#[test]
fn readonly_bind_changes_v1_fingerprint_while_false_equals_omission() -> Result<()> {
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let fingerprint = |readonly: Option<bool>| -> Result<String> {
        let mut mount = serde_json::json!({
            "type":"bind","source":"/host/path","target":"/data"
        });
        if let Some(value) = readonly {
            mount
                .as_object_mut()
                .context("mount must be an object")?
                .insert("readonly".into(), value.into());
        }
        let document = serde_json::json!({
            "image":"base","workspaceMount":"type=bind,source=/src,target=/workspace",
            "mounts":[mount]
        });
        let config = parse_bytes(
            ConfigOrigin::from_path("/src/devcontainer.json".into(), Some("/src".into())),
            &serde_json::to_vec(&document)?,
        )?
        .validate()?;
        let project = Project::Local {
            root: "/src".into(),
            subdir_root: None,
            config_directory: "/src".into(),
            config_path: "devcontainer.json".into(),
            runtime: super::super::project::RuntimeState::normalize(&config),
            config,
        };
        CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?
        .fingerprint()
    };
    let omitted = fingerprint(None)?;
    assert!(omitted.starts_with("v1:"));
    assert_eq!(fingerprint(Some(false))?, omitted);
    let readonly = fingerprint(Some(true))?;
    assert!(readonly.starts_with("v1:"));
    assert_ne!(readonly, omitted);
    Ok(())
}

#[test]
fn default_relabel_changes_fingerprint() -> Result<()> {
    let temp = std::process::Command::new("mktemp").arg("-d").output()?;
    ensure!(temp.status.success(), "mktemp failed");
    let root = std::path::PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?;
    let project = |mount: Option<&str>| -> Result<Project> {
        let document = match mount {
            Some(mount) => serde_json::json!({"image":"base","workspaceMount":mount}),
            None => serde_json::json!({"image":"base"}),
        };
        let config = parse_bytes(
            ConfigOrigin::from_path(root.join("devcontainer.json"), Some(root.clone())),
            &serde_json::to_vec(&document)?,
        )?
        .validate()?;
        Ok(Project::Local {
            root: root.clone(),
            subdir_root: None,
            config_directory: root.clone(),
            config_path: "devcontainer.json".into(),
            runtime: super::super::project::RuntimeState::normalize(&config),
            config,
        })
    };
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let default = project(None)?;
    let mut plan = CreationPlan::without_restart(
        &executor,
        &default,
        "project",
        PlanPurpose::Create,
        default.runtime_options()?,
    )?;
    let shared = plan.fingerprint()?;
    assert!(shared.starts_with("v1:"));
    let previous = format!(
        "type=bind,source={},target=/workspaces/project",
        root.display()
    );
    assert_eq!(plan.mounts, [format!("{previous},relabel=shared")]);
    let legacy = plan.legacy_default_fingerprint(&root.to_string_lossy())?;
    assert_eq!(plan.fingerprint()?, shared);
    plan.mounts = vec![previous.clone()];
    let old = plan.fingerprint()?;
    assert_ne!(shared, old);
    assert_eq!(legacy, old);

    let explicit = project(Some(&previous))?;
    let explicit_plan = CreationPlan::without_restart(
        &executor,
        &explicit,
        "project",
        PlanPurpose::Create,
        explicit.runtime_options()?,
    )?;
    assert_eq!(explicit_plan.fingerprint()?, old);
    assert_eq!(explicit_plan.mounts, [previous]);
    std::fs::remove_dir(&root)?;
    Ok(())
}
