//! Final-review regressions for configuration reads and new binding checkpoints.
use std::time::{Duration, Instant};

use super::*;

// Executes the provider read script with Linux procfs and GNU timeout.
#[cfg(target_os = "linux")]
#[test]
fn a_fifo_replacing_the_configuration_at_open_is_bounded_and_releases_the_lock() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    script(
        &f.0.join("swap"),
        "#!/bin/sh\nset -eu\n[ ! -f \"$HOME/swapped\" ] || exit 0\nrm -- \"$1\"\nmkfifo -- \"$1\"\ntouch \"$HOME/swapped\"\n",
    )?;
    // A provider PATH entry must not replace the deadline executable.
    script(
        &f.0.join("timeout"),
        "#!/bin/sh\ntouch \"$HOME/untrusted-timeout\"\nexit 99\n",
    )?;
    before_remote_commands(
        &f,
        r#"case "$6" in *sshpod-config*)
    set -- "$1" "$2" "$3" "$4" "$5" "$(printf '%s\n' "$6" | sed 's|^exec 3<|"$HOME/swap" "$path"; &|')" ;;
esac"#,
    )?;
    let start = Instant::now();
    let error = failure(up(&f, "current")?)?;
    assert!(start.elapsed() < Duration::from_secs(12), "{error}");
    assert!(error.contains("exceeded the provider deadline"), "{error}");
    assert!(!error.contains("parse"), "{error}");
    assert!(f.0.join("swapped").exists());
    assert!(!f.0.join("untrusted-timeout").exists());
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    assert!(!f.0.join("runtime/create-args").exists());
    // The same target lock must be available after the bounded failure.
    success(up(&f, "services/other")?)?;
    Ok(())
}

#[test]
fn the_client_deadline_bounds_a_stalled_configuration_transport() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let unbound = settings(&f)?;
    before_remote_commands(
        &f,
        r#"case "$6" in *sshpod-config*)
    if [ ! -f "$HOME/stalled" ]; then touch "$HOME/stalled"; exec sleep 60; fi ;;
esac"#,
    )?;
    let start = Instant::now();
    let error = failure(up(&f, "current")?)?;
    assert!(start.elapsed() < Duration::from_secs(25), "{error}");
    assert!(
        error.contains("reading Dev Container configuration") && error.contains("timed out"),
        "{error}"
    );
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    success(up(&f, "services/other")?)?;
    Ok(())
}

// Executes the provider read script with Linux procfs and GNU timeout.
#[cfg(target_os = "linux")]
#[test]
fn configuration_read_prerequisites_fail_closed_with_actionable_errors() -> Result<()> {
    for (replace, message) in [
        (
            "s|command -v timeout|command -v sshpod-missing-timeout|",
            "install GNU coreutils",
        ),
        (
            "s|/proc/self/fd|/sshpod-missing-proc|g",
            "requires a Linux provider",
        ),
    ] {
        let f = monorepo(&[], &[])?;
        let unbound = settings(&f)?;
        before_remote_commands(
            &f,
            &format!(
                r#"case "$6" in *sshpod-config*)
    set -- "$1" "$2" "$3" "$4" "$5" "$(printf '%s\n' "$6" | sed '{replace}')" ;;
esac"#
            ),
        )?;
        let error = failure(up(&f, "current")?)?;
        assert!(error.contains(message), "{error}");
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
    }
    Ok(())
}

#[test]
fn the_configuration_byte_limit_also_applies_without_a_subdirectory() -> Result<()> {
    let config = format!(
        "{}{}",
        " ".repeat(1024 * 1024),
        with_hook(PLAIN_CONFIG, "init")
    );
    for subdir in [false, true] {
        let f = monorepo(
            &[
                (".devcontainer.json", &config),
                ("large/.devcontainer.json", &config),
            ],
            &[],
        )?;
        let output = if subdir {
            up(&f, "large")?
        } else {
            sshpod(&f, &["up", URL, "--provider", "remote"])?
        };
        let error = failure(output)?;
        assert!(error.contains("exceeds the 1 MiB limit"), "{error}");
        assert!(!f.0.join("init").exists());
    }
    Ok(())
}

#[test]
fn adoption_requires_the_physical_root_and_selected_configuration_even_with_a_volume() -> Result<()>
{
    let config = with_hook(
        r#"{"image":"alpine","workspaceMount":"type=volume,source=shared,target=/workspace","workspaceFolder":"/workspace"}"#,
        "init",
    );
    let f = monorepo(
        &[
            ("first/.devcontainer.json", &config),
            ("first/.devcontainer/alternate/devcontainer.json", &config),
            ("second/.devcontainer.json", &config),
        ],
        &[],
    )?;
    let unbound = settings(&f)?;
    success(up(&f, "first")?)?;
    let container = f.0.join("runtime/containers").join(format!("{:064x}", 1));
    let identity = fs::read_to_string(container.join("subdir-identity"))?;
    let recorded: (String, String) = serde_json::from_str(&identity)?;
    assert_eq!(
        recorded,
        (physical(&f, "first")?, ".devcontainer.json".into())
    );
    fs::write(f.0.join("sshpod/config.yaml"), &unbound)?;
    fs::remove_file(f.0.join("init"))?;
    for (subdir, selected) in [
        ("second", ".devcontainer.json"),
        ("first", ".devcontainer/alternate/devcontainer.json"),
    ] {
        let error = failure(sshpod(
            &f,
            &[
                "up",
                URL,
                "--provider",
                "remote",
                "--subdir",
                subdir,
                "--config",
                selected,
            ],
        )?)?;
        assert!(
            error.contains("was not created for this workspace subdirectory"),
            "{error}"
        );
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
    }
    fs::remove_file(container.join("subdir-identity"))?;
    let error = failure(up(&f, "first")?)?;
    assert!(
        error.contains("was not created for this workspace subdirectory"),
        "{error}"
    );
    assert_eq!(settings(&f)?, unbound);
    assert!(!f.0.join("init").exists());
    fs::write(container.join("subdir-identity"), identity)?;
    assert!(success(up(&f, "first")?)?.contains("reused"));
    Ok(())
}

#[test]
fn static_features_and_environment_scopes_fail_before_the_checkpoint_and_hook() -> Result<()> {
    for (fields, message) in [
        (r#""features":{"bad":{}}"#, "Feature reference must be"),
        (
            r#""containerEnv":{"A":"${containerEnv:B}"}"#,
            "containerEnv variables are supported only in remoteEnv",
        ),
        (
            r#""remoteEnv":{"A":"${containerEnv:}"}"#,
            "environment variable",
        ),
        (
            r#""features":{"ghcr.io/devcontainers/features/node:1":{"version":"${unknown}"}}"#,
            "Feature option expands to another variable expression",
        ),
    ] {
        let config = with_hook(&format!(r#"{{"image":"alpine",{fields}}}"#), "init");
        let f = monorepo(&[("bad/.devcontainer.json", &config)], &[])?;
        let unbound = settings(&f)?;
        let error = failure(up(&f, "bad")?)?;
        assert!(error.contains(message), "{fields}: {error}");
        assert_eq!(settings(&f)?, unbound);
        assert!(!f.0.join("init").exists());
        success(up(&f, "current")?)?;
    }
    Ok(())
}

#[test]
fn an_existing_binding_runs_initialize_before_checking_generated_inputs() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(up(&f, "current")?)?;
    fs::remove_file(f.0.join("init"))?;
    fs::write(
        checkout(&f).join("services/api/.devcontainer/devcontainer.json"),
        with_hook(r#"{"image":"-invalid"}"#, "init"),
    )?;
    let error = failure(up(&f, "current")?)?;
    assert!(
        error.contains("invalid container image reference"),
        "{error}"
    );
    assert!(f.0.join("init").exists());
    Ok(())
}

#[test]
fn garbled_configuration_status_for_a_root_target_is_not_subdirectory_verification() -> Result<()> {
    let f = monorepo(&[], &[])?;
    success(sshpod(&f, &["up", URL, "--provider", "remote"])?)?;
    before_remote_commands(
        &f,
        r#"case "$6" in *sshpod-config*) printf 'garbled\000'; exit 0 ;; esac"#,
    )?;
    let text = success(sshpod(&f, &["status", "demo", "--provider", "remote"])?)?;
    assert!(!text.contains("Subdirectory verification:"), "{text}");
    let json: serde_json::Value = serde_json::from_str(&success(sshpod(
        &f,
        &["status", "demo", "--provider", "remote", "--output", "json"],
    )?)?)?;
    assert_eq!(json.get("state").context("state")?, "running");
    assert!(json.get("subdir_error").context("subdir_error")?.is_null());
    Ok(())
}

#[test]
fn a_root_git_target_accepts_linked_ancestors_and_exact_start_directory_whitespace() -> Result<()> {
    let f = monorepo(&[], &[])?;
    let ssh = f.0.join("ssh");
    script(
        &ssh,
        &fs::read_to_string(&ssh)?.replace("cd \"$HOME\"", "cd \"$START_DIRECTORY\""),
    )?;
    for (directory, name) in [("start", "first"), ("start ", "second")] {
        let start = f.0.join(directory);
        fs::create_dir_all(&start)?;
        let storage = f.0.join(format!("storage-{name}"));
        fs::create_dir(&storage)?;
        symlink(&storage, start.join(".local"))?;
        for _ in 0..2 {
            success(
                command(&f)
                    .env("START_DIRECTORY", &start)
                    .args(["up", URL, "--name", name, "--provider", "remote"])
                    .output()?,
            )?;
        }
        let mount = fs::read_to_string(f.0.join("runtime/create-args"))?;
        assert!(
            mount.contains(&format!(
                "source={}/share/",
                storage.canonicalize()?.display()
            )),
            "{mount}"
        );
        success(
            command(&f)
                .env("START_DIRECTORY", &start)
                .args(["exec", name, "--provider", "remote", "--", "true"])
                .output()?,
        )?;
    }
    Ok(())
}
