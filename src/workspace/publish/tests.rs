use anyhow::{Context, Result, anyhow};

use super::{podman_refused, require_own_network};
use crate::devcontainer::{ConfigOrigin, RuntimeOptions, normalize_runtime, parse_bytes};

fn resolved(app_port: &str) -> Result<RuntimeOptions> {
    let document = format!(r#"{{"image":"base","appPort":{app_port}}}"#);
    let config = parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        document.as_bytes(),
    )?
    .validate()?;
    normalize_runtime(&config)
        .map_err(|errors| anyhow!("{errors:?}"))?
        .resolve_with(|value| Ok(value.to_owned()))
        .map_err(|errors| anyhow!("{errors:?}"))
}

#[test]
fn the_resolved_host_network_guard_refuses_only_publishing() -> Result<()> {
    let publishing = resolved("[8080]")?;
    require_own_network(&publishing)?;
    let error = require_own_network(&publishing.with_host_network())
        .err()
        .context("host networking with appPort must be refused")?;
    assert!(
        error
            .to_string()
            .starts_with("/appPort: sshpod cannot publish ports for host-network containers"),
        "{error}"
    );
    require_own_network(&resolved("[]")?.with_host_network())?;
    Ok(())
}

#[test]
fn preparation_and_identity_failures_are_not_podman_refusals() {
    assert!(!podman_refused(&anyhow!(
        "cannot prepare a private environment file"
    )));
    assert!(!podman_refused(&crate::podman::InvalidCreatedId.into()));
}
