use super::*;

#[test]
fn check_reports_forbidden_properties_once_and_keeps_other_unsupported_entries() -> Result<()> {
    for (properties, expected) in [
        (
            json!({"privileged":true}),
            vec![
                "Unsupported: /privileged \"true\": runtime setting \"privileged\" is always rejected; approval cannot enable it.",
            ],
        ),
        (
            json!({"capAdd":["SYS_ADMIN"]}),
            vec![
                "Unsupported: /capAdd/0 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
            ],
        ),
        (
            json!({"capAdd":["SYS_ADMIN", "NET_RAW"], "securityOpt":["label=disable"]}),
            vec![
                "Unsupported: /capAdd/0 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
            ],
        ),
    ] {
        let f = namespace_fixture(json!([]))?;
        let mut document = json!({"image":"base"});
        document
            .as_object_mut()
            .context("document")?
            .extend(properties.as_object().context("properties")?.clone());
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(&document)?,
        )?;
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .arg("check")
            .output()?;
        assert!(!output.status.success());
        let stdout = String::from_utf8(output.stdout)?;
        assert!(!stdout.contains("Requires approval:"), "{stdout}");
        assert_eq!(
            stdout
                .lines()
                .filter(|line| line.starts_with("Unsupported:"))
                .collect::<Vec<_>>(),
            expected,
            "{stdout}"
        );
    }
    Ok(())
}

#[test]
fn check_reports_all_mixed_property_and_run_args_diagnostics() -> Result<()> {
    let f = namespace_fixture(json!([]))?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        serde_json::to_vec(&json!({
            "image":"base",
            "privileged":true,
            "capAdd":["ALL", "SYS_ADMIN"],
            "runArgs":[
                "--privileged=false", "--cap-add", "SYS_ADMIN", "--unknown", "--userns",
                "--security-opt=${localEnv:OPTION:SECRET_DEFAULT}",
                "--security-opt", "${containerEnv:OPTION:SECRET_DEFAULT}"
            ]
        }))?,
    )?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(!stdout.contains("SECRET_DEFAULT"), "{stdout}");
    assert!(!String::from_utf8(output.stderr)?.contains("SECRET_DEFAULT"));
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.starts_with("Unsupported:"))
            .collect::<Vec<_>>(),
        [
            "Unsupported: /privileged \"true\": runtime setting \"privileged\" is always rejected; approval cannot enable it.",
            "Unsupported: /capAdd/0 \"ALL\": runtime setting \"cap-add:ALL\" is always rejected; approval cannot enable it.",
            "Unsupported: /capAdd/1 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
            "Unsupported: runArgs[0] \"--privileged=false\": runtime setting \"privileged\" is always rejected; approval cannot enable it.",
            "Unsupported: runArgs[2] \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
            "Unsupported: runArgs[3] \"--unknown\": unknown runtime option",
            "Unsupported: runArgs[4] \"--userns\": missing value for \"--userns\"",
            "Unsupported: runArgs[5] \"--security-opt=${localEnv:OPTION:\u{2026}}\": unsupported security option; expected label=disable, no-new-privileges, seccomp=unconfined, or apparmor=unconfined",
            "Unsupported: runArgs[7] \"${containerEnv:OPTION:\u{2026}}\": unsupported security option; expected label=disable, no-new-privileges, seccomp=unconfined, or apparmor=unconfined",
        ],
        "{stdout}"
    );
    Ok(())
}

#[test]
fn check_names_the_missing_provider() -> Result<()> {
    let f = namespace_fixture(json!([]))?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .args(["check", "--provider", "missing"])
        .output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("provider \"missing\" does not exist"),
        "{stderr}"
    );
    assert!(!f.0.join("operations").exists());
    Ok(())
}
