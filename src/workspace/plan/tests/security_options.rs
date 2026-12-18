use super::*;

pub(super) fn fingerprint(settings: &serde_json::Value) -> Result<(Vec<u8>, String)> {
    let mut document = serde_json::json!({
        "image":"base", "workspaceMount":"type=bind,source=/src,target=/workspace"
    });
    document
        .as_object_mut()
        .context("document")?
        .extend(settings.as_object().context("settings")?.clone());
    let project = namespace_project(&document, None)?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let plan = CreationPlan::without_restart(
        &executor,
        &project,
        "project",
        PlanPurpose::Create,
        project.runtime_options()?,
    )?;
    Ok((plan.fingerprint_bytes()?, plan.fingerprint()?))
}

#[test]
fn security_fingerprints_canonicalize_sources_order_and_duplicates() -> Result<()> {
    use serde_json::json;

    let omitted = fingerprint(&json!({}))?;
    assert_eq!(
        fingerprint(&json!({"securityOpt":[], "runArgs":[]}))?,
        omitted
    );
    assert_eq!(
        omitted.1,
        "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b"
    );
    for token in [
        "label=disable",
        "no-new-privileges",
        "seccomp=unconfined",
        "apparmor=unconfined",
    ] {
        let property = fingerprint(&json!({"securityOpt":[token]}))?;
        assert_ne!(property.1, omitted.1);
        for settings in [
            json!({"runArgs":[format!("--security-opt={token}")]}),
            json!({"runArgs":["--security-opt",token]}),
            json!({"securityOpt":[token,token], "runArgs":[format!("--security-opt={token}")]}),
        ] {
            assert_eq!(fingerprint(&settings)?, property);
        }
        assert!(
            String::from_utf8(property.0)?
                .ends_with(&format!(r#","security_options":["{token}"]}}"#))
        );
    }
    let all = fingerprint(&json!({"securityOpt":[
        "seccomp=unconfined","label=disable","apparmor=unconfined","no-new-privileges"
    ]}))?;
    assert_eq!(
        fingerprint(&json!({
            "securityOpt":["label=disable","no-new-privileges"],
            "runArgs":["--security-opt=seccomp=unconfined","--security-opt","apparmor=unconfined","--security-opt=label=disable"]
        }))?,
        all
    );
    assert!(String::from_utf8(all.0)?.ends_with(
        r#","security_options":["apparmor=unconfined","label=disable","no-new-privileges","seccomp=unconfined"]}"#
    ));
    Ok(())
}

#[test]
fn security_grant_sources_do_not_change_creation_identity() -> Result<()> {
    use crate::{
        config::{Config, Store, parse_allow},
        workspace::runtime_policy::{ApprovalCommand, RuntimeApproval},
    };

    let project = namespace_project(
        &serde_json::json!({
            "image":"base", "securityOpt":["label=disable"],
            "workspaceMount":"type=bind,source=/src,target=/workspace",
        }),
        None,
    )?;
    let baseline = fingerprint(&serde_json::json!({"securityOpt":["label=disable"]}))?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    for (configured, temporary) in [
        ("[selinux-label-disable]", vec![]),
        ("[]", vec!["selinux-label-disable".into()]),
        (
            "[selinux-label-disable, seccomp-unconfined]",
            vec!["selinux-label-disable".into()],
        ),
    ] {
        let config: Config = serde_saphyr::from_str(&format!(
            "providers:\n  local: {{type: local, allow: {configured}}}\n"
        ))?;
        let approval = RuntimeApproval::for_provider(
            &config,
            &Store::new("/client/config.yaml".into()),
            "local",
            &parse_allow(&temporary)?,
            ApprovalCommand::Create,
        )?;
        let runtime = crate::workspace::runtime::authorize_runtime(&project, &approval, "local")?;
        let plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            runtime,
        )?;
        assert_eq!(plan.fingerprint_bytes()?, baseline.0);
        assert_eq!(plan.fingerprint()?, baseline.1);
    }
    Ok(())
}
