use super::*;
use crate::devcontainer::{ConfigOrigin, normalize_runtime, parse_bytes};

#[test]
fn raw_requests_are_identical_before_resolution_and_do_not_grant_other_settings() -> Result<()> {
    let config = parse_bytes(
        ConfigOrigin::from_path("config.json".into(), None),
        br#"{"image":"base","runArgs":["--shm-size=${localEnv:SHM}","--network=host","--cap-add=NET_RAW","--security-opt=label=disable"]}"#,
    )?.validate()?;
    let template = normalize_runtime(&config).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let resolved = template
        .resolve_with(|_| Ok("1g".into()))
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let expected = grants(&[
        "raw-run-args",
        "host-network",
        "cap-add:NET_RAW",
        "selinux-label-disable",
    ])?;
    for request in [
        RuntimeRequest::from(&template),
        RuntimeRequest::from(&resolved),
    ] {
        assert_eq!(request.settings, expected);
        let error = approval(&["raw-run-args"], &[], ApprovalCommand::Create)?
            .check(&request)
            .err()
            .context("missing independent grants")?;
        let ApprovalError::Missing { settings, .. } = error else {
            anyhow::bail!("missing approval expected");
        };
        assert_eq!(
            settings,
            grants(&["host-network", "cap-add:NET_RAW", "selinux-label-disable"])?
        );
        assert_eq!(
            approval(
                &["raw-run-args"],
                &["host-network", "cap-add:NET_RAW", "selinux-label-disable"],
                ApprovalCommand::Create
            )?
            .check(&request)?,
            expected
        );
    }
    Ok(())
}
