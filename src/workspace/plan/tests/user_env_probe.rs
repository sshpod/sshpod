use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn user_env_probe_never_changes_the_fingerprint() -> Result<()> {
    let baseline = fingerprint(&json!({}))?;
    for mode in [
        "none",
        "loginShell",
        "interactiveShell",
        "loginInteractiveShell",
    ] {
        assert_eq!(fingerprint(&json!({ "userEnvProbe": mode }))?, baseline);
    }
    Ok(())
}
