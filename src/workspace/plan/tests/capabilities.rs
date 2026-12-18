use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn canonical_capabilities_append_to_fingerprints_without_changing_baselines() -> Result<()> {
    let baseline = fingerprint(&json!({}))?;
    assert_eq!(fingerprint(&json!({"capAdd":[]}))?, baseline);
    let security_baseline = fingerprint(&json!({"securityOpt":["label=disable"]}))?;
    assert_eq!(
        fingerprint(&json!({"securityOpt":["label=disable"],"capAdd":[]}))?,
        security_baseline
    );
    let expected = fingerprint(&json!({"capAdd":["NET_RAW","CHOWN"]}))?;
    for config in [
        json!({"runArgs":["--cap-add=net_raw","--cap-add","CAP_CHOWN"]}),
        json!({"capAdd":["CAP_CHOWN","net_raw","CHOWN"],"runArgs":["--cap-add=CAP_NET_RAW"]}),
    ] {
        assert_eq!(fingerprint(&config)?, expected);
    }
    assert_ne!(baseline.1, expected.1);
    assert_ne!(fingerprint(&json!({"capAdd":["NET_RAW"]}))?.1, expected.1);
    assert!(String::from_utf8(expected.0)?.ends_with(r#","cap_add":["CHOWN","NET_RAW"]}"#));
    let mixed = fingerprint(&json!({"securityOpt":["label=disable"], "capAdd":["NET_RAW"]}))?;
    assert!(
        String::from_utf8(mixed.0)?
            .ends_with(r#","security_options":["label=disable"],"cap_add":["NET_RAW"]}"#)
    );
    Ok(())
}

#[test]
fn authorization_is_required_before_planning_and_grants_do_not_change_identity() -> Result<()> {
    use crate::{
        config::{Config, Store, parse_allow},
        workspace::{
            runtime::authorize_runtime,
            runtime_policy::{ApprovalCommand, RuntimeApproval},
        },
    };
    let project = namespace_project(
        &json!({
            "image":"base", "capAdd":["NET_RAW"],
            "workspaceMount":"type=bind,source=/src,target=/workspace",
        }),
        None,
    )?;
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    let expected = fingerprint(&json!({"capAdd":["NET_RAW"]}))?;
    for (configured, temporary) in [
        ("[]", vec![]),
        ("[cap-add:NET_RAW]", vec![]),
        ("[]", vec!["cap-add:NET_RAW".into()]),
        (
            "[cap-add:NET_RAW, cap-add:CHOWN]",
            vec!["cap-add:NET_RAW".into()],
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
        let runtime = authorize_runtime(&project, &approval, "local");
        if configured == "[]" && temporary.is_empty() {
            assert!(runtime.is_err());
            continue;
        }
        let plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            runtime?,
        )?;
        assert_eq!(plan.fingerprint_bytes()?, expected.0);
        assert_eq!(plan.fingerprint()?, expected.1);
    }
    Ok(())
}
