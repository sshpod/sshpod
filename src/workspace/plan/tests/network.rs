use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn host_network_has_a_canonical_appended_fingerprint_and_preserves_absent_baseline() -> Result<()> {
    let absent = fingerprint(&json!({}))?;
    assert_eq!(
        absent.1,
        "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b"
    );
    let host = fingerprint(&json!({"runArgs":["--network=host"]}))?;
    assert_eq!(
        host.1,
        "v1:a78faef30ee4eaacd12b32dd0cf69b2ab023557f6d758179ad3b2a76c093626e"
    );
    assert_eq!(fingerprint(&json!({"runArgs":["--network","host"]}))?, host);
    assert!(String::from_utf8(host.0)?.ends_with(r#","network_mode":"host"}"#));
    let combined = fingerprint(&json!({
        "runArgs":["--network=host"], "securityOpt":["label=disable"], "capAdd":["NET_RAW"]
    }))?;
    assert!(String::from_utf8(combined.0)?.ends_with(
        r#","security_options":["label=disable"],"cap_add":["NET_RAW"],"network_mode":"host"}"#
    ));
    Ok(())
}
