use super::*;
use crate::devcontainer::{ConfigOrigin, normalize_runtime, parse_bytes};

#[test]
fn classifies_security_options_through_the_creation_adapter() -> Result<()> {
    for (token, expected) in [
        ("label=disable", Some("selinux-label-disable")),
        ("seccomp=unconfined", Some("seccomp-unconfined")),
        ("apparmor=unconfined", Some("apparmor-unconfined")),
        ("no-new-privileges", None),
    ] {
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            &serde_json::to_vec(&serde_json::json!({
                "image":"base", "securityOpt":[token],
                "runArgs":["--userns","${localEnv:NS}"]
            }))?,
        )?
        .validate()?;
        let template =
            normalize_runtime(&config).map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        assert!(template.needs_resolution());
        let resolved = template
            .resolve_with(|_| Ok("keep-id".into()))
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        let expected = grants(&expected.into_iter().collect::<Vec<_>>())?;
        let request = RuntimeRequest::from(&resolved);
        assert_eq!(classify(&request)?, expected);
        assert_eq!(classify(&RuntimeRequest::from(&template))?, expected);
        assert_eq!(
            approval(&[], &[], ApprovalCommand::Create)?
                .check(&request)
                .is_ok(),
            expected.is_empty(),
        );
        let mut approved = approval(&[], &[], ApprovalCommand::Create)?;
        approved.grants = expected.clone();
        assert_eq!(approved.check(&request)?, expected);
    }
    Ok(())
}

#[test]
fn partial_security_grants_report_only_unapproved_relaxations() -> Result<()> {
    let config = parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        br#"{"image":"base","securityOpt":["label=disable","seccomp=unconfined","no-new-privileges"],"runArgs":["--security-opt=apparmor=unconfined"]}"#,
    )?.validate()?;
    let runtime = normalize_runtime(&config)
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?
        .resolve_with(|_| anyhow::bail!("security options must be literal"))
        .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    let request = RuntimeRequest::from(&runtime);
    let partial = approval(
        &["selinux-label-disable"],
        &["seccomp-unconfined"],
        ApprovalCommand::Create,
    )?;
    let ApprovalError::Missing { settings, .. } =
        partial.check(&request).err().context("partial grant")?
    else {
        anyhow::bail!("expected missing approval");
    };
    assert_eq!(settings, grants(&["apparmor-unconfined"])?);
    assert_eq!(
        approval(
            &["selinux-label-disable"],
            &["seccomp-unconfined", "apparmor-unconfined"],
            ApprovalCommand::Create
        )?
        .check(&request)?,
        grants(&[
            "selinux-label-disable",
            "seccomp-unconfined",
            "apparmor-unconfined"
        ])?,
    );
    Ok(())
}
