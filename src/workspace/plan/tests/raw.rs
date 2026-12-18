use super::security_options::fingerprint;
use super::*;
use serde_json::json;

#[test]
fn raw_fingerprint_uses_resolved_spelling_not_the_template() -> Result<()> {
    let document = json!({"image":"base","workspaceMount":"type=bind,source=/src,target=/workspace","runArgs":["--shm-size=${localEnv:SHM}"]});
    let executor = Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    );
    for value in ["1G", "2g"] {
        let project = namespace_project(&document, Some(value))?;
        let plan = CreationPlan::without_restart(
            &executor,
            &project,
            "project",
            PlanPurpose::Create,
            project.runtime_options()?,
        )?;
        assert_eq!(
            plan.fingerprint()?,
            fingerprint(&json!({"runArgs":[format!("--shm-size={value}")]}))?.1
        );
    }
    Ok(())
}

#[test]
fn raw_fingerprints_preserve_absence_and_hash_ordered_spelling_after_network() -> Result<()> {
    let absent = fingerprint(&json!({}))?;
    assert_eq!(
        absent.1,
        "v1:5b43e696ae01ad8183f617bbfc69f4b5410082a9ba741a926bcef0a9b8ba559b"
    );
    assert!(!String::from_utf8(absent.0)?.contains("raw_run_args"));
    let original = fingerprint(&json!({"runArgs":["--shm-size=1g","--cpus=2"]}))?;
    for args in [
        json!(["--shm-size=2g", "--cpus=2"]),
        json!(["--shm-size=1G", "--cpus=2"]),
        json!(["--cpus=2", "--shm-size=1g"]),
        json!(["--shm-size=1g"]),
    ] {
        assert_ne!(fingerprint(&json!({"runArgs":args}))?.1, original.1);
    }
    let indexed = fingerprint(&json!({"runArgs":["--init","--shm-size=1g","--cpus=2"]}))?;
    let property = fingerprint(&json!({"init":true,"runArgs":["--shm-size=1g","--cpus=2"]}))?;
    assert_eq!(indexed, property, "diagnostic indices must not be hashed");
    let network = fingerprint(&json!({"runArgs":["--network=host","--shm-size=1G","--cpus=2"]}))?;
    assert!(
        String::from_utf8(network.0)?
            .ends_with(r#","network_mode":"host","raw_run_args":["--shm-size=1G","--cpus=2"]}"#)
    );
    Ok(())
}
