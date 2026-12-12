use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn host_requirements_never_change_the_fingerprint() -> Result<()> {
    let baseline = fingerprint(&json!({}))?;
    for requirements in [
        json!({}),
        json!({"cpus": 64, "memory": "512gb", "storage": "4tb"}),
        json!({"gpu": true}),
        json!({"gpu": {"cores": 2, "memory": "8gb"}}),
    ] {
        assert_eq!(
            fingerprint(&json!({ "hostRequirements": requirements }))?,
            baseline
        );
    }
    Ok(())
}
