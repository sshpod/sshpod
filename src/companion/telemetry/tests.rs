use anyhow::Result;
use serde_json::{Value, json};

use super::*;
use anyhow::Context;

const SNAPSHOT: &str = include_str!("../../../tests/fixtures/companion/health-snapshot.json");

#[test]
fn preserves_the_full_v1_wire_shape() -> Result<()> {
    let snapshot = HealthSnapshot::parse(SNAPSHOT.as_bytes())?;
    assert_eq!(
        serde_json::to_value(&snapshot)?,
        serde_json::from_str::<Value>(SNAPSHOT)?
    );
    let rows = snapshot.rows();
    assert!(rows.contains(&("Memory", "512.0 MiB / 1.0 GiB".into())));
    assert!(rows.contains(&("Disk", "1.0 GiB / 2.0 GiB available".into())));
    assert!(rows.contains(&("Inodes", "512 / 1024 available".into())));
    assert!(rows.contains(&("Health issue", "cgroup (fixture issue)".into())));
    assert!(
        rows.iter()
            .any(|(label, row)| *label == "CPU" && row.contains("quota 50000 µs / 100000 µs"))
    );
    Ok(())
}

#[test]
fn accepts_null_metrics_and_unlimited_resources() -> Result<()> {
    let mut document: Value = serde_json::from_str(SNAPSHOT)?;
    let object = document
        .as_object_mut()
        .context("expected fixture object")?;
    object.insert(
        "memory".into(),
        json!({"current_bytes": 4096, "max_bytes": null, "inactive_file_bytes": null}),
    );
    object.insert(
        "cpu".into(),
        json!({"usage_usec": 1, "quota_usec": null, "period_usec": 100_000}),
    );
    object.insert("disk".into(), Value::Null);
    assert_eq!(
        serde_json::to_value(HealthSnapshot::parse(&serde_json::to_vec(&document)?)?)?,
        document
    );
    let object = document
        .as_object_mut()
        .context("expected fixture object")?;
    for metric in ["memory", "cpu", "disk"] {
        object.insert(metric.into(), Value::Null);
    }
    let snapshot = HealthSnapshot::parse(&serde_json::to_vec(&document)?)?;
    assert!(snapshot.rows().contains(&("Memory", "unavailable".into())));
    assert_eq!(serde_json::to_value(snapshot)?, document);
    Ok(())
}

#[test]
fn accepts_older_samples_without_exposing_raw_charge_as_working_set() -> Result<()> {
    let sample = SNAPSHOT.replace(", \"inactive_file_bytes\": 0", "");
    let snapshot = HealthSnapshot::parse(sample.as_bytes())?;
    assert!(
        snapshot
            .rows()
            .contains(&("Memory", "working set unavailable / 1.0 GiB".into()))
    );
    let value = serde_json::to_value(snapshot)?;
    assert_eq!(
        value
            .pointer("/memory/current_bytes")
            .and_then(Value::as_u64),
        Some(536_870_912)
    );
    assert_eq!(
        value.pointer("/memory/inactive_file_bytes"),
        Some(&Value::Null)
    );
    Ok(())
}

#[test]
fn rejects_wrong_versions_and_invalid_json_fields() -> Result<()> {
    for version in [0, 2] {
        let bytes = SNAPSHOT.replace(
            "\"schema_version\": 1",
            &format!("\"schema_version\": {version}"),
        );
        let error = HealthSnapshot::parse(bytes.as_bytes())
            .err()
            .context("accepted unsupported schema")?;
        assert!(error.to_string().contains("unsupported"));
    }
    for bad in [
        SNAPSHOT.replace(
            "\"schema_version\": 1",
            "\"schema_version\": 1, \"schema_version\": 1",
        ),
        SNAPSHOT.replace(
            "\"quota_usec\": 50000",
            "\"quota_usec\": 50000, \"extra\": 1",
        ),
        SNAPSHOT.replace("\"usage_usec\": 54321", "\"usage_usec\": \"54321\""),
        SNAPSHOT.replace(", \"quota_usec\": 50000", ""),
        SNAPSHOT.replace(
            "\"schema_version\": 1",
            "\"extra\": 0, \"schema_version\": 1",
        ),
        format!("{SNAPSHOT} {{}}"),
        "{\"schema_version\":".to_owned(),
    ] {
        assert!(HealthSnapshot::parse(bad.as_bytes()).is_err(), "{bad}");
    }
    let mut invalid_utf8 = SNAPSHOT.as_bytes().to_vec();
    invalid_utf8.push(0xff);
    assert!(HealthSnapshot::parse(&invalid_utf8).is_err());
    assert!(HealthSnapshot::parse(&vec![b' '; MAX_BYTES + 1]).is_err());
    Ok(())
}

#[test]
fn enforces_timestamp_and_issue_limits() -> Result<()> {
    let base = serde_json::from_str::<Value>(SNAPSHOT)?;
    for (key, invalid) in [
        ("captured_at", json!("")),
        ("captured_at", json!("stamp\u{001b}")),
        ("captured_at", json!("x".repeat(MAX_CAPTURED_AT + 1))),
        (
            "issues",
            json!(vec![
                json!({"metric":"memory","message":"issue"});
                MAX_ISSUES + 1
            ]),
        ),
        (
            "issues",
            json!([{"metric": "m".repeat(MAX_ISSUE_TEXT + 1), "message": "issue"}]),
        ),
        (
            "issues",
            json!([{"metric":"memory", "message": "m".repeat(MAX_ISSUE_TEXT + 1)}]),
        ),
    ] {
        let mut document = base.clone();
        document
            .as_object_mut()
            .context("expected fixture object")?
            .insert(key.into(), invalid);
        assert!(HealthSnapshot::parse(&serde_json::to_vec(&document)?).is_err());
    }
    Ok(())
}
