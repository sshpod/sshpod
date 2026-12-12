//! Compose Feature builds require a frozen, digest-pinned lockfile.
use super::{
    regressions::{configuration, set},
    *,
};

const GUIDANCE: &str = "require a complete frozen lockfile";

fn events(f: &Fixture) -> String {
    fs::read_to_string(f.0.join("feature-events")).unwrap_or_default()
}

fn digest(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

#[test]
fn incomplete_or_unpinned_lockfiles_are_rejected_before_any_fetch_pull_or_build() -> Result<()> {
    let pinned = |resolved: String, integrity: String| json!({"features":{FEATURE:{"version":"1.0.0","resolved":resolved,"integrity":integrity}}});
    let resolved = format!("ghcr.io/example/tool@{}", digest('1'));
    for lockfile in [
        None,
        Some(json!("not an object")),
        Some(json!({"features":{}})),
        Some(json!({"features":{FEATURE:{"resolved":resolved}}})),
        Some(pinned("ghcr.io/example/tool:1".into(), digest('1'))),
        Some(pinned(resolved.clone(), digest('2'))),
        Some(pinned(
            format!("ghcr.io/example/other@{}", digest('1')),
            digest('1'),
        )),
        Some(pinned(
            "ghcr.io/example/tool@sha256:abc".into(),
            "sha256:abc".into(),
        )),
        Some(pinned(
            format!("ghcr.io/example/tool@{}", digest('A')),
            digest('A'),
        )),
        Some(
            json!({"features":{FEATURE:{"resolved":resolved,"integrity":digest('1'),"dependsOn":[DEPENDENCY]}}}),
        ),
    ] {
        let f = fixture()?;
        model(&f, &json!({"image":"alpine","pull_policy":"always"}))?;
        match &lockfile {
            Some(contents) => fs::write(f.0.join(LOCKFILE), serde_json::to_vec(contents)?)?,
            None => fs::remove_file(f.0.join(LOCKFILE))?,
        }
        denied(&f, GUIDANCE)?;
        assert_eq!(events(&f), "", "{lockfile:?}");
    }
    Ok(())
}

#[test]
fn every_transitive_dependency_needs_a_matching_locked_entry() -> Result<()> {
    // The manifest declares a dependency the lockfile does not record, and the
    // lockfile records a dependency the manifest does not declare.
    for (manifest, locked) in [
        (json!({"id":"tool","dependsOn":{DEPENDENCY:{}}}), json!([])),
        (json!({"id":"tool"}), json!([DEPENDENCY])),
    ] {
        let f = fixture()?;
        let resolved = format!("ghcr.io/example/tool@{}", digest('1'));
        lock(
            &f,
            &[
                (FEATURE, '1', manifest),
                (DEPENDENCY, '2', json!({"id":"dependency"})),
            ],
        )?;
        let mut contents: Value = serde_json::from_slice(&fs::read(f.0.join(LOCKFILE))?)?;
        *contents
            .pointer_mut(&format!(
                "/features/{}/dependsOn",
                FEATURE.replace('/', "~1")
            ))
            .context("dependsOn")? = locked;
        assert_eq!(
            contents
                .pointer(&format!(
                    "/features/{}/resolved",
                    FEATURE.replace('/', "~1")
                ))
                .and_then(Value::as_str),
            Some(resolved.as_str())
        );
        fs::write(f.0.join(LOCKFILE), serde_json::to_vec(&contents)?)?;
        denied(&f, GUIDANCE)?;
        assert!(!events(&f).contains("build"));
    }
    // A local Feature may not depend on an unlocked OCI Feature either.
    let f = fixture()?;
    let local = f.0.join("project/.devcontainer/local");
    fs::create_dir(&local)?;
    fs::write(
        local.join("devcontainer-feature.json"),
        json!({"id":"local","dependsOn":{DEPENDENCY:{}}}).to_string(),
    )?;
    fs::write(local.join("install.sh"), "exit 0\n")?;
    let mut config = configuration(&f)?;
    set(&mut config, "features", json!({"./local":{}}))?;
    configure(&f, &config)?;
    lock(&f, &[])?;
    denied(&f, GUIDANCE)?;
    Ok(())
}

#[test]
fn locked_manifests_are_fetched_only_by_digest_and_must_match_the_lockfile() -> Result<()> {
    let f = fixture()?;
    lock(
        &f,
        &[
            (
                FEATURE,
                '1',
                json!({"id":"tool","dependsOn":{DEPENDENCY:{}}}),
            ),
            (DEPENDENCY, '2', json!({"id":"dependency"})),
        ],
    )?;
    installed(&f, &[json!({"id":FEATURE}), json!({"id":DEPENDENCY})])?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let fetched = events(&f)
        .lines()
        .filter_map(|event| event.strip_prefix("manifest "))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        fetched,
        [
            format!("ghcr.io/example/tool@{}", digest('1')),
            format!("ghcr.io/example/dependency@{}", digest('2')),
        ]
    );
    let f = fixture()?;
    fs::write(
        f.0.join("manifests").join("1".repeat(64)),
        serde_json::to_vec(
            &json!({"canonicalId":format!("ghcr.io/example/tool@{}", digest('9')),"manifest":{"annotations":{"dev.containers.metadata":"{}"}}}),
        )?,
    )?;
    denied(&f, "does not match lockfile")?;
    assert!(!events(&f).contains("build"));
    let f = fixture()?;
    fs::write(
        f.0.join("manifests").join("1".repeat(64)),
        "private-property-value",
    )?;
    script(
        &f.0.join("devcontainer"),
        &include_str!("../fixtures/compose-feature-builder.sh").replace(
            "cat \"$HOME/manifests/${4##*@sha256:}\"",
            "cat \"$HOME/manifests/${4##*@sha256:}\" >&2; exit 9",
        ),
    )?;
    let output = workspace_command(&f, "local", "up", &[])?;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        error.contains("cannot read locked Feature manifest"),
        "{error}"
    );
    assert!(!error.contains(SECRET), "{error}");
    Ok(())
}

#[test]
fn a_feature_published_without_metadata_fails_clearly_before_any_pull_or_build() -> Result<()> {
    // Published Features may carry only a package-type annotation.
    let f = fixture()?;
    model(&f, &json!({"image":"alpine","pull_policy":"always"}))?;
    fs::write(
        f.0.join("manifests").join("1".repeat(64)),
        serde_json::to_vec(&json!({
            "canonicalId": format!("ghcr.io/example/tool@{}", digest('1')),
            "manifest": {"annotations": {"com.github.package.type": "devcontainer_feature"}}
        }))?,
    )?;
    denied(
        &f,
        &format!(
            "Feature \"{FEATURE}\" is published without the dev.containers.metadata manifest annotation"
        ),
    )?;
    // Only the digest-pinned manifest was fetched: no pull, tag, or build.
    assert_eq!(
        events(&f),
        format!("manifest ghcr.io/example/tool@{}\n", digest('1'))
    );
    Ok(())
}

#[test]
fn tarball_and_shorthand_features_are_rejected() -> Result<()> {
    for reference in [
        "https://example.invalid/features/tool.tgz",
        "example/features/tool@v1",
    ] {
        let f = fixture()?;
        let mut config = configuration(&f)?;
        set(&mut config, "features", json!({reference:{}}))?;
        configure(&f, &config)?;
        denied(&f, "fully qualified OCI reference")?;
        assert_eq!(events(&f), "");
    }
    Ok(())
}

#[test]
fn a_build_that_changes_the_frozen_lockfile_fails_before_startup() -> Result<()> {
    let f = fixture()?;
    fs::write(f.0.join("update-lock"), r#"{"features":{}}"#)?;
    denied(&f, "Feature build failed")?;
    assert_eq!(fs::read_to_string(f.0.join("feature-tags"))?, "");
    Ok(())
}

#[test]
fn legacy_build_arguments_are_rejected_in_local_and_oci_manifests() -> Result<()> {
    let manifest = json!({"id":"tool","buildArg":"_REMOTE_USER"});
    let f = fixture()?;
    lock(&f, &[(FEATURE, '1', manifest.clone())])?;
    denied(&f, "legacy buildArg")?;
    assert!(!events(&f).contains("build"));
    let f = fixture()?;
    let local = f.0.join("project/.devcontainer/local");
    fs::create_dir(&local)?;
    fs::write(
        local.join("devcontainer-feature.json"),
        manifest.to_string(),
    )?;
    fs::write(local.join("install.sh"), "exit 0\n")?;
    let mut config = configuration(&f)?;
    set(&mut config, "features", json!({"./local":{}}))?;
    configure(&f, &config)?;
    lock(&f, &[])?;
    denied(&f, "legacy buildArg")?;
    assert!(!f.0.join("feature-build-config").exists());
    Ok(())
}
