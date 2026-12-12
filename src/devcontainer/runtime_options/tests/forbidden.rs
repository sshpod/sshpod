use super::*;

#[test]
fn rejects_every_privileged_value_before_unknown_option_handling() -> Result<()> {
    for argument in [
        "--privileged",
        "--privileged=true",
        "--privileged=false",
        "--privileged=",
        "--privileged=arbitrary",
        "--privileged=${localEnv:X:SENTINEL}",
    ] {
        let error = first_error(&[argument])?;
        assert_eq!(error.kind, RuntimeErrorKind::Forbidden("privileged"));
        assert!(error.to_string().contains("runArgs[0]"));
        assert!(!error.to_string().contains("SENTINEL"));
    }
    for value in ["true", "false", "anything"] {
        assert_eq!(
            first_error(&["--privileged", value])?.kind,
            RuntimeErrorKind::Forbidden("privileged")
        );
    }
    let oversized = format!("--privileged={}", "x".repeat(8192));
    let error = first_error(&[&oversized])?;
    assert_eq!(error.kind, RuntimeErrorKind::Forbidden("privileged"));
    assert!(error.to_string().len() < 200);
    Ok(())
}

#[test]
fn rejects_forbidden_capabilities_in_both_forms_with_canonical_names() -> Result<()> {
    for (value, canonical) in [
        ("ALL", "cap-add:ALL"),
        ("all", "cap-add:ALL"),
        ("CaP_aLl", "cap-add:ALL"),
        ("SYS_ADMIN", "cap-add:SYS_ADMIN"),
        ("sys_admin", "cap-add:SYS_ADMIN"),
        ("cap_Sys_Admin", "cap-add:SYS_ADMIN"),
        ("SYS_ADMIN,NET_RAW", "cap-add:SYS_ADMIN"),
        ("NET_RAW, \tCaP_sYs_AdMiN\r\n", "cap-add:SYS_ADMIN"),
        ("21", "cap-add:SYS_ADMIN"),
        ("NET_RAW, 21", "cap-add:SYS_ADMIN"),
        (" CAP_ALL ,NET_RAW", "cap-add:ALL"),
    ] {
        let joined = format!("--cap-add={value}");
        for (args, index) in [(vec![joined.as_str()], 0), (vec!["--cap-add", value], 1)] {
            let error = first_error(&args)?;
            assert_eq!(error.kind, RuntimeErrorKind::Forbidden(canonical));
            assert_eq!(error.index, index);
            assert!(error.to_string().contains(&format!(
                "runtime setting {canonical:?} is always rejected; approval cannot enable it."
            )));
        }
    }
    for value in ["unknown", "ＳＹＳ_ADMIN", "SYS_ADMIN;id"] {
        assert_eq!(
            first_error(&[&format!("--cap-add={value}")])?.kind,
            RuntimeErrorKind::InvalidCapability
        );
    }
    Ok(())
}

#[test]
fn forbidden_properties_retain_locations_and_false_is_standard() -> Result<()> {
    let normalize = |document: serde_json::Value| -> Result<_> {
        let config = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            &serde_json::to_vec(&document)?,
        )?
        .validate()?;
        Ok(normalize_runtime(&config))
    };
    let errors = normalize(serde_json::json!({
        "image":"base", "privileged":true, "capAdd":["NET_RAW", "cap_all", "sys_admin"]
    }))?
    .err()
    .context("forbidden properties")?;
    assert_eq!(errors.len(), 3);
    for (error, (location, value, setting)) in errors.iter().zip([
        ("/privileged", "true", "privileged"),
        ("/capAdd/1", "cap_all", "cap-add:ALL"),
        ("/capAdd/2", "sys_admin", "cap-add:SYS_ADMIN"),
    ]) {
        assert_eq!(
            error.to_string(),
            format!(
                "{location} {value:?}: runtime setting {setting:?} is always rejected; approval cannot enable it."
            )
        );
    }
    assert!(normalize(serde_json::json!({"image":"base", "privileged":false}))?.is_ok());
    Ok(())
}
