//! Verify multiple `dockerComposeFile` entries at the CLI boundary.

use crate::Patch as _;
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    Fixture,
    compose::{CONFIG, compose_fingerprint, fixture, succeeded, workspace_command},
    script,
};

pub(super) const OVERRIDE: &str = "services:\n  app:\n    environment: {MODE: dev}\n";

pub(super) fn configure_services(
    f: &Fixture,
    files: &[&str],
    service: &str,
    run_services: Option<&[&str]>,
) -> Result<()> {
    let mut config = json!({
        "dockerComposeFile": files,
        "service": service,
        "workspaceFolder": "/works",
    });
    if let (Some(services), Some(object)) = (run_services, config.as_object_mut()) {
        object.insert("runServices".into(), json!(services));
    }
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        serde_json::to_vec(&config)?,
    )?;
    Ok(())
}

pub(super) fn configure(f: &Fixture, files: &[&str], run_services: bool) -> Result<()> {
    configure_services(f, files, "app", run_services.then_some(&["db"][..]))
}

pub(super) fn checkout(f: &Fixture) -> Result<String> {
    Ok(fs::canonicalize(f.0.join("project"))?.display().to_string())
}

pub(super) fn recorded_args(f: &Fixture, name: &str) -> Result<Vec<String>> {
    Ok(fs::read_to_string(f.0.join(name))?
        .lines()
        .map(str::to_owned)
        .collect())
}

pub(super) fn failed(f: &Fixture, provider: &str) -> Result<String> {
    let output = workspace_command(f, provider, "up", &[])?;
    anyhow::ensure!(!output.status.success(), "up unexpectedly succeeded");
    Ok(String::from_utf8(output.stderr)?)
}

pub(super) fn assert_compose_not_run(f: &Fixture, context: &str) {
    assert!(!f.0.join("compose-config-args").exists(), "{context}");
    assert!(!f.0.join("compose-up-args").exists(), "{context}");
}

pub(super) fn up_services(f: &Fixture) -> Result<Vec<String>> {
    Ok(recorded_args(f, "compose-up-args")?
        .into_iter()
        .skip_while(|arg| arg != "--no-recreate")
        .skip(1)
        .collect())
}

pub(super) fn files_containing(
    directory: &Path,
    needle: &[u8],
    found: &mut Vec<String>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            files_containing(&path, needle, found)?;
        } else if fs::read(&path)?
            .windows(needle.len())
            .any(|window| window == needle)
        {
            found.push(path.display().to_string());
        }
    }
    Ok(())
}

/// Log every provider-side `head` call, and fail the one reading the path in
/// `head-fail` with a diagnostic that must not reach the user.
pub(super) fn log_reads(f: &Fixture) -> Result<()> {
    script(
        &f.0.join("head"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/head-calls"
for last do :; done
if [ -f "$HOME/head-fail" ] && [ "$last" = "$(cat "$HOME/head-fail")" ]; then
    printf 'sentinel-head-diagnostic\n' >&2
    exit 1
fi
exec /usr/bin/head "$@"
"#,
    )
}

pub(super) fn compose_reads(f: &Fixture) -> Result<usize> {
    let root = checkout(f)?;
    Ok(fs::read_to_string(f.0.join("head-calls"))
        .unwrap_or_default()
        .lines()
        .filter(|call| call.contains(&root))
        .count())
}

#[test]
fn passes_every_file_in_order_before_the_generated_override() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
        succeeded(workspace_command(&f, provider, "up", &[])?)?;
        let root = checkout(&f)?;
        let project = fs::read_to_string(f.0.join("compose-project"))?;
        let base = format!("{root}/compose.yaml");
        let dev = format!("{root}/.devcontainer/compose.dev.yml");
        let files = [
            "compose",
            "--project-name",
            &project,
            "--file",
            &base,
            "--file",
            &dev,
        ];
        let expected_config = [
            &[root.as_str()][..],
            &files,
            &["--profile", "*", "config"],
            &["--format", "json"],
        ]
        .concat();
        assert_eq!(recorded_args(&f, "compose-config-args")?, expected_config);
        let expected_up = [
            &[root.as_str()][..],
            &files,
            &[
                "--file",
                "-",
                "up",
                "--detach",
                "--no-recreate",
                "--",
                "app",
                "db",
            ],
        ]
        .concat();
        assert_eq!(recorded_args(&f, "compose-up-args")?, expected_up);

        let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
        assert!(
            compose_fingerprint(&saved).is_some_and(|value| value.starts_with("compose-v3:")),
            "{saved}"
        );
        // YAML may fold long macOS temporary paths onto the next line.
        let settings: Value = serde_saphyr::from_str(&saved)?;
        assert_eq!(
            settings.pointer(&format!("/targetOptions/demo/{provider}/compose/file")),
            Some(&json!(base)),
            "{saved}"
        );
        succeeded(workspace_command(&f, provider, "down", &[])?)?;
        assert!(succeeded(workspace_command(&f, provider, "up", &[])?)?.contains("started"));
        succeeded(workspace_command(&f, provider, "delete", &[])?)?;
    }
    Ok(())
}

#[test]
fn scalar_and_single_entry_list_share_a_binding() -> Result<()> {
    let f = fixture()?;
    // Compose drops the reset profile, so it starts its defaults, while the
    // single-file fingerprint keeps reading the profile as earlier releases did.
    fs::write(
        f.0.join("project/compose.yaml"),
        "services:\n  app:\n    image: alpine\n    profiles: !reset [dev]\n  db:\n    image: alpine\n",
    )?;
    let mut config: serde_json::Map<String, Value> = serde_json::from_str(CONFIG)?;
    config.remove("runServices");
    let devcontainer = f.0.join("project/.devcontainer/devcontainer.json");
    fs::write(&devcontainer, serde_json::to_vec(&config)?)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(up_services(&f)?, [] as [&str; 0]);
    let settings = f.0.join("sshpod/config.yaml");
    let scalar = fs::read_to_string(&settings)?;
    let fingerprint = compose_fingerprint(&scalar)
        .context("missing Compose fingerprint")?
        .to_owned();
    assert!(fingerprint.starts_with("compose-v2:"), "{fingerprint}");
    config.insert("dockerComposeFile".into(), json!(["../compose.yaml"]));
    fs::write(&devcontainer, serde_json::to_vec(&config)?)?;
    assert!(succeeded(workspace_command(&f, "local", "up", &[])?)?.contains("reused"));
    let resumed = fs::read_to_string(&settings)?;
    assert_eq!(compose_fingerprint(&resumed), Some(fingerprint.as_str()));
    Ok(())
}

#[test]
fn switching_between_one_and_several_files_is_drift() -> Result<()> {
    for (created, changed) in [
        (
            &["../compose.yaml"][..],
            &["../compose.yaml", "compose.dev.yml"][..],
        ),
        (
            &["../compose.yaml", "compose.dev.yml"],
            &["../compose.yaml"],
        ),
    ] {
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        configure(&f, created, true)?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        configure(&f, changed, true)?;
        let error = failed(&f, "local")?;
        assert!(error.contains("Compose configuration drift"), "{error}");
    }
    Ok(())
}

#[test]
fn services_defined_only_by_a_later_file_are_selected() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        fs::write(
            f.0.join("project/compose.yaml"),
            "services:\n  db: {image: alpine}\n",
        )?;
        fs::write(
            f.0.join("project/.devcontainer/compose.dev.yml"),
            "services:\n  app: {image: alpine}\n  worker: {image: alpine}\n",
        )?;
        fs::write(
            f.0.join("compose-model"),
            serde_json::to_vec(&json!({"services": {"app": {}, "db": {}, "worker": {}}}))?,
        )?;
        configure_services(
            &f,
            &["../compose.yaml", "compose.dev.yml"],
            "app",
            Some(&["worker"]),
        )?;
        succeeded(workspace_command(&f, provider, "up", &[])?)?;
        assert_eq!(up_services(&f)?, ["--", "app", "worker"], "{provider}");
    }
    Ok(())
}

#[test]
fn empty_service_names_fail_before_compose_runs() -> Result<()> {
    for (service, run_services) in [("", None), ("app", Some(&["db", ""][..]))] {
        let f = fixture()?;
        configure_services(&f, &["../compose.yaml"], service, run_services)?;
        let error = failed(&f, "local")?;
        assert!(error.contains("Compose service \"\""), "{error}");
        assert_compose_not_run(&f, &error);
    }
    Ok(())
}

#[test]
fn invalid_later_files_fail_before_compose_runs() -> Result<()> {
    let seventeen = vec!["../compose.yaml"; 17];
    let cases: [(&[&str], &[u8], &str); 8] = [
        (
            &["../compose.yaml", "missing.yml"],
            OVERRIDE.as_bytes(),
            "dockerComposeFile[1] \"missing.yml\": file does not exist",
        ),
        (
            &["../compose.yaml", "compose.dev.yml"],
            b"services:\n  db: {container_name: fixed}\n",
            "dockerComposeFile[1] \"compose.dev.yml\": Compose container_name is not supported",
        ),
        // Only `!reset null` may leave a service without a mapping.
        (
            &["../compose.yaml", "compose.dev.yml"],
            b"services:\n  db:\n",
            "dockerComposeFile[1] \"compose.dev.yml\": Compose services must be a mapping of service mappings",
        ),
        (
            &["../compose.yaml", "compose.dev.yml"],
            b"services: {}\n# \xff\n",
            "dockerComposeFile[1] \"compose.dev.yml\": file is not valid UTF-8",
        ),
        (
            &["../compose.yaml", "compose.dev.yml"],
            b"services: {}\n---\nservices: {}\n",
            "dockerComposeFile[1] \"compose.dev.yml\": must contain a single YAML document",
        ),
        (
            &["../compose.yaml", "compose.dev.yml"],
            b"services: {}\n---\n",
            "dockerComposeFile[1] \"compose.dev.yml\": must contain a single YAML document",
        ),
        (
            &["../compose.yaml", "../../outside.yaml"],
            OVERRIDE.as_bytes(),
            "dockerComposeFile[1] \"../../outside.yaml\": must resolve to a file within the workspace checkout",
        ),
        (
            &seventeen,
            OVERRIDE.as_bytes(),
            "dockerComposeFile lists 17 files; sshpod accepts at most 16",
        ),
    ];
    for provider in ["local", "remote"] {
        for (files, contents, expected) in cases {
            let f = fixture()?;
            fs::write(f.0.join("outside.yaml"), OVERRIDE)?;
            fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), contents)?;
            configure(&f, files, true)?;
            let error = failed(&f, provider)?;
            assert!(error.contains(expected), "{provider}: {error}");
            assert_compose_not_run(&f, provider);
        }
    }
    Ok(())
}

#[test]
fn remote_resolution_rejects_entries_before_reading_any_file() -> Result<()> {
    // Each case makes the second entry unusable; the hook adjusts the fake realpath.
    let cases = [
        (
            "escape.yaml",
            "",
            "dockerComposeFile[1] \"escape.yaml\": must resolve to a file within the workspace checkout",
        ),
        (
            "dangling.yaml",
            "",
            "dockerComposeFile[1] \"dangling.yaml\": file does not exist",
        ),
        (
            "directory",
            "",
            "dockerComposeFile[1] \"directory\": must be a regular file",
        ),
        (
            "noncanonical.yml",
            r#"case "$path" in */noncanonical.yml) printf '%s/project/../outside.yaml\n' "$HOME"; exit 0 ;; esac"#,
            "dockerComposeFile[1] \"noncanonical.yml\": resolved path is not canonical",
        ),
        (
            "unresolvable.yml",
            r#"case "$path" in */unresolvable.yml) printf 'sentinel-realpath-diagnostic\n' >&2; exit 1 ;; esac"#,
            "dockerComposeFile[1] \"unresolvable.yml\": could not resolve the path on the provider",
        ),
        (
            "utf8.yml",
            r#"case "$path" in */utf8.yml) printf '%s/project/bad-\377.yml\n' "$HOME"; printf 'sentinel-realpath-diagnostic\n' >&2; exit 0 ;; esac"#,
            "dockerComposeFile[1] \"utf8.yml\": resolved path is not UTF-8",
        ),
    ];
    for (entry, hook, expected) in cases {
        let f = fixture()?;
        log_reads(&f)?;
        let config = f.0.join("project/.devcontainer");
        fs::write(f.0.join("outside.yaml"), OVERRIDE)?;
        symlink(f.0.join("outside.yaml"), config.join("escape.yaml"))?;
        symlink("missing-target.yaml", config.join("dangling.yaml"))?;
        fs::create_dir(config.join("directory"))?;
        for file in ["noncanonical.yml", "unresolvable.yml", "utf8.yml"] {
            fs::write(config.join(file), OVERRIDE)?;
        }
        fs::write(f.0.join("realpath-hook"), hook)?;
        configure(&f, &["../compose.yaml", entry], true)?;
        let error = failed(&f, "remote")?;
        assert!(error.contains(expected), "{entry}: {error}");
        assert!(!error.contains("sentinel"), "{entry}: {error}");
        assert_eq!(compose_reads(&f)?, 0, "{entry}");
        assert_compose_not_run(&f, entry);
    }
    Ok(())
}

#[test]
fn remote_read_failures_name_the_entry_without_provider_diagnostics() -> Result<()> {
    let f = fixture()?;
    log_reads(&f)?;
    fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
    fs::write(
        f.0.join("head-fail"),
        format!("{}/.devcontainer/compose.dev.yml", checkout(&f)?),
    )?;
    configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
    let error = failed(&f, "remote")?;
    for expected in [
        "dockerComposeFile[1] \"compose.dev.yml\": could not read the file",
        "Compose file read failed on provider \"remote\" (exit status: 1)",
    ] {
        assert!(error.contains(expected), "{error}");
    }
    assert!(!error.contains("sentinel"), "{error}");
    assert_compose_not_run(&f, &error);
    Ok(())
}

#[test]
fn a_remote_alias_of_the_first_file_is_read_once() -> Result<()> {
    let f = fixture()?;
    log_reads(&f)?;
    symlink(
        "../compose.yaml",
        f.0.join("project/.devcontainer/alias.yaml"),
    )?;
    configure(&f, &["../compose.yaml", "alias.yaml"], true)?;
    succeeded(workspace_command(&f, "remote", "up", &[])?)?;
    let base = format!("{}/compose.yaml", checkout(&f)?);
    let config = recorded_args(&f, "compose-config-args")?;
    assert_eq!(config.iter().filter(|arg| **arg == base).count(), 2);
    assert_eq!(compose_reads(&f)?, 1);
    Ok(())
}

// Creates 4 KiB paths, beyond the 1024-byte limit of macOS; a unit test checks
// the full response size on every platform.
#[cfg(target_os = "linux")]
#[test]
fn sixteen_long_remote_paths_resolve_beyond_64_kib() -> Result<()> {
    let f = fixture()?;
    let prefix = format!("{}/.devcontainer/", checkout(&f)?);
    // A canonical path of 4090 bytes, just under Linux's PATH_MAX.
    let mut remaining = 4090 - prefix.len() - "c.yml".len();
    let mut relative = String::new();
    let mut segment = 0;
    while remaining > 0 {
        // Each segment takes its length plus a separator; never leave one byte.
        let length = match remaining - 1 {
            201 => 199,
            rest => rest.min(200),
        };
        relative.push_str(&char::from(b'a' + segment % 26).to_string().repeat(length));
        relative.push('/');
        remaining -= length + 1;
        segment += 1;
    }
    fs::create_dir_all(format!("{prefix}{relative}"))?;
    relative.push_str("c.yml");
    fs::copy(
        f.0.join("project/compose.yaml"),
        format!("{prefix}{relative}"),
    )?;
    assert_eq!(prefix.len() + relative.len(), 4090);
    configure(&f, &vec![relative.as_str(); 16], true)?;
    succeeded(workspace_command(&f, "remote", "up", &[])?)?;
    let files = recorded_args(&f, "compose-config-args")?;
    assert_eq!(
        files
            .iter()
            .filter(|arg| **arg == format!("{prefix}{relative}"))
            .count(),
        16
    );
    Ok(())
}

fn alive(pid: &str) -> Result<bool> {
    Ok(Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()?
        .success())
}

#[test]
fn a_stalled_remote_resolution_fails_promptly_and_is_killed() -> Result<()> {
    let f = fixture()?;
    let ssh = f.0.join("ssh");
    let fake = fs::read_to_string(&ssh)?;
    script(
        &ssh,
        &fake.patch(
            "exec /bin/sh -c \"$6\"",
            "case \"$6\" in *sshpod-compose-files*) printf '%s' \"$$\" > \"$HOME/stalled-pid\"; exec sleep 30 ;; esac\nexec /bin/sh -c \"$6\"",
        ),
    )?;
    let started = Instant::now();
    let output: Output = f
        .command("remote")
        .current_dir(f.0.join("project"))
        .args(["up", "demo", "--provider", "remote"])
        .env("SSHPOD_TEST_SHORT_COMPOSE_TIMEOUT", "1")
        .output()?;
    let error = String::from_utf8(output.stderr)?;
    assert!(!output.status.success(), "{error}");
    assert!(started.elapsed() < Duration::from_secs(20), "{error}");
    assert!(
        error.contains(
            "Compose file resolution on provider \"remote\" did not finish within 1 seconds"
        ),
        "{error}"
    );
    let pid = fs::read_to_string(f.0.join("stalled-pid"))?;
    assert!(!alive(&pid)?, "the stalled helper {pid} is still running");
    assert_compose_not_run(&f, &error);
    Ok(())
}

#[test]
fn hostile_file_names_reach_compose_as_single_arguments() -> Result<()> {
    let name = "dev 'q' \"d\" $(touch pwned) ü;&|`id`.yml";
    for provider in ["local", "remote"] {
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer").join(name), OVERRIDE)?;
        configure(&f, &["../compose.yaml", name], true)?;
        succeeded(workspace_command(&f, provider, "up", &[])?)?;
        let path = format!("{}/.devcontainer/{name}", checkout(&f)?);
        for recorded in ["compose-config-args", "compose-up-args"] {
            assert!(
                recorded_args(&f, recorded)?.contains(&path),
                "{provider} {recorded}"
            );
        }
        for directory in ["", "project", "project/.devcontainer"] {
            assert!(!f.0.join(directory).join("pwned").exists(), "{provider}");
        }
    }
    Ok(())
}

#[test]
fn reordering_or_repeating_files_is_drift_even_with_an_unchanged_model() -> Result<()> {
    for changed in [
        &["../compose.yaml", "b.yml", "a.yml"][..],
        &["../compose.yaml", "a.yml", "b.yml", "b.yml"],
        &["../compose.yaml", "a.yml"],
    ] {
        let f = fixture()?;
        for file in ["a.yml", "b.yml"] {
            fs::write(
                f.0.join("project/.devcontainer").join(file),
                "services: {}\n",
            )?;
        }
        configure(&f, &["../compose.yaml", "a.yml", "b.yml"], true)?;
        succeeded(workspace_command(&f, "local", "up", &[])?)?;
        configure(&f, &["../compose.yaml", "a.yml", "b.yml"], true)?;
        assert!(succeeded(workspace_command(&f, "local", "up", &[])?)?.contains("reused"));
        configure(&f, changed, true)?;
        let error = failed(&f, "local")?;
        assert!(error.contains("Compose configuration drift"), "{error}");
    }
    Ok(())
}
