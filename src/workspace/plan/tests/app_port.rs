use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn app_port_appends_to_fingerprints_without_changing_baselines() -> Result<()> {
    let absent = fingerprint(&json!({}))?;
    assert_eq!(fingerprint(&json!({"appPort":[]}))?, absent);
    let published = fingerprint(&json!({"appPort":8080}))?;
    assert_ne!(published.1, absent.1);
    let bytes = String::from_utf8(published.0.clone())?;
    assert!(
        bytes.ends_with(r#","published_ports":["127.0.0.1:8080:8080/tcp"]}"#),
        "{bytes}"
    );
    for equivalent in [
        json!([8080]),
        json!("8080:8080"),
        json!(["127.0.0.1:8080:8080/tcp"]),
        json!([8080, "8080:8080"]),
    ] {
        assert_eq!(fingerprint(&json!({ "appPort": equivalent }))?, published);
    }
    Ok(())
}

#[test]
fn mapping_changes_drift_but_declaration_order_does_not() -> Result<()> {
    let base = fingerprint(&json!({"appPort":[8080, "9000:90"]}))?;
    assert_eq!(fingerprint(&json!({"appPort":["9000:90", 8080]}))?, base);
    for drifted in [
        json!([8080]),
        json!([8080, "9000:91"]),
        json!([8080, "9001:90"]),
        json!([8081, "9000:90"]),
    ] {
        assert_ne!(
            fingerprint(&json!({ "appPort": drifted }))?.1,
            base.1,
            "{drifted}"
        );
    }
    Ok(())
}
