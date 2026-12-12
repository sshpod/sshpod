//! Builder lifecycle, image naming and lockfile identity at the provider boundary.
use super::{
    regressions::{configuration, set},
    *,
};
use std::time::{Duration, Instant};

const BUILDER: &str = include_str!("../fixtures/compose-feature-builder.sh");
const PODMAN: &str = include_str!("../fixtures/compose-features.sh");

fn events(f: &Fixture) -> String {
    fs::read_to_string(f.0.join("feature-events")).unwrap_or_default()
}

fn replace(source: &str, from: &str, to: &str) -> Result<String> {
    anyhow::ensure!(source.contains(from), "fixture changed: {from}");
    Ok(source.replacen(from, to, 1))
}

fn digest(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

#[test]
fn mixed_case_ids_accept_the_lowercased_resolved_repository() -> Result<()> {
    // The Dev Container CLI's own dependsOn fixture, as `upgrade` writes it.
    let direct = "ghcr.io/codspace/dependson/A:2";
    let dependency = "ghcr.io/codspace/dependson/E";
    let f = fixture()?;
    let mut entries = serde_json::Map::new();
    for (id, repository, digit, metadata) in [
        (
            direct,
            "ghcr.io/codspace/dependson/a",
            '1',
            json!({"id":"A","dependsOn":{dependency:{}}}),
        ),
        (
            dependency,
            "ghcr.io/codspace/dependson/e",
            '2',
            json!({"id":"E"}),
        ),
    ] {
        let resolved = format!("{repository}@{}", digest(digit));
        let depends_on = if id == direct {
            vec![dependency]
        } else {
            vec![]
        };
        entries.insert(
            id.into(),
            json!({"version":"2.0.0","resolved":resolved,"integrity":digest(digit),"dependsOn":depends_on}),
        );
        fs::write(
            f.0.join("manifests").join(digit.to_string().repeat(64)),
            serde_json::to_vec(&json!({
                "canonicalId": resolved,
                "manifest": {"annotations": {"dev.containers.metadata": metadata.to_string()}}
            }))?,
        )?;
    }
    fs::write(
        f.0.join(LOCKFILE),
        serde_json::to_vec(&json!({ "features": entries }))?,
    )?;
    let mut config = configuration(&f)?;
    set(&mut config, "features", json!({direct:{}}))?;
    configure(&f, &config)?;
    installed(&f, &[json!({"id":direct}), json!({"id":dependency})])?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert!(events(&f).contains("manifest ghcr.io/codspace/dependson/e@"));
    Ok(())
}

#[test]
fn inspection_failures_are_not_read_as_an_absent_base_image() -> Result<()> {
    let source = replace(
        &replace(
            PODMAN,
            "                test \"$5\" = --\n",
            "                test \"$5\" = --\n                test ! -f \"$HOME/fail-base-inspect\" || exit 125\n",
        )?,
        "*) test \"$3\" = --; test -f \"$HOME/base-present\" ;;",
        "*) test \"$3\" = --; test ! -f \"$HOME/fail-base-exists\" || exit 125; test -f \"$HOME/base-present\" ;;",
    )?;
    for (policy, present, failure) in [
        ("never", true, "fail-base-inspect"),
        ("missing", true, "fail-base-inspect"),
        ("never", false, "fail-base-exists"),
        ("missing", false, "fail-base-exists"),
    ] {
        let f = fixture()?;
        script(&f.0.join("custom podman"), &source)?;
        model(&f, &json!({"image":"alpine","pull_policy":policy}))?;
        if !present {
            fs::remove_file(f.0.join("base-present"))?;
        }
        fs::write(f.0.join(failure), "")?;
        let output = workspace_command(&f, "local", "up", &[])?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{policy} {failure}");
        assert!(
            error.contains("cannot inspect the Compose Feature base image"),
            "{error}"
        );
        assert!(!error.contains("must already exist locally"), "{error}");
        assert!(!events(&f).contains("pull"), "{policy} {failure}");
        assert!(!f.0.join("compose-up-args").exists());
    }
    Ok(())
}

#[test]
fn delete_skips_untag_when_the_private_tag_is_already_absent() -> Result<()> {
    let f = fixture()?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let untags = events(&f).matches("untag\n").count();
    fs::write(f.0.join("feature-tags"), "")?;
    // An attempted untag would fail the delete.
    fs::write(f.0.join("fail-untag"), "")?;
    succeeded(workspace_command(&f, "local", "delete", &[])?)?;
    assert_eq!(events(&f).matches("untag\n").count(), untags);
    Ok(())
}

#[test]
fn builder_prerequisites_are_checked_before_any_manifest_fetch() -> Result<()> {
    let f = fixture()?;
    script(
        &f.0.join("devcontainer"),
        &replace(BUILDER, "--version) echo 0.92.0", "--version) echo 0.91.0")?,
    )?;
    denied(&f, "0.92.0 or later")?;
    assert!(!events(&f).contains("manifest"), "{}", events(&f));
    let f = fixture()?;
    script(
        &f.0.join("custom podman"),
        &replace(
            PODMAN,
            "'buildx version') echo buildx ;;",
            "'buildx version') exit 125 ;;",
        )?,
    )?;
    denied(&f, "buildx")?;
    assert!(!events(&f).contains("manifest"), "{}", events(&f));
    Ok(())
}

#[test]
fn builder_requires_a_fifo_and_either_session_launcher() -> Result<()> {
    use super::super::provider_fixture;

    for (hidden, hide_perl, missing) in [
        ("setsid", true, Some("setsid and perl")),
        ("mkfifo", false, Some("mkfifo")),
        ("setsid", false, None),
    ] {
        let f = fixture()?;
        if missing.is_some() {
            // The first lockfile read hashes it for the workspace fingerprint.
            script(
                &f.0.join("sha256sum"),
                "#!/bin/sh\ntouch \"$HOME/hashed\"\nexit 99\n",
            )?;
        }
        let filtered = provider_fixture::path_without(&f, hidden)?;
        if hide_perl {
            fs::remove_file(f.0.join("without-setsid/perl"))?;
        }
        // Keep the simulated provider's GNU utilities on macOS.
        let path = provider_fixture::path(&f).replace("/usr/bin:/bin", &filtered);
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(["up", "demo", "--provider", "local"])
            .env("PATH", path)
            .output()?;
        if let Some(missing) = missing {
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{error}");
            assert!(
                error.contains("needs mkfifo and either setsid or perl"),
                "{error}"
            );
            assert!(
                error.contains(&format!("which lacks: {missing}")),
                "{error}"
            );
            assert!(!events(&f).contains("manifest"), "{}", events(&f));
            assert!(!f.0.join("hashed").exists());
            assert!(!f.0.join("compose-up-args").exists());
        } else {
            succeeded(output)?;
            assert!(events(&f).lines().any(|event| event == "build"));
        }
    }
    Ok(())
}

#[test]
fn the_built_image_is_named_before_its_build_tag_is_removed() -> Result<()> {
    let f = fixture()?;
    // Podman removes an image when its last tag is removed, as a prune would.
    script(
        &f.0.join("custom podman"),
        &replace(
            PODMAN,
            "        echo untag >> \"$HOME/feature-events\"\n",
            "        echo untag >> \"$HOME/feature-events\"\n        test -s \"$HOME/feature-tags\" || rm -f \"$HOME/feature-present\"\n",
        )?,
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let events = events(&f);
    let position = |event: &str| events.lines().position(|line| line == event);
    let tag = position("tag").context("private tag")?;
    let untag = position("untag").context("build tag removal")?;
    assert!(tag < untag, "{events}");
    assert!(f.0.join("feature-present").exists());
    Ok(())
}

#[test]
fn equal_declarations_accept_a_record_for_each_declaration() -> Result<()> {
    let other = "ghcr.io/example/tool:1.0";
    let manifest = json!({"id":"tool"});
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(&mut config, "features", json!({FEATURE:{}, other:{}}))?;
    configure(&f, &config)?;
    lock(
        &f,
        &[(FEATURE, '1', manifest.clone()), (other, '1', manifest)],
    )?;
    installed(&f, &[json!({"id":FEATURE}), json!({"id":other})])?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    Ok(())
}

#[test]
fn an_expired_build_stops_a_term_ignoring_builder_and_leaves_no_state() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        script(
            &f.0.join("devcontainer"),
            &replace(
                BUILDER,
                "    build)\n",
                "    build)\n        printf '%s' \"$TMPDIR\" > \"$HOME/build-directory\"\n        trap '' TERM\n        sleep 30\n        echo late >> \"$HOME/feature-tags\"\n        exit 0\n",
            )?,
        )?;
        let start = Instant::now();
        let output = f
            .command(provider)
            .current_dir(f.0.join("project"))
            .args(["up", "demo", "--provider", provider])
            .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
            .output()?;
        assert!(start.elapsed() < Duration::from_secs(20), "{provider}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{provider}");
        assert!(error.contains("Feature build timed out"), "{error}");
        let directory = fs::read_to_string(f.0.join("build-directory"))?;
        assert!(
            !std::path::Path::new(&directory).exists(),
            "{provider}: {directory}"
        );
        assert_eq!(
            fs::read_to_string(f.0.join("feature-tags"))?,
            "",
            "{provider}"
        );
        assert!(!f.0.join("compose-up-args").exists());
    }
    Ok(())
}

#[test]
fn a_lockfile_replaced_after_verification_never_reaches_the_builder() -> Result<()> {
    let lock = "$HOME/project/.devcontainer/devcontainer-lock.json";
    for replacement in [
        format!("printf '{{\"features\":{{}}}}' > \"{lock}\""),
        format!("cp \"{lock}\" \"{lock}.copy\" && rm \"{lock}\" && ln -s devcontainer-lock.json.copy \"{lock}\""),
        "mv \"$HOME/project/.devcontainer\" \"$HOME/project/real\" && ln -s real \"$HOME/project/.devcontainer\" && printf '{}' > \"$HOME/project/real/devcontainer-lock.json\"".to_owned(),
    ] {
        let f = fixture()?;
        fs::write(f.0.join("replace-lock"), &replacement)?;
        script(
            &f.0.join("devcontainer"),
            &replace(
                BUILDER,
                "        echo \"manifest $4\" >> \"$HOME/feature-events\"\n",
                "        echo \"manifest $4\" >> \"$HOME/feature-events\"\n        sh \"$HOME/replace-lock\"\n",
            )?,
        )?;
        denied(&f, "staging failed")?;
        assert!(!events(&f).contains("build"), "{replacement}");
        assert_eq!(fs::read_to_string(f.0.join("feature-tags"))?, "");
    }
    Ok(())
}
