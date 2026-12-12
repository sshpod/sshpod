use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{AppPortError, integral_literal, normalize};
use crate::devcontainer::{
    ConfigOrigin, DevContainerError, OneOrMany, error::RuntimeErrorKind, parse_bytes, port::AppPort,
};

fn ports(value: Value) -> Result<OneOrMany<AppPort>> {
    Ok(serde_json::from_value(value)?)
}

fn spellings(value: Value) -> Result<Vec<String>> {
    let mappings = normalize(&ports(value)?).map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    Ok(mappings.iter().map(ToString::to_string).collect())
}

fn rejection(value: &Value) -> Result<(AppPortError, String)> {
    let errors = normalize(&ports(value.clone())?)
        .err()
        .with_context(|| format!("{value} must be rejected"))?;
    let error = errors.first().context("diagnostic")?;
    let RuntimeErrorKind::AppPort(kind) = error.kind else {
        anyhow::bail!("{value} produced {error}");
    };
    Ok((kind, error.to_string()))
}

#[test]
fn accepts_numbers_pairs_ranges_and_optional_loopback_and_tcp() -> Result<()> {
    for (value, expected) in [
        (json!(8080), "127.0.0.1:8080:8080/tcp"),
        (json!(1), "127.0.0.1:1:1/tcp"),
        (json!(65535), "127.0.0.1:65535:65535/tcp"),
        (json!("8080:80"), "127.0.0.1:8080:80/tcp"),
        (json!("8080:80/tcp"), "127.0.0.1:8080:80/tcp"),
        (json!("127.0.0.1:8080:80"), "127.0.0.1:8080:80/tcp"),
        (json!("127.0.0.1:8080:80/tcp"), "127.0.0.1:8080:80/tcp"),
        (
            json!("8000-8002:9000-9002"),
            "127.0.0.1:8000-8002:9000-9002/tcp",
        ),
        (json!("80-80:81-81"), "127.0.0.1:80:81/tcp"),
    ] {
        assert_eq!(spellings(json!([value.clone()]))?, [expected], "{value}");
        assert_eq!(spellings(value.clone())?, [expected], "{value}");
    }
    Ok(())
}

#[test]
fn equivalent_spellings_deduplicate_and_order_is_canonical() -> Result<()> {
    assert_eq!(
        spellings(json!([8080, "8080:8080", "127.0.0.1:8080:8080/tcp"]))?,
        ["127.0.0.1:8080:8080/tcp"]
    );
    assert_eq!(
        spellings(json!(["9000:90", 8080]))?,
        spellings(json!([8080, "9000:90"]))?
    );
    assert_eq!(spellings(json!([]))?, [] as [&str; 0]);
    Ok(())
}

#[test]
fn rejects_each_unsupported_or_malformed_spelling_with_its_reason() -> Result<()> {
    use AppPortError::{
        BareString, BindAddress, Descending, LeadingZero, NotInteger, OutOfRange, Protocol,
        RangeWidth, Syntax, Variable,
    };
    for (value, expected) in [
        (json!(8080.0), NotInteger),
        (json!(1e3), NotInteger),
        (json!(-1), OutOfRange),
        (json!(0), OutOfRange),
        (json!(65536), OutOfRange),
        (json!("80"), BareString),
        (json!("8000-8002"), BareString),
        (json!("+80:80"), Syntax),
        (json!("80:+80"), Syntax),
        (json!("080:80"), LeadingZero),
        (json!("80:080"), LeadingZero),
        (json!("8080.0:80"), Syntax),
        (json!("1e3:80"), Syntax),
        (json!("-1:80"), Syntax),
        (json!("0:80"), OutOfRange),
        (json!("65536:80"), OutOfRange),
        (json!("123456:80"), OutOfRange),
        (json!("80/udp"), Protocol),
        (json!("80/TCP"), Protocol),
        (json!("80:80/udp"), Protocol),
        (json!("80:80/"), Protocol),
        (json!("80:"), Syntax),
        (json!(":80"), Syntax),
        (json!(""), Syntax),
        (json!("a:b:c"), Syntax),
        (json!(" 80:80"), Syntax),
        (json!("80 :80"), Syntax),
        (json!("\u{0668}\u{0660}:80"), Syntax),
        (json!("80-70:80-70"), Descending),
        (json!("65535-65537:1-3"), OutOfRange),
        (json!("8000-8002:9000"), RangeWidth),
        (json!("8000-8002:9000-9003"), RangeWidth),
        (json!("1-2-3:1-2"), Syntax),
        (json!("0.0.0.0:80:80"), BindAddress),
        (json!(":80:80"), BindAddress),
        (json!("::1:80:80"), BindAddress),
        (json!("[::1]:80:80"), BindAddress),
        (json!("localhost:80:80"), BindAddress),
        (json!("${localEnv:PORT}:80"), Variable),
        (json!("8080:${containerEnv:PORT}"), Variable),
    ] {
        assert_eq!(rejection(&value)?.0, expected, "{value}");
    }
    let (_, message) = rejection(&json!("80"))?;
    assert!(message.contains("write host:container"), "{message}");
    let (_, message) = rejection(&json!("0.0.0.0:80:80"))?;
    assert!(message.contains("fixed to 127.0.0.1"), "{message}");
    Ok(())
}

#[test]
fn diagnostics_keep_the_scalar_or_array_path() -> Result<()> {
    assert!(rejection(&json!("80"))?.1.starts_with("/appPort \"80\": "));
    assert!(
        rejection(&json!([8080, "80"]))?
            .1
            .starts_with("/appPort/1 \"80\": ")
    );
    Ok(())
}

#[test]
fn overlapping_host_ports_conflict_but_identical_mappings_do_not() -> Result<()> {
    for value in [
        json!([8080, "8080:80"]),
        json!(["8000-8010:9000-9010", "8005:80"]),
        json!(["8005:80", "8000-8010:9000-9010"]),
    ] {
        let (kind, message) = rejection(&value)?;
        assert_eq!(kind, AppPortError::Conflict { first: 0 }, "{value}");
        assert!(message.starts_with("/appPort/1 "), "{message}");
    }
    assert_eq!(
        spellings(json!(["8080:80", "8081:80"]))?,
        ["127.0.0.1:8080:80/tcp", "127.0.0.1:8081:80/tcp"]
    );
    Ok(())
}

#[test]
fn bounds_the_number_of_entries() -> Result<()> {
    let entries = |count: u16| Value::from((1..=count).map(Value::from).collect::<Vec<_>>());
    assert_eq!(spellings(entries(128))?.len(), 128);
    let (kind, message) = rejection(&entries(129))?;
    assert_eq!(kind, AppPortError::TooMany);
    assert!(message.starts_with("/appPort: "), "{message}");
    Ok(())
}

#[test]
fn bounds_the_total_number_of_published_ports() -> Result<()> {
    assert_eq!(spellings(json!("1000-1255:2000-2255"))?.len(), 1);
    assert_eq!(
        spellings(json!(["1000-1199:2000-2199", "3000-3055:4000-4055"]))?.len(),
        2
    );
    for value in [
        json!("1000-1256:2000-2256"),
        json!("1-65535:1-65535"),
        json!(["1000-1199:2000-2199", "3000-3056:4000-4056"]),
        json!(["1000-1199:2000-2199", 8080, "3000-3055:4000-4055"]),
    ] {
        let (kind, message) = rejection(&value)?;
        assert_eq!(kind, AppPortError::TooManyPorts, "{value}");
        assert!(message.starts_with("/appPort: "), "{message}");
        assert!(message.contains("at most 256 ports"), "{message}");
    }
    // Identical duplicates are dropped before counting.
    assert_eq!(
        spellings(json!(["1000-1255:2000-2255", "1000-1255:2000-2255"]))?.len(),
        1
    );
    Ok(())
}

#[test]
fn number_literals_are_integral_only_when_no_fraction_survives_the_exponent() {
    for (literal, integral) in [
        ("80", true),
        ("-80", true),
        ("80.0", true),
        ("80.000", true),
        ("1e3", true),
        ("1E+3", true),
        ("1.5e1", true),
        ("0.08e3", true),
        ("99999999999999999999", true),
        ("1e300", true),
        ("1e99999999999999999999", true),
        ("0e-5", true),
        ("0.0", true),
        ("80.000000000000001", false),
        ("80.5", false),
        ("-0.5", false),
        ("1.25e1", false),
        ("8e-1", false),
        ("80e-1", true),
        ("85e-1", false),
        ("1e-99999999999999999999", false),
    ] {
        assert_eq!(integral_literal(literal), integral, "{literal}");
    }
}

/// Parse, validate, and normalize a raw `appPort` value.
fn pipeline(app_port: &str) -> Result<Result<Vec<String>, AppPortError>> {
    let document = format!(r#"{{"image":"base","appPort":{app_port}}}"#);
    let config = parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        document.as_bytes(),
    )?
    .validate()?;
    Ok(match normalize(&config.ports.app) {
        Ok(mappings) => Ok(mappings.iter().map(ToString::to_string).collect()),
        Err(errors) => {
            let error = errors.first().context("diagnostic")?;
            let RuntimeErrorKind::AppPort(kind) = error.kind else {
                anyhow::bail!("{app_port} produced {error}");
            };
            Err(kind)
        }
    })
}

#[test]
fn raw_numbers_reach_the_runtime_grammar_with_their_reason() -> Result<()> {
    for (value, expected) in [
        ("8080.0", AppPortError::NotInteger),
        ("1e3", AppPortError::NotInteger),
        ("80.0", AppPortError::NotInteger),
        ("[8080, 1e3]", AppPortError::NotInteger),
        ("99999999999999999999", AppPortError::OutOfRange),
        ("-99999999999999999999", AppPortError::OutOfRange),
        ("1e300", AppPortError::OutOfRange),
        ("1e309", AppPortError::OutOfRange),
        ("[80, 1e309]", AppPortError::OutOfRange),
        ("[80, 1e300]", AppPortError::OutOfRange),
        ("65536.0", AppPortError::OutOfRange),
        ("0.0", AppPortError::OutOfRange),
    ] {
        assert_eq!(pipeline(value)?, Err(expected), "{value}");
    }
    for value in ["9".repeat(310), format!("[80, {}]", "9".repeat(310))] {
        assert_eq!(pipeline(&value)?, Err(AppPortError::OutOfRange));
    }
    assert_eq!(
        pipeline("8080")?,
        Ok(vec!["127.0.0.1:8080:8080/tcp".to_owned()])
    );
    Ok(())
}

#[test]
fn long_elements_are_truncated_in_diagnostics() -> Result<()> {
    let (_, message) = rejection(&json!(format!("{}:80", "9".repeat(5000))))?;
    assert!(message.len() < 300, "{message}");
    Ok(())
}

fn validated(app_port: &str) -> Result<DevContainerError> {
    let document = format!(r#"{{"image":"base","appPort":{app_port}}}"#);
    parse_bytes(
        ConfigOrigin::from_path("devcontainer.json".into(), None),
        document.as_bytes(),
    )
    .and_then(|parsed| Ok(parsed.validate()?))
    .err()
    .with_context(|| format!("{app_port} must fail at the schema boundary"))
}

#[test]
fn null_and_fractional_numbers_fail_at_the_schema_boundary_with_their_path() -> Result<()> {
    for (value, path) in [
        ("8080.5", "/appPort"),
        ("[80, 8080.5]", "/appPort/1"),
        ("-0.5", "/appPort"),
        // The fraction is below f64 precision, so only the literal shows it.
        ("80.000000000000001", "/appPort"),
        ("[8080, 80.000000000000001]", "/appPort/1"),
        ("[80, /*c*/ 80.000000000000001]", "/appPort/1"),
        ("[80.000000000000001, 80.0]", "/appPort/0"),
    ] {
        let document = format!(r#"{{"image":"base","appPort":{value}}}"#);
        let parsed = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            document.as_bytes(),
        )?;
        let errors = parsed.validate().err().context("validation")?;
        let paths: Vec<_> = errors
            .issues
            .iter()
            .map(|issue| issue.path.as_str())
            .collect();
        assert_eq!(paths, [path], "{value}");
    }
    for (value, path) in [
        ("null", Some("/appPort: ")),
        ("[null]", Some("/appPort/0: ")),
        ("[8080, null]", Some("/appPort/1: ")),
        ("[8080, \"80:80\", null, 81]", Some("/appPort/2: ")),
        ("[[80]]", Some("/appPort/0: ")),
        ("true", None),
    ] {
        let error = validated(value)?;
        assert!(
            matches!(error, DevContainerError::Parse { .. }),
            "{value}: {error}"
        );
        if let Some(path) = path {
            assert!(error.to_string().contains(path), "{value}: {error}");
        }
        if value.contains("null") {
            assert!(error.to_string().contains("not null"), "{value}: {error}");
        }
    }
    Ok(())
}

#[test]
fn duplicate_app_port_keys_and_objects_cannot_replace_numeric_literals() {
    for document in [
        r#"{"image":"base","appPort":80,"appPort":81}"#,
        r#"{"image":"base","appPort":[80, /*c*/ 80.000000000000001],"appPort":81}"#,
        r#"{"image":"base","appPort":{"$sshpod::NumberLiteral":"80"}}"#,
        r#"{"image":"base","appPort":[{"$sshpod::NumberLiteral":"80"}]}"#,
    ] {
        let result = parse_bytes(
            ConfigOrigin::from_path("devcontainer.json".into(), None),
            document.as_bytes(),
        );
        assert!(
            matches!(result, Err(DevContainerError::Parse { .. })),
            "{document}: {result:?}"
        );
    }
    assert!(serde_json::from_value::<AppPort>(json!({"$sshpod::NumberLiteral":"80"})).is_err());
}
