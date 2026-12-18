//! Purge regressions through the CLI: receipt durability and damage, retry
//! safety, settled vetoes after shutdown, and status guidance.

use crate::Patch as _;
use std::{
    fmt::Write,
    fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    linux::{absent_podman, checkout, delete, delete_command, receipts, setup, token},
    success,
};
use crate::{Fixture, fixture_git, script, source};

/// A provider whose workspace container exists. Removing it runs `on_remove`
/// first, as a change made during shutdown.
fn running_podman(f: &Fixture, on_remove: &str) -> Result<()> {
    script(
        &f.0.join("custom podman"),
        &format!(
            r#"#!/bin/sh
case "$1 $2" in
'container inspect')
    [ ! -f "$HOME/removed" ] || exit 125
    printf '[{{"Id":"%s","State":{{"Status":"running"}},"Config":{{"Labels":{{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"remote"}}}}}}]' "$CID";;
'container exists') [ ! -f "$HOME/removed" ];;
'ps --all') if [ ! -f "$HOME/removed" ]; then echo "$CID"; fi;;
'volume inspect') echo '[]';;
'rm --force')
    [ "$3" = -- ] && [ "$4" = "$CID" ] || exit 1
    checkout=$(echo "$HOME/.local/share/sshpod/workspaces/"demo-remote.*)
    {on_remove}
    touch "$HOME/removed";;
*) exit 99;;
esac
"#
        ),
    )
}

fn pending(f: &Fixture, extra: &str) -> Result<()> {
    let settings = f.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&settings)?;
    let marked = saved.replacen(
        "      remote:\n",
        &format!("      remote:\n        purgePending: true\n{extra}"),
        1,
    );
    ensure!(marked != saved, "fixture binding layout changed");
    fs::write(settings, marked)?;
    Ok(())
}

fn quarantine_path(f: &Fixture) -> Result<PathBuf> {
    let hex = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .try_fold(String::with_capacity(64), |mut hex, byte| {
                write!(hex, "{byte:02x}").map(|()| hex)
            })
    };
    let path = checkout(f);
    Ok(path
        .parent()
        .context("missing checkout parent")?
        .join(".sshpod-owners")
        .join(format!(
            "{}.{}.tree",
            hex(path.as_os_str().as_encoded_bytes())?,
            hex(token(f)?.as_bytes())?
        )))
}

/// Move the checkout into the quarantine an interrupted purge leaves behind.
fn quarantine(f: &Fixture) -> Result<PathBuf> {
    let tree = quarantine_path(f)?;
    fs::create_dir(&tree)?;
    fs::set_permissions(&tree, fs::Permissions::from_mode(0o700))?;
    fs::rename(checkout(f), tree.join("checkout"))?;
    Ok(tree)
}

#[test]
fn missing_ancestors_and_owners_cannot_settle_a_quarantined_purge() -> Result<()> {
    let f = setup()?;
    pending(&f, "")?;
    let tree = quarantine(&f)?;
    let config = f.0.join("sshpod/config.yaml");
    let binding = fs::read(&config)?;
    let receipt = fs::read(receipts(&f))?;
    let aside = f.0.join("unavailable");
    for path in [
        ".local/share/sshpod/workspaces/.sshpod-owners",
        ".local/share/sshpod/workspaces",
        ".local/share/sshpod",
    ] {
        let directory = f.0.join(path);
        fs::rename(&directory, &aside)?;
        let result = delete(&f, true)?;
        fs::rename(&aside, &directory)?;
        assert!(!result.status.success(), "{path}");
        assert!(String::from_utf8(result.stderr)?.contains("pending"));
        assert_eq!(fs::read(&config)?, binding);
        assert_eq!(fs::read(receipts(&f))?, receipt);
        assert!(tree.join("checkout/.git").is_dir());
    }
    assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
    assert!(!tree.exists() && !receipts(&f).exists());
    Ok(())
}

#[test]
fn interrupted_final_rmdir_finishes_without_git_metadata() -> Result<()> {
    for nested in [false, true] {
        let f = setup()?;
        let tree = quarantine_path(&f)?;
        let python = f.0.join("python3");
        script(
            &python,
            r#"#!/usr/bin/python3
import os, sys
args = sys.argv[1:]
if args[:3] == ["-I", "-S", "-c"]:
    args[3] = """import os
rmdir = os.rmdir
def interrupt(name, **kw):
    if name == "checkout": raise OSError()
    return rmdir(name, **kw)
os.rmdir = interrupt
""" + args[3]
os.execv("/usr/bin/python3", ["python3"] + args)
"#,
        )?;
        let interrupted = delete(&f, false)?;
        fs::remove_file(python)?;
        assert!(!interrupted.status.success());
        let root = tree.join("checkout");
        assert!(fs::read_dir(&root)?.next().is_none());
        assert!(tree.with_extension("moved").is_file());
        if nested {
            fs::create_dir_all(root.join("a/b"))?;
            let work = root.join("a/b/work");
            fs::write(&work, "keep")?;
            assert!(!delete(&f, true)?.status.success());
            assert_eq!(fs::read_to_string(&work)?, "keep");
            fs::remove_file(work)?;
        }
        let report = success(delete(&f, false)?)?;
        assert!(report.contains("checkout: removed"), "{report}");
        assert!(
            report.contains("container: runtime teardown completed in a previous attempt; current occupant untouched"),
            "{report}"
        );
        assert!(!tree.exists() && !receipts(&f).exists());
        assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("demo"));
    }
    Ok(())
}

#[test]
fn a_completed_receipt_cannot_settle_a_newer_quarantine() -> Result<()> {
    let f = source::git_fixture()?;
    let podman = f.0.join("custom podman");
    let working = fs::read_to_string(&podman)?;
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    let old = fs::read(receipts(&f))?;
    absent_podman(&f)?;
    success(delete(&f, false)?)?;
    script(&podman, &working)?;
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    absent_podman(&f)?;
    let current = fs::read(receipts(&f))?;
    pending(&f, "")?;
    let tree = quarantine(&f)?;
    fs::write(receipts(&f), old)?;
    let refused = delete(&f, true)?;
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        !refused.status.success() && error.contains("no matching creation receipt"),
        "{error}"
    );
    assert!(tree.join("checkout/.git").is_dir());
    assert!(fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("purgePending"));
    fs::write(receipts(&f), current)?;
    assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
    assert!(!tree.exists() && !receipts(&f).exists());
    Ok(())
}

#[test]
fn journal_installation_failure_reports_teardown_and_requires_sync_on_retry() -> Result<()> {
    for sync in [false, true] {
        if sync && rustix::process::getuid().is_root() {
            continue;
        }
        let f = setup()?;
        let directory = f.0.join("sshpod");
        let permissions = fs::metadata(&directory)?.permissions();
        let fail_save = r#"read -r pid < "$HOME/deleter"
    i=0
    while [ "$i" -lt 128 ]; do
        : > "$HOME/sshpod/config.tmp.$pid.$i"
        i=$((i + 1))
    done"#;
        running_podman(
            &f,
            if sync {
                r#"chmod 300 "$HOME/sshpod""#
            } else {
                fail_save
            },
        )?;
        let failed = delete(&f, false)?;
        let retry = sync.then(|| delete(&f, false)).transpose()?;
        fs::set_permissions(&directory, permissions)?;
        assert!(f.0.join("removed").exists());
        for (attempt, output) in [Some(failed), retry].into_iter().flatten().enumerate() {
            let error = String::from_utf8(output.stderr)?;
            assert!(!output.status.success(), "{error}");
            let outcome = if attempt == 0 {
                "container: removed"
            } else {
                "container: runtime teardown completed in a previous attempt; current occupant untouched"
            };
            assert!(
                error.contains(outcome)
                    && error.contains("sshpod delete demo --provider remote --purge"),
                "{error}"
            );
            assert_eq!(
                error.contains("could not sync the configuration directory"),
                sync,
                "{error}"
            );
            assert!(!quarantine_path(&f)?.exists());
        }
        assert_eq!(
            fs::read_to_string(directory.join("config.yaml"))?.contains("purgePending"),
            sync
        );
        assert!(checkout(&f).join(".git").is_dir());
        assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
    }
    Ok(())
}

#[test]
fn a_receipt_fifo_never_blocks_configuration_access() -> Result<()> {
    let f = setup()?;
    let path = receipts(&f);
    fs::remove_file(&path)?;
    success(
        f.command_with("remote", Command::new("mkfifo"))
            .arg(&path)
            .output()?,
    )?;
    let run = |args: &[&str]| {
        f.command_with("remote", Command::new("timeout"))
            .args(["5", env!("CARGO_BIN_EXE_sshpod")])
            .args(args)
            .output()
    };
    success(run(&["list"])?)?;
    success(run(&["provider", "list"])?)?;
    success(run(&["provider", "add", "spare", "--type", "local"])?)?;
    assert!(fs::metadata(&path)?.file_type().is_fifo());
    let refused = run(&[
        "delete",
        "demo",
        "--provider",
        "remote",
        "--purge",
        "--force",
    ])?;
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        !refused.status.success() && error.contains("not a regular file"),
        "{error}"
    );
    assert!(checkout(&f).join(".git").is_dir());
    Ok(())
}

#[test]
fn a_new_workspaces_directory_is_private() -> Result<()> {
    let f = setup()?;
    let parent = checkout(&f);
    let parent = parent.parent().context("missing checkout parent")?;
    assert_eq!(fs::metadata(parent)?.permissions().mode() & 0o777, 0o700);
    Ok(())
}

#[test]
fn a_receipt_survives_a_failure_before_the_first_binding_save() -> Result<()> {
    let f = source::git_fixture()?;
    let podman = f.0.join("custom podman");
    let working = fs::read_to_string(&podman)?;
    script(&podman, "#!/bin/sh\nexit 99\n")?;
    let failed = source::up_at_ref(&f, Some("topic"), None)?;
    ensure!(!failed.status.success(), "the first up must fail");
    ensure!(
        checkout(&f).join(".git").is_dir(),
        "the first up failed before cloning"
    );
    ensure!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("demo"));
    script(&podman, &working)?;
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    absent_podman(&f)?;
    let report = success(delete(&f, true)?)?;
    assert!(report.contains("checkout: removed"), "{report}");
    assert!(!checkout(&f).exists());
    Ok(())
}

#[test]
fn an_interrupted_first_binding_save_forfeits_purge_eligibility() -> Result<()> {
    let f = source::git_fixture()?;
    let ssh = f.0.join("ssh");
    let working = fs::read_to_string(&ssh)?;
    // Block only the client's config temporary files, leaving both receipt
    // writes free to succeed before the first binding save fails.
    script(
        &ssh,
        &working.replacen(
            "#!/bin/sh\n",
            r#"#!/bin/sh
for i in $(seq 0 127); do : > "$HOME/sshpod/config.tmp.$PPID.$i"; done
"#,
            1,
        ),
    )?;
    let failed = source::up_at_ref(&f, Some("topic"), None)?;
    script(&ssh, &working)?;
    let error = String::from_utf8(failed.stderr)?;
    assert!(
        !failed.status.success() && error.contains("cannot allocate a temporary configuration"),
        "{error}"
    );
    assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("demo"));
    let saved: Value = serde_saphyr::from_str(&fs::read_to_string(receipts(&f))?)?;
    let receipt = saved
        .pointer("/bindings/demo/remote")
        .context("receipt not promoted")?;
    ensure!(
        saved.pointer("/unsavedBindings/demo/remote") == Some(receipt),
        "expected both copies of the promoted receipt"
    );

    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    absent_podman(&f)?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (no matching creation receipt)"),
        "{report}"
    );
    assert!(checkout(&f).join(".git").is_dir());
    Ok(())
}

#[test]
fn receipt_cleanup_failure_never_redirects_a_retry_to_another_target() -> Result<()> {
    let f = setup()?;
    let settings = f.0.join("sshpod/config.yaml");
    let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    config
        .pointer_mut("/providers")
        .and_then(Value::as_object_mut)
        .context("missing providers")?
        .insert(
            "second".into(),
            json!({"type": "ssh", "host": "other-alias"}),
        );
    config
        .pointer_mut("/workspaces/demo/targets")
        .and_then(Value::as_object_mut)
        .context("missing targets")?
        .insert("second".into(), json!({"source": "/srv/second"}));
    fs::write(&settings, serde_saphyr::to_string(&config)?)?;
    // The other target keeps a receipt, so cleanup rewrites the file.
    let mut saved: Value = serde_saphyr::from_str(&fs::read_to_string(receipts(&f))?)?;
    saved
        .pointer_mut("/bindings/demo")
        .and_then(Value::as_object_mut)
        .context("missing receipt")?
        .insert("second".into(), json!("0123456789abcdef0123456789abcdef"));
    fs::write(receipts(&f), serde_saphyr::to_string(&saved)?)?;
    fs::write(f.0.join("fail-save-checkout-receipts"), "")?;
    let output = delete(&f, false)?;
    let warning = String::from_utf8(output.stderr.clone())?;
    let report = success(output)?;
    assert!(
        report.contains("checkout: removed") && report.contains("binding: removed"),
        "{report}"
    );
    assert!(
        warning.contains("could not drop unused checkout receipts"),
        "{warning}"
    );
    // Repeating the command names only the purged target.
    let repeated = success(delete(&f, false)?)?;
    assert!(
        repeated.contains("already absent (target not configured)"),
        "{repeated}"
    );
    let saved: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    assert!(saved.pointer("/workspaces/demo/targets/second").is_some());
    assert!(saved.pointer("/workspaces/demo/targets/remote").is_none());
    Ok(())
}

#[test]
fn an_unsynced_configuration_reports_the_removed_target() -> Result<()> {
    // Root opens every directory, so the sync below cannot fail for it.
    if rustix::process::getuid().is_root() {
        return Ok(());
    }
    check_unsynced_retry(false)?;
    check_unsynced_retry(true)
}

fn two_targets() -> Result<Fixture> {
    let f = setup()?;
    let settings = f.0.join("sshpod/config.yaml");
    let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    let object = config.as_object_mut().context("missing configuration")?;
    object.insert("defaultProvider".into(), json!("remote"));
    object
        .get_mut("providers")
        .and_then(Value::as_object_mut)
        .context("missing providers")?
        .insert(
            "second".into(),
            json!({"type": "ssh", "host": "other-alias"}),
        );
    config
        .pointer_mut("/workspaces/demo/targets")
        .and_then(Value::as_object_mut)
        .context("missing targets")?
        .insert("second".into(), json!({"source": "/srv/second"}));
    fs::write(&settings, serde_saphyr::to_string(&config)?)?;
    Ok(f)
}

#[test]
fn failed_report_names_the_completed_target_and_warns_against_retry() -> Result<()> {
    for purge in [false, true] {
        let f = two_targets()?;
        let mut command = f.command("remote");
        command.env("STATE", "missing").args(["delete", "demo"]);
        if purge {
            command.arg("--purge");
        }
        let output = command
            .stdout(fs::File::options().write(true).open("/dev/full")?)
            .output()?;
        let warning = String::from_utf8(output.stderr)?;
        assert!(!output.status.success());
        assert!(
            warning.contains("Delete completed, but could not print")
                && warning.contains("\"demo\" on provider \"remote\"")
                && warning.contains("Do not retry without --provider"),
            "{warning}"
        );
        if purge {
            assert!(
                warning.contains("checkout: removed") && warning.contains("binding: removed"),
                "{warning}"
            );
        }
        assert_eq!(checkout(&f).exists(), !purge);
        let saved: Value =
            serde_saphyr::from_str(&fs::read_to_string(f.0.join("sshpod/config.yaml"))?)?;
        assert!(saved.pointer("/workspaces/demo/targets/remote").is_none());
        assert_eq!(
            saved.pointer("/workspaces/demo/targets/second/source"),
            Some(&json!("/srv/second"))
        );
    }
    Ok(())
}

fn check_unsynced_retry(purge: bool) -> Result<()> {
    let f = two_targets()?;
    let settings = f.0.join("sshpod/config.yaml");
    // The new file is renamed into place, but the directory cannot be opened
    // to sync it.
    let directory = f.0.join("sshpod");
    let mode = fs::metadata(&directory)?.permissions().mode();
    let mut command = f.command("remote");
    command.env("STATE", "missing").args(["delete", "demo"]);
    let flag = if purge {
        // Wait for the journal to be durable before breaking the final sync.
        script(
            &f.0.join("custom podman"),
            r#"#!/bin/sh
case "$1 $2" in
'container exists') exit 1 ;;
'container inspect') exit 125 ;;
'volume inspect') echo '[]' ;;
'ps --all')
    if grep -q purgePending "$HOME/sshpod/config.yaml"; then chmod 300 "$HOME/sshpod"; fi ;;
*) exit 99 ;;
esac
"#,
        )?;
        command.arg("--purge");
        " --purge"
    } else {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o300))?;
        ""
    };
    let output = command.output();
    fs::set_permissions(&directory, fs::Permissions::from_mode(mode))?;
    let output = output?;
    let warning = String::from_utf8(output.stderr.clone())?;
    let report = success(output)?;
    assert!(report.contains("provider \"remote\""), "{report}");
    assert_eq!(checkout(&f).exists(), !purge);
    assert!(
        warning.contains("could not sync")
            && warning.contains(&format!("sshpod delete demo --provider remote{flag} again")),
        "{warning}"
    );
    let saved: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    assert!(saved.pointer("/workspaces/demo/targets/remote").is_none());
    assert!(saved.pointer("/workspaces/demo/targets/second").is_some());
    Ok(())
}

#[test]
fn unreadable_trees_are_kept_even_on_a_pending_retry() -> Result<()> {
    // Root opens every directory, so it never meets an unreadable checkout.
    if rustix::process::getuid().is_root() {
        return Ok(());
    }
    for directory in ["", ".git/hooks"] {
        let f = setup()?;
        if directory.is_empty() {
            pending(&f, "")?;
        }
        let path = checkout(&f).join(directory);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o100))?;
        let output = delete(&f, true);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        let report = success(output?)?;
        assert!(
            report.contains("checkout: kept (cannot read or search")
                && report.contains("binding: removed"),
            "{report}"
        );
        assert!(checkout(&f).join(".git").is_dir());
    }
    Ok(())
}

#[test]
fn a_missing_or_damaged_receipt_affects_only_that_purge() -> Result<()> {
    let f = setup()?;
    pending(&f, "")?;
    let tree = quarantine(&f)?;
    fs::remove_file(receipts(&f))?;
    let sentinel = "fedcba9876543210fedcba9876543210";
    for damage in [
        None,
        Some(format!("bindings:\n  demo:\n    remote: [{sentinel}\n")),
    ] {
        if let Some(document) = &damage {
            fs::write(receipts(&f), document)?;
        }
        for args in [&["provider", "list"][..], &["list"]] {
            success(f.command("remote").args(args).output()?)?;
        }
        let refused = delete(&f, true)?;
        let stderr = String::from_utf8(refused.stderr)?;
        assert!(!refused.status.success());
        assert!(
            stderr.contains("creation receipt")
                && stderr.contains("checkout-receipts.yaml")
                && stderr.contains("provider \"remote\"")
                && stderr.contains("preserve")
                && stderr.contains("rmdir")
                && stderr.contains("verified-empty .tree"),
            "{stderr}"
        );
        assert!(!stderr.contains(sentinel), "{stderr}");
    }
    assert!(tree.join("checkout/.git").is_dir());
    Ok(())
}

#[test]
fn status_reports_a_pending_purge_before_pending_hooks() -> Result<()> {
    let f = setup()?;
    pending(&f, "        pendingHook: postCreate\n")?;
    let text = success(
        f.command("remote")
            .env("STATE", "missing")
            .args(["status", "demo", "--provider", "remote"])
            .output()?,
    )?;
    assert!(
        text.contains(
            "checkout purge pending (run sshpod delete demo --provider remote --purge to finish it)"
        ),
        "{text}"
    );
    assert!(!text.contains("sshpod up"), "{text}");
    let json: Value = serde_json::from_str(&success(
        f.command("remote")
            .env("STATE", "missing")
            .args(["status", "demo", "--provider", "remote", "--output", "json"])
            .output()?,
    )?)?;
    assert_eq!(
        json.get("setup").and_then(Value::as_str),
        Some("pending-purge")
    );
    assert_eq!(
        json.get("recovery").and_then(Value::as_str),
        Some("sshpod delete demo --provider remote --purge")
    );
    Ok(())
}

#[test]
fn an_unsupported_layout_from_shutdown_settles_with_the_checkout_kept() -> Result<()> {
    let f = setup()?;
    running_podman(
        &f,
        r#"mkdir "$checkout/linked" && printf 'gitdir: /elsewhere\n' > "$checkout/linked/.git" || exit 1"#,
    )?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (unsupported repository layout")
            && report.contains("binding: removed"),
        "{report}"
    );
    assert!(checkout(&f).join("linked/.git").is_file());
    Ok(())
}

#[test]
fn an_executable_git_setting_added_during_shutdown_needs_fresh_consent() -> Result<()> {
    let f = setup()?;
    let sentinel = f.0.join("fsmonitor-ran");
    let program = f.0.join("fsmonitor");
    script(&program, "#!/bin/sh\ntouch \"$HOME/fsmonitor-ran\"\n")?;
    running_podman(
        &f,
        r#"git -C "$checkout" config core.fsmonitor "$HOME/fsmonitor" || exit 1"#,
    )?;
    let changed = delete(&f, false)?;
    let stderr = String::from_utf8(changed.stderr)?;
    assert!(
        !changed.status.success() && stderr.contains("Git state changed"),
        "{stderr}"
    );
    assert!(checkout(&f).join(".git").is_dir());
    let report = success(delete(&f, true)?)?;
    assert!(report.contains("checkout: removed"), "{report}");
    assert!(!sentinel.exists());
    Ok(())
}

#[test]
fn a_pending_retry_never_touches_a_new_container_with_the_original_name() -> Result<()> {
    // A new workspace container, then an unmanaged one that status cannot
    // resolve; neither hides the command that finishes the purge.
    for labels in [
        r#"{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"remote"}"#,
        "{}",
    ] {
        let f = setup()?;
        pending(&f, "")?;
        script(
            &f.0.join("custom podman"),
            &r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/podman-calls"
case "$1 $2" in
'--version ') echo 'podman version fixture';;
'container inspect')
    if [ "$4" = '[{{json .ID}},{{json .Mounts}},{{json .Rootfs}}]' ]; then
        printf '["%s",[{"Type":"bind","Source":"/srv/elsewhere"}],""]\n' "$6"
    else
        printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":LABELS}}]' "$(printf 'c%.0s' $(seq 64))"
    fi;;
'container exists') exit 0;;
'ps --all') printf 'c%.0s' $(seq 64); echo;;
'volume inspect') echo '[]';;
*) exit 99;;
esac
"#
            .patch("LABELS", labels),
        )?;
        let recovery = "sshpod delete demo --provider remote --purge";
        let status = |json: bool| -> Result<String> {
            let mut command = f.command("remote");
            command.args(["status", "demo", "--provider", "remote"]);
            if json {
                command.args(["--output", "json"]);
            }
            success(command.output()?)
        };
        let text = status(false)?;
        assert!(text.contains(recovery), "{labels}: {text}");
        let json: Value = serde_json::from_str(&status(true)?)?;
        assert_eq!(
            json.get("setup").and_then(Value::as_str),
            Some("pending-purge")
        );
        assert_eq!(json.get("recovery").and_then(Value::as_str), Some(recovery));
        let secrets: Value = serde_json::from_str(&success(
            f.command("remote")
                .args([
                    "status",
                    "demo",
                    "--provider",
                    "remote",
                    "--secrets",
                    "--output",
                    "json",
                ])
                .output()?,
        )?)?;
        assert_eq!(secrets.get("setup"), Some(&json!("pending-purge")));
        assert_eq!(secrets.get("recovery"), Some(&json!(recovery)));
        assert_eq!(secrets.get("secrets"), Some(&Value::Null));
        let listing = success(f.command("remote").arg("list").output()?)?;
        assert!(listing.contains("demo\tremote\terror:remote"), "{listing}");
        let rows: Value = serde_json::from_str(&success(
            f.command("remote")
                .args(["list", "--output", "json"])
                .output()?,
        )?)?;
        let target = rows
            .pointer("/0/targets/0")
            .context("missing list target")?;
        assert_eq!(target.get("state"), Some(&json!("error")));
        assert_eq!(target.get("setup_pending"), Some(&json!(true)));
        let report = success(delete_command(&f, false).output()?)?;
        assert!(report.contains("checkout: removed"), "{report}");
        assert!(
            report
                .contains("container: runtime teardown completed in a previous attempt; current occupant untouched"),
            "{report}"
        );
        assert_eq!(json.get("state"), Some(&json!("error")));
        assert_eq!(secrets.get("state"), Some(&json!("error")));
        let calls = fs::read_to_string(f.0.join("podman-calls"))?;
        assert!(
            !calls
                .lines()
                .any(|call| call.starts_with("rm ") || call.starts_with("stop ")),
            "{calls}"
        );
    }
    Ok(())
}

#[test]
fn forced_purge_keeps_a_bare_repository_with_an_external_worktree() -> Result<()> {
    let f = setup()?;
    let bare = checkout(&f).join("tools.git");
    let bare_path = bare.to_str().context("bare path")?;
    let project = f.0.join("project");
    let external = f.0.join("external");
    fixture_git(
        &f.0,
        &[
            "clone",
            "-q",
            "--bare",
            project.to_str().context("project path")?,
            bare_path,
        ],
    )?;
    fixture_git(
        &f.0,
        &[
            "--git-dir",
            bare_path,
            "worktree",
            "add",
            "-q",
            external.to_str().context("external path")?,
            "topic",
        ],
    )?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (nested, bare or separated Git repository)"),
        "{report}"
    );
    fixture_git(&external, &["status", "--porcelain"])?;
    Ok(())
}
