//! Exercise the normal delete entry point with disposable provider data.

use crate::successful_stdout as success;
use std::fs;

use anyhow::Result;

use super::Fixture;

#[cfg(target_os = "linux")]
#[path = "purge_safety.rs"]
mod safety;

#[cfg(target_os = "linux")]
#[path = "purge_recovery.rs"]
mod recovery;

#[test]
fn ordinary_delete_keeps_source_and_preserves_output() -> Result<()> {
    let fixture = Fixture::new()?;
    let output = fixture
        .command("local")
        .env("STATE", "missing")
        .args(["delete", "demo", "--provider", "local"])
        .output()?;
    assert_eq!(
        success(output)?,
        "Deleted workspace \"demo\" on provider \"local\"\n"
    );
    assert!(fixture.0.join("project/.devcontainer.json").is_file());
    Ok(())
}

#[test]
fn force_requires_purge_and_unowned_sources_are_kept() -> Result<()> {
    let f = Fixture::new()?;
    let invalid = f
        .command("local")
        .args(["delete", "demo", "--force"])
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8(invalid.stderr)?.contains("--purge"));
    for (provider, reason) in [
        ("remote", "explicit provider path"),
        ("local", "local source"),
    ] {
        let delete = || {
            f.command(provider)
                .env("STATE", "missing")
                .args([
                    "delete",
                    "demo",
                    "--provider",
                    provider,
                    "--purge",
                    "--force",
                ])
                .output()
        };
        let report = success(delete()?)?;
        assert!(
            report.contains(&format!("checkout: kept ({reason})")),
            "{report}"
        );
        assert!(report.contains("volumes: kept"));
        assert!(success(delete()?)?.contains("target not configured"));
    }
    assert!(f.0.join("project/.devcontainer.json").is_file());
    Ok(())
}

#[test]
fn purging_a_missing_workspace_fails_like_plain_delete() -> Result<()> {
    let f = Fixture::new()?;
    let plain = f.command("local").args(["delete", "nosuch"]).output()?;
    let purge = f
        .command("local")
        .args(["delete", "nosuch", "--purge"])
        .output()?;
    assert!(!plain.status.success() && !purge.status.success());
    // Each progress line starts with the second it was written in, and the
    // two commands can run in different seconds.
    let untimed = |stderr: Vec<u8>| -> Result<Vec<String>> {
        Ok(String::from_utf8(stderr)?
            .lines()
            .map(|line| match line.split_once("] ") {
                Some((stamp, rest)) if stamp.starts_with('[') => rest.to_owned(),
                _ => line.to_owned(),
            })
            .collect())
    };
    let (plain, purge) = (untimed(plain.stderr)?, untimed(purge.stderr)?);
    assert!(
        plain.iter().any(|line| line.contains("nosuch")),
        "{plain:?}"
    );
    assert_eq!(purge, plain);
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) mod linux {
    use super::{Fixture, Result, fs, success};
    use crate::{DEMO_REMOTE_CHECKOUT, fixture_git, script, source};
    use anyhow::{Context, ensure};
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        process::{Command, Output},
    };

    pub(super) fn checkout(f: &Fixture) -> PathBuf {
        f.0.join(".local/share/sshpod/workspaces")
            .join(DEMO_REMOTE_CHECKOUT)
    }

    pub(super) fn receipts(f: &Fixture) -> PathBuf {
        f.0.join("sshpod/checkout-receipts.yaml")
    }

    /// The creation receipt the client saved for the fixture target.
    pub(super) fn token(f: &Fixture) -> Result<String> {
        fs::read_to_string(receipts(f))?
            .split(|c: char| !c.is_ascii_hexdigit())
            .find(|word| word.len() == 32)
            .map(str::to_owned)
            .context("missing ownership receipt")
    }

    pub(super) fn setup() -> Result<Fixture> {
        let f = source::git_fixture()?;
        success(source::up_at_ref(&f, Some("topic"), None)?)?;
        token(&f)?;
        absent_podman(&f)?;
        Ok(f)
    }

    /// A provider with no containers and no named volumes.
    pub(crate) fn absent_podman(f: &Fixture) -> Result<()> {
        script(
            &f.0.join("custom podman"),
            r#"#!/bin/sh
case "$1 $2" in
  'container exists') exit 1 ;;
  'container inspect') exit 125 ;;
  'volume inspect') echo '[]' ;;
  'ps --all')
    [ "$*" = "ps --all --quiet --no-trunc" ] || exit 1
    # Occupy every temporary name of one file's next save by the deleter.
    for file in config checkout-receipts; do
        if [ -f "$HOME/fail-save-$file" ] && grep -q purgePending "$HOME/sshpod/config.yaml"; then
            read -r pid < "$HOME/deleter"
            i=0
            while [ "$i" -lt 128 ]; do
                : > "$HOME/sshpod/$file.tmp.$pid.$i"
                i=$((i + 1))
            done
        fi
    done
    exit 0 ;;
  *) exit 99 ;;
esac
"#,
        )
    }

    pub(super) fn delete(f: &Fixture, force: bool) -> Result<Output> {
        Ok(delete_command(f, force).output()?)
    }

    pub(super) fn delete_command(f: &Fixture, force: bool) -> Command {
        // setsid gives this test the same consent behavior under an interactive runner.
        let mut command = f.command_with("remote", Command::new("setsid"));
        command
            .args([
                "sh",
                "-c",
                r#"echo $$ > "$HOME/deleter"; exec "$@""#,
                "fixture",
            ])
            .arg(env!("CARGO_BIN_EXE_sshpod"))
            .args(["delete", "demo", "--provider", "remote", "--purge"]);
        if force {
            command.arg("--force");
        }
        command
    }

    /// Run a purge on a pseudo-terminal and answer the prompt with `yes` or EOF.
    pub(super) fn on_terminal(f: &Fixture, reply: &str) -> Result<Output> {
        Ok(f.command_with("remote", Command::new("python3"))
            .args([
                "-I",
                "-c",
                r#"
import errno, os, pty, select, sys
pid, terminal = pty.fork()
if pid == 0:
    os.execv(sys.argv[1], [sys.argv[1], "delete", "demo", "--provider", "remote", "--purge"])
log = bytearray()
sent = False
while select.select([terminal], [], [], 10)[0]:
    try:
        chunk = os.read(terminal, 4096)
    except OSError as error:
        if error.errno == errno.EIO: break
        raise
    if not chunk: break
    log.extend(chunk)
    if not sent and b"Type yes to confirm" in log:
        os.write(terminal, b"yes\n" if sys.argv[2] == "yes" else b"\x04")
        sent = True
else:
    os.kill(pid, 9)
os.close(terminal)
_, status = os.waitpid(pid, 0)
sys.stdout.buffer.write(log)
sys.exit(os.waitstatus_to_exitcode(status))
"#,
                env!("CARGO_BIN_EXE_sshpod"),
                reply,
            ])
            .output()?)
    }

    #[test]
    fn legacy_binding_without_a_creation_receipt_keeps_its_checkout() -> Result<()> {
        let f = source::git_fixture()?;
        let settings = f.0.join("sshpod/config.yaml");
        let providers = fs::read_to_string(&settings)?;
        fs::write(
            &settings,
            format!(
                "{providers}workspaces:\n  demo:\n    targets:\n      remote:\n        source: '{}'\n",
                source::URL
            ),
        )?;
        let legacy = f.0.join(".local/share/sshpod/workspaces/demo-remote");
        fs::create_dir_all(&legacy)?;
        fs::write(legacy.join("work"), "keep")?;
        let output = f
            .command("remote")
            .env("STATE", "missing")
            .args(["delete", "demo", "--purge", "--force"])
            .output()?;
        assert!(success(output)?.contains("no matching creation receipt"));
        assert!(legacy.join("work").exists());
        Ok(())
    }

    #[test]
    fn another_client_reusing_the_same_leaf_revokes_exclusivity() -> Result<()> {
        let f = setup()?;
        // A second client has the same binding but not the creation receipt.
        let owner = fs::read(receipts(&f))?;
        fs::remove_file(receipts(&f))?;
        // It reaches the checkout before runtime inspection.
        let _output = f.command("remote").args(["up", "demo"]).output()?;
        fs::write(receipts(&f), owner)?;
        assert!(success(delete(&f, true)?)?.contains("another binding"));
        assert!(checkout(&f).is_dir());
        Ok(())
    }

    #[test]
    fn clean_published_checkout_can_be_removed_without_a_terminal() -> Result<()> {
        let f = setup()?;
        let report = success(delete(&f, false)?)?;
        assert!(report.contains("checkout: removed"), "{report}");
        assert!(!checkout(&f).exists());
        Ok(())
    }

    #[test]
    fn no_terminal_aborts_before_removal_and_force_can_authorize_dirty_work() -> Result<()> {
        let f = setup()?;
        let path = checkout(&f);
        fs::write(path.join("work"), "unsaved")?;
        let output = delete(&f, false)?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains("confirm interactively"));
        assert!(path.join("work").exists());
        assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("purgePending"));
        assert!(success(delete(&f, true)?)?.contains("checkout: removed"));
        Ok(())
    }

    #[test]
    fn same_origin_reuse_has_no_destructive_authority() -> Result<()> {
        let f = source::git_fixture()?;
        let path = checkout(&f);
        fs::create_dir_all(path.parent().context("missing fixture parent")?)?;
        fixture_git(
            &f.0,
            &[
                "clone",
                "-q",
                "-b",
                "topic",
                "project",
                path.to_str().context("checkout path")?,
            ],
        )?;
        fixture_git(&path, &["remote", "set-url", "origin", source::URL])?;
        success(source::up_at_ref(&f, None, None)?)?;
        assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains("checkoutToken"));
        let output = f
            .command("remote")
            .env("STATE", "missing")
            .args(["delete", "demo", "--purge", "--force"])
            .output()?;
        assert!(success(output)?.contains("no matching creation receipt"));
        assert!(path.join(".git").is_dir());
        Ok(())
    }

    #[test]
    fn terminal_eof_aborts_and_an_affirmative_answer_authorizes_the_observed_tree() -> Result<()> {
        let f = setup()?;
        let path = checkout(&f);
        fs::write(path.join("work"), "unsaved")?;
        let refused = on_terminal(&f, "eof")?;
        assert!(!refused.status.success());
        assert!(path.join("work").exists());
        let report = success(on_terminal(&f, "yes")?)?;
        assert!(report.contains("checkout: removed"), "{report}");
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn shutdown_time_changes_require_fresh_consent() -> Result<()> {
        let f = setup()?;
        let path = checkout(&f);
        script(
            &f.0.join("custom podman"),
            r#"#!/bin/sh
case "$1 $2" in
'container inspect')
    [ ! -f "$HOME/removed" ] || exit 125
    printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"remote"}}}]' "$CID";;
'container exists') [ ! -f "$HOME/removed" ];;
'ps --all') if [ ! -f "$HOME/removed" ]; then echo "$CID"; fi;;
'volume inspect') echo '[]';;
'rm --force')
    [ "$3" = -- ] && [ "$4" = "$CID" ] || exit 1
    touch "$HOME/removed"
    for checkout in "$HOME/.local/share/sshpod/workspaces/"demo-remote.*; do touch "$checkout/shutdown-write" || exit 1; done;;
*) exit 99;;
esac
"#,
        )?;
        let output = delete(&f, false)?;
        let detail = String::from_utf8(output.stderr)?;
        assert!(
            !output.status.success() && detail.contains("Git state changed"),
            "{detail}"
        );
        assert!(path.join("shutdown-write").exists());
        assert!(success(delete(&f, true)?)?.contains("checkout: removed"));
        Ok(())
    }

    #[test]
    fn partial_purge_blocks_lifecycle_and_resumes_without_touching_a_replacement() -> Result<()> {
        let f = setup()?;
        let path = checkout(&f);
        let blocked = path.join("blocked");
        fs::create_dir(&blocked)?;
        fs::write(blocked.join("work"), "work")?;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o500))?;
        if rustix::process::getuid().is_root() {
            // Root can unlink inside a read-only directory. Inject the same
            // filesystem error for root-run CI at the recursive unlink boundary.
            script(
                &f.0.join("python3"),
                r#"#!/usr/bin/python3
import os, sys
args = sys.argv[1:]
if args[:3] == ["-I", "-S", "-c"]:
    args[3] = """import os
unlink = os.unlink
def reject_work(name, **args):
    if name == "work": raise PermissionError()
    return unlink(name, **args)
os.unlink = reject_work
""" + args[3]
os.execv("/usr/bin/python3", ["python3"] + args)
"#,
            )?;
        }
        let out = delete(&f, true)?;
        if f.0.join("python3").exists() {
            fs::remove_file(f.0.join("python3"))?;
        }
        ensure!(!out.status.success() && String::from_utf8(out.stderr)?.contains("pending"));
        assert!(!path.exists());
        let disk: serde_json::Value =
            serde_saphyr::from_str(&fs::read_to_string(f.0.join("sshpod/config.yaml"))?)?;
        assert_eq!(
            disk.pointer("/workspaces/demo/targets/remote/purgePending")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        let owners = path
            .parent()
            .context("missing parent")?
            .join(".sshpod-owners");
        let tree = fs::read_dir(owners)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "tree"))
            .context("missing quarantine")?;
        fs::set_permissions(
            tree.join("checkout/blocked"),
            fs::Permissions::from_mode(0o700),
        )?;
        fs::create_dir(&path)?;
        fs::write(path.join("replacement"), "keep")?;
        for args in [
            &["up", "demo"][..],
            &["ssh", "demo"],
            &["exec", "demo", "--", "true"],
            &["rebuild", "demo"],
            &["delete", "demo"],
            &["provider", "delete", "remote"],
        ] {
            let result = f.command("remote").args(args).output()?;
            assert!(!result.status.success());
            assert!(
                String::from_utf8(result.stderr)?.contains("purge"),
                "{args:?}"
            );
        }
        assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
        assert!(!tree.exists());
        assert!(path.join("replacement").exists());
        Ok(())
    }

    #[test]
    fn lost_final_binding_save_retries_without_touching_replacement() -> Result<()> {
        let f = setup()?;
        let path = checkout(&f);
        fs::write(f.0.join("fail-save-config"), "")?;
        let out = delete(&f, true)?;
        assert!(!out.status.success());
        assert!(String::from_utf8(out.stderr)?.contains("binding removal failed"));
        assert!(!path.exists());
        fs::create_dir(&path)?;
        assert!(success(delete(&f, false)?)?.contains("checkout: already absent"));
        assert!(path.is_dir());
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[test]
fn fixed_provider_operations() -> Result<()> {
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/fixtures/purge_provider.py"])
        .output()?;
    success(output)?;
    Ok(())
}

#[test]
fn compose_reports_checkout_and_volumes_kept() -> Result<()> {
    use super::compose::{fixture, workspace_command};
    let f = fixture()?;
    success(workspace_command(&f, "local", "up", &[])?)?;
    let report = success(workspace_command(
        &f,
        "local",
        "delete",
        &["--purge", "--force"],
    )?)?;
    assert!(report.contains("checkout: kept (Compose target)"));
    assert!(report.contains("volumes: kept"));
    let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(saved.contains("retainedComposeProjects:"));
    Ok(())
}

#[test]
fn compose_report_names_what_project_teardown_removed() -> Result<()> {
    use super::compose::{fixture, workspace_command};
    let f = fixture()?;
    success(workspace_command(&f, "local", "up", &[])?)?;
    // The workspace service is gone; a sibling service and a network remain.
    fs::remove_file(f.0.join("compose-state"))?;
    fs::write(f.0.join("compose-sibling"), "b".repeat(64))?;
    fs::write(f.0.join("compose-networks"), "project_default\n")?;
    let report = success(workspace_command(&f, "local", "delete", &["--purge"])?)?;
    assert!(
        report.contains(
            "container: removed Compose project (1 Compose container and 1 network found before teardown)"
        ),
        "{report}"
    );
    assert!(!f.0.join("compose-sibling").exists());
    assert!(!f.0.join("compose-networks").exists());
    Ok(())
}
