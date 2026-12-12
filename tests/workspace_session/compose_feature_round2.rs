//! D113 regressions at the provider/build boundary.
use super::{
    regressions::{clear_execution, configuration, set},
    *,
};
use std::time::{Duration, Instant};

fn no_container_execution(f: &Fixture) {
    for path in [
        "project/trace",
        "user-env-probes",
        "exec-args",
        "compose-exec-args",
    ] {
        assert!(!f.0.join(path).exists(), "{path}");
    }
}

fn local(f: &Fixture, manifest: &str) -> Result<()> {
    let directory = f.0.join("project/.devcontainer/group/local");
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("devcontainer-feature.json"), manifest)?;
    fs::write(directory.join("install.sh"), "exit 0\n")?;
    let mut config = configuration(f)?;
    set(&mut config, "features", json!({"./group/local":{}}))?;
    configure(f, &config)?;
    inventory_for(f, &["./group/local"])
}

#[test]
fn replacement_identity_blocks_attach_exec_and_restart_before_container_execution() -> Result<()> {
    for field in ["project", "fingerprint"] {
        for command in ["ssh", "exec", "up"] {
            let f = fixture()?;
            let mut config = configuration(&f)?;
            set(
                &mut config,
                "postAttachCommand",
                json!("echo attach >> trace"),
            )?;
            configure(&f, &config)?;
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
            if command == "up" {
                succeeded(workspace_command(&f, "local", "down", &[])?)?;
            }
            clear_execution(&f)?;
            if field == "project" {
                fs::write(f.0.join("compose-project"), "replacement")?;
            } else {
                script(
                    &f.0.join("compose-runtime"),
                    &include_str!("../fixtures/podman-compose.sh").replace(
                        "# A service image",
                        "fingerprint=replacement\n        # A service image",
                    ),
                )?;
            }
            let output = workspace_command(
                &f,
                "local",
                command,
                if command == "exec" {
                    &["--", "true"]
                } else {
                    &[]
                },
            )?;
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("saved Compose project"));
            no_container_execution(&f);
        }
    }
    Ok(())
}

#[test]
fn replaced_intermediate_feature_directory_never_copies_external_sentinel() -> Result<()> {
    let f = fixture()?;
    local(&f, r#"{"id":"local"}"#)?;
    fs::create_dir_all(f.0.join("external/local"))?;
    fs::write(f.0.join("external/local/sentinel"), "must stay outside")?;
    fs::write(
        f.0.join("realpath-hook"),
        r#"
case "$path" in */group/local)
    if [ -f "$HOME/resolved-once" ]; then
        mv "$HOME/project/.devcontainer/group" "$HOME/original-group"
        ln -s "$HOME/external" "$HOME/project/.devcontainer/group"
        printf '%s\n' "$path"
        exit 0
    fi
    touch "$HOME/resolved-once"
;; esac
"#,
    )?;
    script(
        &f.0.join("cp"),
        r#"#!/bin/sh
if [ -f sentinel ]; then touch "$HOME/sentinel-copied"; fi
exec /bin/cp "$@"
"#,
    )?;
    denied(&f, "private Feature staging failed")?;
    assert!(!f.0.join("sentinel-copied").exists());
    assert!(!f.0.join("feature-build-config").exists());
    Ok(())
}

#[test]
fn reserved_names_defaults_and_dependency_options_fail_before_build() -> Result<()> {
    for transitive in [false, true] {
        for (feature, supplied) in [
            (
                json!({"id":"tool","options":{"_remote_user":{"type":"string","default":"root"}}}),
                json!({}),
            ),
            (
                json!({"id":"tool","options":{"choice":{"type":"string","default":"$HOME"}}}),
                json!({}),
            ),
            (
                json!({"id":"tool","options":{"choice":{"type":"string"}}}),
                json!({"choice":"$HOME"}),
            ),
        ] {
            // Direct explicit options are tested in the existing option matrix.
            if !transitive && supplied != json!({}) {
                continue;
            }
            let f = fixture()?;
            if transitive {
                lock(
                    &f,
                    &[
                        (
                            FEATURE,
                            '1',
                            json!({"id":"tool","dependsOn":{SECOND:supplied}}),
                        ),
                        (SECOND, '2', feature),
                    ],
                )?;
            } else {
                lock(&f, &[(FEATURE, '1', feature)])?;
            }
            denied(&f, "Feature option")?;
            assert!(!f.0.join("feature-build-config").exists());
        }
    }
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "features",
        json!({FEATURE:{"_remote_user":"root"}}),
    )?;
    configure(&f, &config)?;
    denied(&f, "reserved installer variable")?;
    assert!(!f.0.join("feature-build-config").exists());
    for manifest in [
        r#"{"id":"local","options":{"choice":{"type":"string","default":"$HOME"}}}"#,
        r#"{"id":"local","options":{"_remote_user":{"type":"string","default":"root"}}}"#,
    ] {
        let f = fixture()?;
        local(&f, manifest)?;
        denied(&f, "Feature option")?;
        assert!(!f.0.join("feature-build-config").exists());
    }
    Ok(())
}

#[test]
fn local_and_oci_environment_names_and_values_are_checked_before_build() -> Result<()> {
    for env in [
        json!({"BAD-NAME":"ok"}),
        json!({"OK":"one\ntwo"}),
        json!({"OK":"one\rtwo"}),
        json!({"OK":"one\u{0}two"}),
        json!({"_DEV_CONTAINERS_IMAGE_USER":"root"}),
        json!({"_REMOTE_USER":"root"}),
        json!({"_OK2":"literal $HOME"}),
    ] {
        for is_local in [false, true] {
            let f = fixture()?;
            let manifest = json!({"id":"tool","containerEnv":env});
            if is_local {
                local(&f, &manifest.to_string())?;
            } else {
                lock(&f, &[(FEATURE, '1', manifest)])?;
            }
            if env.get("_OK2").is_some() {
                succeeded(workspace_command(&f, "local", "up", &[])?)?;
            } else {
                denied(&f, "containerEnv")?;
                assert!(!f.0.join("feature-build-config").exists());
            }
        }
    }
    Ok(())
}

#[test]
fn all_image_inspections_bound_stalls_and_endless_stderr() -> Result<()> {
    for stage in ["base", "built", "tag", "container"] {
        for body in [
            "exec sleep 30",
            "while :; do echo private-property-value >&2; done",
        ] {
            let f = fixture()?;
            let mut source = include_str!("../fixtures/compose-features.sh").to_owned();
            if stage == "container" {
                succeeded(workspace_command(&f, "local", "up", &[])?)?;
                clear_execution(&f)?;
                source = source.replace("test \"$5\" = -- && test \"$6\" = \"$CID\"", body);
            } else {
                let pattern = match stage {
                    "base" => "alpine",
                    "built" => "localhost/sshpod-feature-*",
                    _ => "localhost/sshpod-compose-*",
                };
                source = source.replacen(
                    "case \"$reference\" in",
                    &format!("case \"$reference\" in\n {pattern}) {body} ;;"),
                    1,
                );
            }
            script(&f.0.join("custom podman"), &source)?;
            let start = Instant::now();
            let output = f
                .command("local")
                .current_dir(f.0.join("project"))
                .args([
                    if stage == "container" { "ssh" } else { "up" },
                    "demo",
                    "--provider",
                    "local",
                ])
                .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
                .output()?;
            assert!(start.elapsed() < Duration::from_secs(8), "{stage}");
            assert!(!output.status.success());
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("image"), "{error}");
            assert!(!error.contains(SECRET));
            no_container_execution(&f);
        }
    }
    Ok(())
}

#[test]
fn hexadecimal_repository_names_never_fall_back_to_image_id_prefixes() -> Result<()> {
    // Podman resolves a bare hexadecimal name of any length as an image ID
    // prefix when no image has that name, so every such name is rejected.
    for length in [1, 8, 11, 12, 32, 64] {
        let f = fixture()?;
        let name = "b".repeat(length);
        model(&f, &json!({"image":name,"pull_policy":"never"}))?;
        denied(&f, "image reference")?;
        assert!(!f.0.join("feature-events").exists());
    }
    let f = fixture()?;
    model(
        &f,
        &json!({"image":"deadbeef:latest","pull_policy":"never"}),
    )?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    Ok(())
}

#[test]
fn equivalent_oci_declarations_share_one_record_only_with_equal_resolved_identity_and_options()
-> Result<()> {
    let other = "ghcr.io/example/tool:1.0";
    let manifest = json!({"id":"tool","options":{"choice":{"type":"string","default":"safe"}}});
    for difference in ["none", "digest", "options"] {
        let f = fixture()?;
        let mut config = configuration(&f)?;
        let options = if difference == "options" {
            json!({"choice":"different"})
        } else {
            json!({})
        };
        set(&mut config, "features", json!({FEATURE:{}, other:options}))?;
        configure(&f, &config)?;
        let digit = if difference == "digest" { '2' } else { '1' };
        lock(
            &f,
            &[
                (FEATURE, '1', manifest.clone()),
                (other, digit, manifest.clone()),
            ],
        )?;
        if difference == "none" {
            // One installation; the record of either declaration satisfies it.
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
        } else {
            denied(&f, "installed Feature record")?;
            installed(&f, &[json!({"id":FEATURE}), json!({"id":other})])?;
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
        }
    }
    Ok(())
}

#[test]
fn installed_selector_records_are_final_nonempty_strings_matching_supplied_selectors() -> Result<()>
{
    for records in [
        json!([{"id":FEATURE}, {}]),
        json!([{"id":FEATURE}, {"remoteUser":12}]),
        json!([{"id":FEATURE}, {"remoteUser":"wrong"}]),
        json!([{"remoteUser":"root"}, {"id":FEATURE}]),
        json!([{"id":FEATURE}, {"remoteUser":"root"}, {"containerUser":"root"}]),
        json!([{"id":FEATURE}, {"containerUser":"root", "remoteUser":"root"}]),
    ] {
        let f = fixture()?;
        fs::write(
            f.0.join("feature-inspection"),
            serde_json::to_vec(&json!([BUILT, records.to_string(), "root"]))?,
        )?;
        if records.as_array().is_some_and(|array| array.len() == 2)
            && records.pointer("/1/containerUser").is_some()
        {
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
        } else {
            denied(&f, "metadata")?;
        }
    }
    Ok(())
}

#[test]
fn option_names_are_bounded_and_escaped_in_diagnostics_and_image_mismatch_names_container_hooks()
-> Result<()> {
    let f = fixture()?;
    let name = format!("bad\n\u{1b}[31m{}", "x".repeat(500));
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "features",
        json!({FEATURE:{name.clone():"$HOME"}}),
    )?;
    configure(&f, &config)?;
    let output = workspace_command(&f, "local", "up", &[])?;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("bad\\n\\u{1b}"), "{error}");
    assert!(!error.contains(&name));
    assert!(!error.contains(&"x".repeat(200)));
    let f = fixture()?;
    let mut config = configuration(&f)?;
    set(
        &mut config,
        "initializeCommand",
        json!("echo host >> initialized"),
    )?;
    configure(&f, &config)?;
    fs::write(f.0.join("wrong-container-image"), serde_json::to_vec(BASE)?)?;
    let output = workspace_command(&f, "local", "up", &[])?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no container hooks ran"));
    no_container_execution(&f);
    assert_eq!(
        fs::read_to_string(f.0.join("project/initialized"))?,
        "host\n"
    );
    Ok(())
}

#[test]
fn dependency_options_are_validated_against_the_locked_manifest() -> Result<()> {
    for unsafe_locked in [false, true] {
        let f = fixture()?;
        let default = if unsafe_locked { "$HOME" } else { "safe" };
        lock(
            &f,
            &[
                (FEATURE, '1', json!({"id":"tool","dependsOn":{SECOND:{}}})),
                (
                    SECOND,
                    '2',
                    json!({"id":"second","options":{"choice":{"type":"string","default":default}}}),
                ),
            ],
        )?;
        installed(&f, &[json!({"id":FEATURE}), json!({"id":SECOND})])?;
        if unsafe_locked {
            denied(&f, "Feature option choice")?;
            assert!(!f.0.join("feature-build-config").exists());
        } else {
            succeeded(workspace_command(&f, "local", "up", &[])?)?;
        }
        // No mutable tag is ever resolved; manifests are fetched by digest.
        let events = fs::read_to_string(f.0.join("feature-events"))?;
        assert!(
            events
                .lines()
                .filter_map(|event| event.strip_prefix("manifest "))
                .all(|reference| reference.contains("@sha256:")),
            "{events}"
        );
    }
    Ok(())
}
