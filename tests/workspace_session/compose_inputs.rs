//! Verify how `dockerComposeFile` entries and their paths reach the provider.

use crate::Patch as _;
use std::{fs, os::unix::fs::symlink, path::Path};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    Fixture,
    compose::{compose_fingerprint, fixture, succeeded, workspace_command},
    compose_files::{
        OVERRIDE, assert_compose_not_run, checkout, compose_reads, configure, failed,
        files_containing, log_reads, recorded_args, up_services,
    },
    script,
};

fn write_config(directory: &Path, config: &Value) -> Result<()> {
    fs::write(
        directory.join(".devcontainer/devcontainer.json"),
        serde_json::to_vec(config)?,
    )?;
    Ok(())
}

#[test]
fn one_file_as_a_string_or_a_list_runs_compose_with_the_same_arguments() -> Result<()> {
    for provider in ["local", "remote"] {
        for files in [json!("../compose.yaml"), json!(["../compose.yaml"])] {
            let f = fixture()?;
            write_config(
                &f.0.join("project"),
                &json!({
                    "dockerComposeFile": files,
                    "service": "app",
                    "runServices": ["db"],
                    "workspaceFolder": "/works",
                }),
            )?;
            succeeded(workspace_command(&f, provider, "up", &[])?)?;
            let root = checkout(&f)?;
            let project = fs::read_to_string(f.0.join("compose-project"))?;
            let base = format!("{root}/compose.yaml");
            // The first recorded line is the working directory.
            let prefix = [
                root.as_str(),
                "compose",
                "--project-name",
                &project,
                "--file",
                &base,
            ];
            let config = [
                &prefix[..],
                &["--profile", "*", "config", "--format", "json"],
            ]
            .concat();
            assert_eq!(
                recorded_args(&f, "compose-config-args")?,
                config,
                "{provider} {files}"
            );
            let up = [
                &prefix[..],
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
            assert_eq!(
                recorded_args(&f, "compose-up-args")?,
                up,
                "{provider} {files}"
            );
        }
    }
    Ok(())
}

#[test]
fn check_reports_a_multiple_file_workspace_as_supported() -> Result<()> {
    let f = fixture()?;
    fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
    configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
    let output = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    let report = String::from_utf8(output.stdout)?;
    assert!(
        output.status.success(),
        "{report}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!report.contains("Unsupported"), "{report}");
    assert!(
        report
            .lines()
            .any(|line| line == "Static compatibility checks passed."),
        "{report}"
    );
    Ok(())
}

#[test]
fn seventeen_entries_fail_in_check_and_before_initialize_command() -> Result<()> {
    const LIMIT: &str = "dockerComposeFile lists 17 files; sshpod accepts at most 16";
    let f = fixture()?;
    let marker = f.0.join("initialized");
    write_config(
        &f.0.join("project"),
        &json!({
            "dockerComposeFile": vec!["../compose.yaml"; 17],
            "service": "app",
            "workspaceFolder": "/works",
            "initializeCommand": ["touch", marker],
        }),
    )?;
    let check = f
        .command("local")
        .current_dir(f.0.join("project"))
        .arg("check")
        .output()?;
    let report = String::from_utf8(check.stdout)?;
    assert!(!check.status.success(), "{report}");
    assert!(
        report
            .lines()
            .any(|line| line == format!("Unsupported: {LIMIT}")),
        "{report}"
    );
    for provider in ["local", "remote"] {
        let error = failed(&f, provider)?;
        assert!(error.contains(LIMIT), "{provider}: {error}");
        assert!(!marker.exists(), "{provider}: initializeCommand ran");
        assert_compose_not_run(&f, provider);
    }
    Ok(())
}

#[test]
fn control_characters_in_an_entry_fail_before_any_provider_call() -> Result<()> {
    for (entry, expected) in [
        (
            "compose\n.yml",
            r#"dockerComposeFile[1] "compose\n.yml": contains control characters"#,
        ),
        (
            "a\0b.yml",
            r#"dockerComposeFile[1] "a\0b.yml": contains control characters"#,
        ),
    ] {
        for provider in ["local", "remote"] {
            let f = fixture()?;
            log_reads(&f)?;
            fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
            configure(&f, &["../compose.yaml", entry], true)?;
            let error = failed(&f, provider)?;
            assert!(error.contains(expected), "{provider}: {error}");
            assert_eq!(compose_reads(&f)?, 0, "{provider}");
            assert_compose_not_run(&f, provider);
        }
    }
    Ok(())
}

#[test]
fn missing_and_unresolvable_entries_read_alike_on_both_providers() -> Result<()> {
    for (entry, expected) in [
        ("missing/x.yml", "file does not exist"),
        // A file used as a directory is not absence.
        (
            "compose.dev.yml/x",
            "could not resolve the path on the provider",
        ),
    ] {
        for provider in ["local", "remote"] {
            let f = fixture()?;
            fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
            configure(&f, &["../compose.yaml", entry], true)?;
            let error = failed(&f, provider)?;
            assert!(
                error.contains(&format!("dockerComposeFile[1] {entry:?}: {expected}")),
                "{provider}: {error}"
            );
            assert_compose_not_run(&f, provider);
        }
    }
    Ok(())
}

#[test]
fn a_dropped_ssh_connection_names_the_stage_without_remote_output() -> Result<()> {
    const SENTINEL: &str = "sentinel-ssh-disconnect";
    for (stage, operation) in [
        ("resolution", "Compose file resolution"),
        ("read", "Compose file read"),
    ] {
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
        let ssh = f.0.join("ssh");
        let fake = fs::read_to_string(&ssh)?;
        // OpenSSH exits 255 when the connection drops, after its own diagnostic.
        script(
            &ssh,
            &fake.patch(
                "exec /bin/sh -c \"$6\"",
                &format!(
                    r#"drop=$(cat "$HOME/ssh-drop")
case "$6" in
*sshpod-compose-files*) stage=resolution ;;
*compose.dev.yml*) stage=read ;;
*) stage= ;;
esac
if [ "$stage" = "$drop" ]; then printf '%s\n' '{SENTINEL}' >&2; exit 255; fi
exec /bin/sh -c "$6""#
                ),
            ),
        )?;
        fs::write(f.0.join("ssh-drop"), stage)?;
        let output = workspace_command(&f, "remote", "up", &[])?;
        let error = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{stage}: {error}");
        assert!(
            error.contains(&format!(
                "provider \"remote\" is unreachable: the SSH connection failed during {operation} (exit status: 255)"
            )),
            "{stage}: {error}"
        );
        assert!(
            !String::from_utf8(output.stdout)?.contains(SENTINEL),
            "{stage}"
        );
        assert!(!error.contains(SENTINEL), "{stage}: {error}");
        // Only the fake SSH client itself holds the sentinel: no log copied it.
        let mut found = Vec::new();
        files_containing(&f.0, SENTINEL.as_bytes(), &mut found)?;
        assert_eq!(found, [ssh.display().to_string()], "{stage}");
        assert_compose_not_run(&f, stage);
    }
    Ok(())
}

#[test]
#[cfg(target_os = "linux")] // APFS rejects non-UTF-8 file names before sshpod can inspect them.
fn an_unbound_non_utf8_current_directory_fails_before_hooks_and_compose() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&settings)?;
    let (providers, _) = saved
        .split_once("workspaces:")
        .context("missing workspaces")?;
    fs::write(&settings, providers)?;
    let real = f.0.join(OsStr::from_bytes(b"checkout-\xff\n"));
    let lossy = f.0.join("checkout-\u{FFFD}\n");
    let real_marker = f.0.join("real-initialized");
    let lossy_marker = f.0.join("lossy-initialized");
    for (directory, marker) in [(&real, &real_marker), (&lossy, &lossy_marker)] {
        fs::create_dir_all(directory.join(".devcontainer"))?;
        fs::write(
            directory.join("compose.yaml"),
            "services:\n  app: {image: alpine}\n",
        )?;
        write_config(
            directory,
            &json!({
                "dockerComposeFile": "../compose.yaml",
                "service": "app",
                "workspaceFolder": "/works",
                "initializeCommand": ["touch", marker],
            }),
        )?;
    }
    let output = f
        .command("local")
        .current_dir(&real)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    let error = String::from_utf8(output.stderr)?;
    assert!(!output.status.success(), "{error}");
    assert!(
        error
            .contains("the current directory path is not valid UTF-8; sshpod requires UTF-8 paths"),
        "{error}"
    );
    assert!(!error.contains("checkout-"), "{error}");
    assert!(!real_marker.exists(), "real checkout initializeCommand ran");
    assert!(
        !lossy_marker.exists(),
        "lossy sibling initializeCommand ran"
    );
    assert_compose_not_run(&f, &error);
    assert_eq!(fs::read_to_string(settings)?, providers);
    Ok(())
}

#[test]
fn remote_configuration_over_64_kib_is_accepted() -> Result<()> {
    let f = fixture()?;
    let path = f.0.join("project/.devcontainer/devcontainer.json");
    let mut contents = fs::read(&path)?;
    contents.resize(64 * 1024 + 1, b' ');
    fs::write(path, contents)?;

    succeeded(workspace_command(&f, "remote", "up", &[])?)?;
    assert!(f.0.join("compose-up-args").exists());
    assert_eq!(
        fs::read_to_string(f.0.join("project/trace"))?,
        "create\nstart\n"
    );
    Ok(())
}

#[test]
fn remote_configuration_over_1_mib_fails_before_hooks_and_compose() -> Result<()> {
    let f = fixture()?;
    let marker = f.0.join("initialized");
    write_config(
        &f.0.join("project"),
        &json!({
            "dockerComposeFile": "../compose.yaml",
            "service": "app",
            "workspaceFolder": "/works",
            "initializeCommand": ["touch", marker],
        }),
    )?;
    let path = f.0.join("project/.devcontainer/devcontainer.json");
    let mut contents = fs::read(&path)?;
    contents.resize(1024 * 1024 + 1, b' ');
    fs::write(&path, contents)?;

    let error = failed(&f, "remote")?;
    // Remote configurations are read through the verified reader, which names
    // the configuration relative to the workspace root.
    assert!(
        error.contains(
            "the Dev Container configuration \".devcontainer/devcontainer.json\" exceeds the 1 MiB limit"
        ),
        "{error}"
    );
    assert!(!marker.exists(), "initializeCommand ran");
    assert_compose_not_run(&f, &error);
    Ok(())
}

#[test]
fn invalid_utf8_in_remote_configuration_fails_before_hooks_and_compose() -> Result<()> {
    let f = fixture()?;
    let marker = f.0.join("initialized");
    fs::write(
        f.0.join("project/.devcontainer/compose-\u{FFFD}.yml"),
        OVERRIDE,
    )?;
    let mut contents = serde_json::to_vec(&json!({
        "dockerComposeFile": ["../compose.yaml", "compose-INVALID.yml"],
        "service": "app",
        "workspaceFolder": "/works",
        "initializeCommand": ["touch", marker],
    }))?;
    let offset = contents
        .windows(b"INVALID".len())
        .position(|bytes| bytes == b"INVALID")
        .context("missing invalid byte placeholder")?;
    contents.splice(offset..offset + b"INVALID".len(), [0xff]);
    fs::write(
        f.0.join("project/.devcontainer/devcontainer.json"),
        contents,
    )?;
    let error = failed(&f, "remote")?;
    assert!(error.contains("failed to parse"), "{error}");
    assert!(error.contains("configuration is not UTF-8"), "{error}");
    assert!(!marker.exists(), "initializeCommand ran");
    assert_compose_not_run(&f, &error);
    Ok(())
}

#[test]
#[cfg(target_os = "linux")] // APFS rejects non-UTF-8 file names before sshpod can inspect them.
fn a_checkout_path_that_is_not_utf8_fails_before_hooks_and_compose() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let f = fixture()?;
    let marker = f.0.join("initialized");
    // The lossy spelling of the real checkout names a valid sibling project.
    let real = f.0.join(OsStr::from_bytes(b"checkout-\xff"));
    let lossy = f.0.join("checkout-\u{FFFD}");
    for directory in [&real, &lossy] {
        fs::create_dir_all(directory.join(".devcontainer"))?;
        fs::write(
            directory.join("compose.yaml"),
            "services:\n  app: {image: alpine}\n",
        )?;
        write_config(
            directory,
            &json!({
                "dockerComposeFile": "../compose.yaml",
                "service": "app",
                "workspaceFolder": "/works",
                "initializeCommand": ["touch", marker],
            }),
        )?;
    }
    symlink(&real, f.0.join("linked"))?;
    let settings = f.0.join("sshpod/config.yaml");
    let root = f.0.display().to_string();
    let config = fs::read_to_string(&settings)?.replacen(
        &format!("source: '{root}/project'"),
        &format!("source: '{root}/linked'"),
        1,
    );
    fs::write(&settings, config)?;
    let error = failed(&f, "local")?;
    assert!(
        error.contains("the workspace checkout path is not valid UTF-8"),
        "{error}"
    );
    assert!(!marker.exists(), "initializeCommand ran");
    assert_compose_not_run(&f, &error);
    Ok(())
}

#[test]
fn remote_sizes_ignore_the_block_size_environment() -> Result<()> {
    for block_size in ["1K", "human-readable"] {
        let up = |f: &Fixture| {
            f.command("remote")
                .current_dir(f.0.join("project"))
                .args(["up", "demo", "--provider", "remote"])
                .env("LS_BLOCK_SIZE", block_size)
                .output()
        };
        let f = fixture()?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
        succeeded(up(&f)?).with_context(|| format!("LS_BLOCK_SIZE={block_size}"))?;

        // Four files of exactly 1 MiB leave no room for a fifth entry.
        let f = fixture()?;
        log_reads(&f)?;
        fs::write(f.0.join("project/large.yaml"), vec![b'#'; 1024 * 1024])?;
        fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
        configure(
            &f,
            &[
                "../large.yaml",
                "../large.yaml",
                "../large.yaml",
                "../large.yaml",
                "compose.dev.yml",
            ],
            true,
        )?;
        let output = up(&f)?;
        let error = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{block_size}: {error}");
        assert!(
            error.contains(
                "dockerComposeFile[4] \"compose.dev.yml\": dockerComposeFile entries exceed the 4 MiB limit in total"
            ),
            "{block_size}: {error}"
        );
        assert_eq!(compose_reads(&f)?, 0, "{block_size}");
        assert_compose_not_run(&f, block_size);
    }
    Ok(())
}

#[test]
fn a_companion_key_starting_with_a_dash_follows_the_separator() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("compose-model"),
        serde_json::to_vec(
            &json!({"services": {"app": {"profiles": ["dev"]}, "-tools": {}, "db": {}}}),
        )?,
    )?;
    configure(&f, &["../compose.yaml"], false)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert_eq!(up_services(&f)?, ["--", "app", "-tools", "db"]);
    Ok(())
}

#[test]
fn a_symlinked_checkout_keeps_the_multiple_file_fingerprint() -> Result<()> {
    let f = fixture()?;
    fs::write(f.0.join("project/.devcontainer/compose.dev.yml"), OVERRIDE)?;
    configure(&f, &["../compose.yaml", "compose.dev.yml"], true)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;
    let settings = f.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&settings)?;
    let fingerprint = compose_fingerprint(&saved)
        .context("missing Compose fingerprint")?
        .to_owned();
    assert!(fingerprint.starts_with("compose-v3:"), "{fingerprint}");

    symlink(f.0.join("project"), f.0.join("linked"))?;
    let root = f.0.display().to_string();
    // sshpod rewrote the settings without quotes; the local target is first.
    let relinked = saved.replacen(
        &format!("source: {root}/project"),
        &format!("source: {root}/linked"),
        1,
    );
    assert_ne!(relinked, saved);
    fs::write(&settings, relinked)?;
    let output = succeeded(workspace_command(&f, "local", "up", &[])?)?;
    assert!(output.contains("reused"), "{output}");
    let resumed = fs::read_to_string(&settings)?;
    assert!(resumed.contains(&format!("{root}/linked")), "{resumed}");
    assert_eq!(compose_fingerprint(&resumed), Some(fingerprint.as_str()));
    Ok(())
}
