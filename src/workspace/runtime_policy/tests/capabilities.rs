use super::*;
use crate::devcontainer::{ConfigOrigin, normalize_runtime, parse_bytes};

#[test]
fn explicit_default_and_extra_capabilities_require_grants_in_both_conversions() -> Result<()> {
    for namespace in ["keep-id", "${localEnv:NS}"] {
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            &serde_json::to_vec(&serde_json::json!({
                "image":"base", "capAdd":["cap_chown","NET_RAW"],
                "securityOpt":["label=disable","no-new-privileges"],
                "runArgs":["--cap-add=net_raw","--userns",namespace,"--network=host"]
            }))?,
        )?
        .validate()?;
        let template =
            normalize_runtime(&config).map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        let resolved = template
            .resolve_with(|_| Ok("keep-id".into()))
            .map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
        let expected = grants(&[
            "cap-add:CHOWN",
            "cap-add:NET_RAW",
            "selinux-label-disable",
            "host-network",
        ])?;
        for request in [
            RuntimeRequest::from(&template),
            RuntimeRequest::from(&resolved),
        ] {
            assert_eq!(classify(&request)?, expected);
            let partial = approval(
                &["cap-add:NET_RAW"],
                &["selinux-label-disable"],
                ApprovalCommand::Create,
            )?;
            let error = partial
                .check(&request)
                .err()
                .context("explicit CHOWN needs approval")?;
            assert!(error.to_string().contains("--allow cap-add:CHOWN"));
            assert!(error.to_string().contains("--allow host-network"));
            assert_eq!(
                approval(
                    &["cap-add:CHOWN"],
                    &["cap-add:NET_RAW", "selinux-label-disable", "host-network"],
                    ApprovalCommand::Create
                )?
                .check(&request)?,
                expected
            );
        }
    }
    assert!(classify(&RuntimeRequest::from(&RuntimeOptions::default()))?.is_empty());
    Ok(())
}
