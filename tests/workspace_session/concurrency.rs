//! Lifecycle commands for different targets run concurrently in separate
//! processes. A Podman fixture parks one process at a chosen call through a
//! pair of named pipes, so every interleaving below is deterministic.

use crate::Patch as _;
use std::{
    fmt::Write,
    fs::{self, DirBuilder, File},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    DEMO_LOCAL, Fixture, fixture_git,
    naming::{assert_running_as, container, container_count},
    script,
};

/// Parks the first matching Podman call (any call unless `HOLD_ON` names
/// one) until the test writes to the release pipe.
const HOLD: &str = r#"if [ -n "${HOLD:-}" ] && [ ! -e "$HOLD/held" ] && { [ -z "${HOLD_ON:-}" ] || [ "$1" = "$HOLD_ON" ]; }; then
    : > "$HOLD/held"
    echo ready > "$HOLD/ready"
    read -r _ < "$HOLD/release"
fi
"#;
const TARGET_BUSY: &str =
    "workspace \"demo\" on provider \"local\" is busy with another sshpod operation";
const CONFIGURATION_BUSY: &str = "holds the configuration lock";
/// From the staged create until the rollback removes that candidate, occupy
/// every temporary name the next configuration save of the parent sshpod
/// could use, so those saves fail with a genuine write error.
const BLOCK_SAVES: &str = r#"if [ -n "${BLOCK_SAVES:-}" ]; then
    case "$1 ${2:-}" in
        "create "*)
            n=0
            while [ "$n" -lt 128 ]; do
                : > "$BLOCK_SAVES/config.tmp.$PPID.$n"
                n=$((n + 1))
            done ;;
        "rm --force") rm -f -- "$BLOCK_SAVES/config.tmp.$PPID."* ;;
    esac
fi
"#;
const DOTFILES: &str =
    "dotfiles:\n  repository: https://example.invalid/personal.git\n  script: bootstrap.sh\n";
/// Stands in for Podman and Git: records that it ran and fails.
const REFUSE: &str = "#!/bin/sh\n: > \"$HOME/runtime-called\"\nexit 99\n";
/// The legacy name both `a` on `b-c` and `a-b` on `c` derive.
const SHARED_LEGACY: &str = "sshpod-a-b-c";

fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    let podman = include_str!("../fixtures/podman-rebuild.sh").replacen(
        "set -eu\n",
        &format!("set -eu\n{HOLD}"),
        1,
    );
    script(&f.0.join("custom podman"), &podman)?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine"}"#,
    )?;
    Ok(f)
}

fn sshpod(f: &Fixture, args: &[&str]) -> Command {
    let mut command = f.command("local");
    command.current_dir(f.0.join("project")).args(args);
    command
}

fn succeed(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn fail(output: Output) -> Result<String> {
    ensure!(
        !output.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

fn settings(f: &Fixture) -> Result<String> {
    Ok(fs::read_to_string(f.0.join("sshpod/config.yaml"))?)
}

fn config(f: &Fixture) -> Result<serde_json::Value> {
    Ok(serde_saphyr::from_str(&settings(f)?)?)
}

/// Hold the configuration lock as an earlier release or another commit would.
fn hold_configuration_lock(f: &Fixture) -> Result<File> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(f.0.join("sshpod/config.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

fn has_target(config: &serde_json::Value, workspace: &str) -> bool {
    config
        .pointer(&format!("/workspaces/{workspace}/targets/local"))
        .is_some()
}

/// An sshpod process parked inside its operation, with its guards held.
struct Parked {
    child: Option<Child>,
    directory: PathBuf,
}

impl Parked {
    fn start(f: &Fixture, name: &str, command: &mut Command, on: Option<&str>) -> Result<Self> {
        let directory = f.0.join(format!("hold-{name}"));
        fs::create_dir(&directory)?;
        for pipe in ["ready", "release"] {
            ensure!(
                Command::new("mkfifo")
                    .arg(directory.join(pipe))
                    .status()?
                    .success(),
                "mkfifo failed"
            );
        }
        command
            .env("HOLD", &directory)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match on {
            Some(call) => command.env("HOLD_ON", call),
            None => command.env_remove("HOLD_ON"),
        };
        let mut child = command.spawn()?;
        let ready = directory.join("ready");
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || sender.send(fs::read_to_string(ready).is_ok()));
        // The fixture writes only once sshpod reaches the parked Podman call.
        match receiver.recv_timeout(Duration::from_secs(60)) {
            Ok(true) => Ok(Self {
                child: Some(child),
                directory,
            }),
            outcome => {
                child.kill()?;
                if outcome.is_err() {
                    // Unblock the reader of a process that never reached Podman.
                    fs::write(directory.join("ready"), "")?;
                }
                let output = child.wait_with_output()?;
                bail!(
                    "sshpod never reached the parked Podman call: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            }
        }
    }

    fn release(mut self) -> Result<Output> {
        fs::write(self.directory.join("release"), "go\n")?;
        let child = self.child.take().context("parked process already reaped")?;
        Ok(child.wait_with_output()?)
    }

    fn kill(mut self) -> Result<()> {
        let mut child = self.child.take().context("parked process already reaped")?;
        child.kill()?;
        child.wait()?;
        // Let the orphaned Podman fixture finish.
        fs::write(self.directory.join("release"), "go\n")?;
        Ok(())
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _kill = child.kill();
            let _reap = child.wait();
            let release = self.directory.join("release");
            thread::spawn(move || fs::write(release, "go\n"));
        }
    }
}

#[test]
fn other_targets_and_provider_add_proceed_while_one_target_is_busy() -> Result<()> {
    let f = fixture()?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    succeed(sshpod(&f, &["up", "other", "--provider", "local"]).output()?)?;

    let parked = Parked::start(
        &f,
        "down",
        &mut sshpod(&f, &["down", "demo", "--provider", "local"]),
        None,
    )?;
    succeed(sshpod(&f, &["down", "other", "--provider", "local"]).output()?)?;
    let busy = fail(sshpod(&f, &["down", "demo", "--provider", "local"]).output()?)?;
    assert!(busy.contains(TARGET_BUSY), "{busy}");
    let in_use = fail(sshpod(&f, &["provider", "delete", "local"]).output()?)?;
    assert!(
        in_use.contains("provider \"local\" is in use by another sshpod operation"),
        "{in_use}"
    );
    succeed(sshpod(&f, &["provider", "add", "spare", "--type", "local"]).output()?)?;
    succeed(parked.release()?)?;

    let saved = config(&f)?;
    assert!(saved.pointer("/providers/spare").is_some());
    assert!(saved.pointer("/providers/local").is_some());
    Ok(())
}

#[test]
fn interleaved_commits_from_separate_processes_keep_every_change() -> Result<()> {
    for park_startup in [true, false] {
        let f = fixture()?;
        succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
        succeed(sshpod(&f, &["up", "other", "--provider", "local"]).output()?)?;
        // A stopped container makes the next `up` write hook checkpoints.
        succeed(sshpod(&f, &["down", "demo", "--provider", "local"]).output()?)?;
        let mut startup = sshpod(&f, &["up", "demo", "--provider", "local"]);
        let mut removal = sshpod(&f, &["delete", "other", "--provider", "local"]);
        let (parked, mut other) = if park_startup {
            (Parked::start(&f, "up", &mut startup, None)?, removal)
        } else {
            (Parked::start(&f, "delete", &mut removal, None)?, startup)
        };
        // Both parked operations loaded the configuration before these commits.
        succeed(other.output()?)?;
        succeed(sshpod(&f, &["up", "fresh", "--provider", "local"]).output()?)?;
        succeed(sshpod(&f, &["provider", "add", "spare", "--type", "local"]).output()?)?;
        succeed(parked.release()?)?;

        let saved = config(&f)?;
        let order = if park_startup { "startup" } else { "delete" };
        assert!(has_target(&saved, "demo"), "{order} lost demo");
        assert!(!has_target(&saved, "other"), "{order} resurrected other");
        assert!(has_target(&saved, "fresh"), "{order} lost the insert");
        assert!(saved.pointer("/providers/spare").is_some(), "{order}");
        assert!(
            saved
                .pointer("/workspaces/demo/targets/local/pendingHook")
                .is_none(),
            "{order}"
        );
        let demo = container(&f, DEMO_LOCAL)?.context("demo container is missing")?;
        assert_eq!(fs::read_to_string(demo.join("state"))?, "running\n");
    }
    Ok(())
}

#[test]
fn a_configuration_lock_timeout_after_a_runtime_change_preserves_containers() -> Result<()> {
    let f = fixture()?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    let original = container(&f, DEMO_LOCAL)?.context("missing original container")?;

    let parked = Parked::start(
        &f,
        "rebuild",
        &mut sshpod(&f, &["rebuild", "demo", "--provider", "local"]),
        Some("create"),
    )?;
    // The journal is on disk; the staged container is created only after
    // another process takes the configuration lock.
    assert!(settings(&f)?.contains("rebuild:"));
    let lock = hold_configuration_lock(&f)?;
    let output = parked.release()?;
    drop(lock);

    let stderr = fail(output)?;
    assert!(stderr.contains(CONFIGURATION_BUSY), "{stderr}");
    assert!(
        stderr.contains("Retry sshpod rebuild demo --provider local"),
        "{stderr}"
    );
    assert_eq!(container_count(&f)?, 2, "a container was removed");
    assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
    assert_eq!(
        fs::read_to_string(original.join("name"))?,
        format!("{DEMO_LOCAL}\n")
    );

    let recovered = succeed(sshpod(&f, &["rebuild", "demo", "--provider", "local"]).output()?)?;
    assert!(
        recovered.contains("restored original container"),
        "{recovered}"
    );
    assert_eq!(container_count(&f)?, 1);
    assert!(original.exists());
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn a_configuration_lock_timeout_before_a_runtime_change_leaves_nothing_to_recover() -> Result<()> {
    let f = fixture()?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    let original = container(&f, DEMO_LOCAL)?.context("missing original container")?;

    // The first Podman call follows the locked load and precedes the journal.
    let parked = Parked::start(
        &f,
        "rebuild",
        &mut sshpod(&f, &["rebuild", "demo", "--provider", "local"]),
        None,
    )?;
    let lock = hold_configuration_lock(&f)?;
    let output = parked.release()?;
    drop(lock);

    let stderr = fail(output)?;
    assert!(stderr.contains(CONFIGURATION_BUSY), "{stderr}");
    assert_eq!(container_count(&f)?, 1, "a container was created");
    assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
    assert!(!settings(&f)?.contains("rebuild:"));

    let rebuilt = succeed(sshpod(&f, &["rebuild", "demo", "--provider", "local"]).output()?)?;
    assert!(rebuilt.contains("rebuilt and started"), "{rebuilt}");
    assert_eq!(container_count(&f)?, 1);
    assert!(!original.exists());
    Ok(())
}

#[test]
fn a_configuration_write_error_after_a_runtime_change_rolls_back() -> Result<()> {
    let f = fixture()?;
    let podman = f.0.join("custom podman");
    let blocking = fs::read_to_string(&podman)?.replacen(
        "mkdir -p containers\n",
        &format!("mkdir -p containers\n{BLOCK_SAVES}"),
        1,
    );
    script(&podman, &blocking)?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    let original = container(&f, DEMO_LOCAL)?.context("missing original container")?;

    let stderr = fail(
        sshpod(&f, &["rebuild", "demo", "--provider", "local"])
            .env("BLOCK_SAVES", f.0.join("sshpod"))
            .output()?,
    )?;
    assert!(
        stderr.contains("cannot allocate a temporary configuration file"),
        "{stderr}"
    );
    assert!(
        stderr.contains("rebuild failed; restored original workspace container"),
        "{stderr}"
    );
    assert!(!stderr.contains(CONFIGURATION_BUSY), "{stderr}");
    assert_eq!(container_count(&f)?, 1, "the candidate was kept");
    assert_eq!(fs::read_to_string(original.join("state"))?, "running\n");
    assert_eq!(
        fs::read_to_string(original.join("name"))?,
        format!("{DEMO_LOCAL}\n")
    );
    assert!(!settings(&f)?.contains("rebuild:"));
    Ok(())
}

#[test]
fn every_entry_point_fails_fast_on_a_busy_target() -> Result<()> {
    let f = fixture()?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    let parked = Parked::start(
        &f,
        "up",
        &mut sshpod(&f, &["up", "demo", "--provider", "local"]),
        None,
    )?;
    for args in [
        &["up", "demo", "--provider", "local"][..],
        &["rebuild", "demo", "--provider", "local"],
        &["down", "demo", "--provider", "local"],
        &["delete", "demo", "--provider", "local"],
        &["ssh", "demo", "--provider", "local", "--start"],
    ] {
        let busy = fail(sshpod(&f, args).output()?)?;
        assert!(busy.contains(TARGET_BUSY), "{args:?}: {busy}");
    }
    succeed(parked.release()?)?;
    assert_eq!(container_count(&f)?, 1);
    assert!(has_target(&config(&f)?, "demo"));
    Ok(())
}

/// A personal dotfiles repository with two installers: `bootstrap.sh`
/// creates `$HOME/installed` and `other.sh` creates `$HOME/other`.
fn personal_dotfiles(f: &Fixture) -> Result<PathBuf> {
    let repo = f.0.join("personal");
    fs::create_dir(&repo)?;
    fixture_git(&repo, &["init", "-q"])?;
    fs::write(repo.join("bootstrap.sh"), ": > \"$HOME/installed\"\n")?;
    fs::write(repo.join("other.sh"), ": > \"$HOME/other\"\n")?;
    fixture_git(&repo, &["add", "bootstrap.sh", "other.sh"])?;
    fixture_git(
        &repo,
        &["commit", "--no-gpg-sign", "-qm", "Add personal setup"],
    )?;
    Ok(repo)
}

/// Let the configured dotfiles URL clone the local repository.
fn clone_dotfiles_from<'a>(command: &'a mut Command, repo: &Path) -> &'a mut Command {
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", repo.display()),
        )
        .env("GIT_CONFIG_VALUE_0", "https://example.invalid/personal.git")
}

#[test]
fn a_new_target_installs_the_dotfiles_its_first_checkpoint_saved() -> Result<()> {
    for add in [true, false] {
        let f = fixture()?;
        f.configure_linux_move()?;
        let repo = personal_dotfiles(&f)?;
        let path = f.0.join("sshpod/config.yaml");
        let without = settings(&f)?;
        let with = format!("{DOTFILES}{without}");
        if !add {
            fs::write(&path, &with)?;
        }
        let mut up = sshpod(&f, &["up", "fresh", "--provider", "local"]);
        clone_dotfiles_from(&mut up, &repo);
        // The first Podman call precedes the first checkpoint of the target.
        let parked = Parked::start(&f, "fresh", &mut up, None)?;
        fs::write(&path, if add { &with } else { &without })?;
        succeed(parked.release()?)?;

        let inherited = config(&f)?
            .pointer("/targetOptions/fresh/local/inheritDotfiles")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        assert_eq!(inherited, add, "saved decision, dotfiles added: {add}");
        assert_eq!(
            f.0.join("installed").exists(),
            add,
            "installer run, dotfiles added: {add}"
        );
    }
    Ok(())
}

#[test]
fn a_rebuild_installs_the_dotfiles_its_journal_checkpoint_saved() -> Result<()> {
    for change in [true, false] {
        let f = fixture()?;
        f.configure_linux_move()?;
        let repo = personal_dotfiles(&f)?;
        let path = f.0.join("sshpod/config.yaml");
        fs::write(&path, format!("{DOTFILES}{}", settings(&f)?))?;
        let mut up = sshpod(&f, &["up", "fresh", "--provider", "local"]);
        succeed(clone_dotfiles_from(&mut up, &repo).output()?)?;
        fs::remove_file(f.0.join("installed"))?;

        let mut rebuild = sshpod(&f, &["rebuild", "fresh", "--provider", "local"]);
        clone_dotfiles_from(&mut rebuild, &repo);
        // The first Podman call follows the locked load and precedes the journal.
        let parked = Parked::start(&f, "rebuild", &mut rebuild, None)?;
        let before = settings(&f)?;
        let edited = if change {
            before.patch("script: bootstrap.sh\n", "script: other.sh\n")
        } else {
            before.patch(DOTFILES, "")
        };
        ensure!(edited != before, "the dotfiles were not edited: {before}");
        fs::write(&path, &edited)?;
        let stdout = succeed(parked.release()?)?;
        assert!(stdout.contains("rebuilt and started"), "{stdout}");

        assert!(
            !f.0.join("installed").exists(),
            "the stale installer ran, dotfiles changed: {change}"
        );
        assert_eq!(
            f.0.join("other").exists(),
            change,
            "installer run, dotfiles changed: {change}"
        );
        let saved = config(&f)?;
        assert_eq!(
            saved.pointer("/dotfiles/script").and_then(Value::as_str),
            change.then_some("other.sh")
        );
        assert_eq!(
            saved
                .pointer("/targetOptions/fresh/local/inheritDotfiles")
                .and_then(Value::as_bool),
            Some(true)
        );
    }
    Ok(())
}

/// `foo.bar` and `foo-bar` on `local`, both recording the same `recorded`
/// container name or checkout leaf.
fn colliding_settings(f: &Fixture, recorded: &str) -> Result<String> {
    let original = settings(f)?;
    let providers = original
        .split("workspaces:")
        .next()
        .context("missing fixture providers")?;
    let root = f.0.display();
    let colliding = format!(
        "{providers}workspaces:\n  foo.bar:\n    targets:\n      local:\n        source: '{root}/project'\n  foo-bar:\n    targets:\n      local:\n        source: '{root}/project'\ntargetOptions:\n  foo.bar:\n    local:\n      {recorded}\n  foo-bar:\n    local:\n      {recorded}\n"
    );
    fs::write(f.0.join("sshpod/config.yaml"), &colliding)?;
    Ok(colliding)
}

#[test]
fn recorded_name_collisions_are_refused_before_podman_or_git() -> Result<()> {
    for recorded in [
        "containerName: sshpod-foo-bar-local",
        "checkout: foo-bar-local",
    ] {
        let f = fixture()?;
        let colliding = colliding_settings(&f, recorded)?;
        let podman = f.0.join("custom podman");
        let runtime = fs::read_to_string(&podman)?;
        script(&podman, REFUSE)?;
        script(&f.0.join("git"), REFUSE)?;
        for workspace in ["foo.bar", "foo-bar"] {
            for args in [
                &["up", workspace, "--provider", "local"][..],
                &["down", workspace, "--provider", "local"],
                &["rebuild", workspace, "--provider", "local"],
                &["ssh", workspace, "--provider", "local", "--start"],
            ] {
                let refused = fail(sshpod(&f, args).output()?)?;
                assert!(
                    refused.contains("also records")
                        && refused.contains("\"foo.bar\"")
                        && refused.contains("\"foo-bar\""),
                    "{args:?}: {refused}"
                );
            }
        }
        assert!(
            !f.0.join("runtime-called").exists(),
            "{recorded}: Podman or Git ran"
        );
        assert_eq!(settings(&f)?, colliding);

        // Deleting one of the targets is the remedy.
        script(&podman, &runtime)?;
        fs::remove_file(f.0.join("git"))?;
        succeed(sshpod(&f, &["delete", "foo-bar", "--provider", "local"]).output()?)?;
        succeed(sshpod(&f, &["up", "foo.bar", "--provider", "local"]).output()?)?;
    }
    Ok(())
}

fn section<'a>(
    config: &'a mut Value,
    name: &str,
) -> Result<&'a mut serde_json::Map<String, Value>> {
    config
        .get_mut(name)
        .and_then(Value::as_object_mut)
        .with_context(|| format!("missing {name}"))
}

#[test]
fn deleting_a_colliding_target_keeps_the_container_of_the_other() -> Result<()> {
    const SHARED: &str = "sshpod-foo-bar-local";
    let f = fixture()?;
    let path = f.0.join("sshpod/config.yaml");
    colliding_settings(&f, &format!("containerName: {SHARED}"))?;
    // Create the first target's container while it records the name alone,
    // then restore the second binding. JSON is YAML, so the file stays valid.
    let mut saved = config(&f)?;
    let mut second = Vec::with_capacity(2);
    for name in ["workspaces", "targetOptions"] {
        let entry = section(&mut saved, name)?
            .remove("foo-bar")
            .with_context(|| format!("missing {name} of the second target"))?;
        second.push((name, entry));
    }
    fs::write(&path, serde_json::to_string(&saved)?)?;
    succeed(sshpod(&f, &["up", "foo.bar", "--provider", "local"]).output()?)?;
    let kept = container(&f, SHARED)?.context("missing the first container")?;
    let mut saved = config(&f)?;
    for (name, entry) in second {
        section(&mut saved, name)?.insert("foo-bar".to_owned(), entry);
    }
    fs::write(&path, serde_json::to_string(&saved)?)?;
    let refused = fail(sshpod(&f, &["up", "foo.bar", "--provider", "local"]).output()?)?;
    assert!(refused.contains("also records"), "{refused}");

    let output = sshpod(&f, &["delete", "foo-bar", "--provider", "local"]).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    succeed(output)?;
    assert!(
        stderr.contains(&format!(
            "Container \"{SHARED}\" belongs to workspace \"foo.bar\" on provider \"local\" and was kept"
        )),
        "{stderr}"
    );
    assert_running_as(&kept, SHARED)?;
    assert_eq!(container_count(&f)?, 1);
    let saved = config(&f)?;
    assert!(has_target(&saved, "foo.bar"), "the other binding was lost");
    assert!(!has_target(&saved, "foo-bar"), "the binding was kept");
    assert_eq!(
        saved
            .pointer("/targetOptions/foo.bar/local/containerName")
            .and_then(Value::as_str),
        Some(SHARED)
    );

    // The remaining target is no longer refused and reaches its container.
    succeed(sshpod(&f, &["up", "foo.bar", "--provider", "local"]).output()?)?;
    assert_running_as(&kept, SHARED)?;
    assert_eq!(container_count(&f)?, 1);
    Ok(())
}

/// Hold a provider lock as a `provider delete` does from its first read of
/// the configuration through its commit.
fn hold_provider_lock(f: &Fixture, provider: &str) -> Result<File> {
    let directory = f.0.join("sshpod/locks");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let mut name = String::from("provider-");
    for byte in Sha256::digest(serde_json::to_vec(&[provider])?) {
        write!(name, "{byte:02x}")?;
    }
    name.push_str(".lock");
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(name))?;
    lock.try_lock()?;
    Ok(lock)
}

#[test]
fn a_provider_delete_in_progress_refuses_a_second_delete_and_a_re_add() -> Result<()> {
    const BUSY: &str = "provider \"extra\" is in use by another sshpod operation";
    let f = fixture()?;
    let podman = f.0.join("custom podman");
    let podman = podman.to_str().context("fixture path is not UTF-8")?;
    let add = [
        "provider", "add", "extra", "--type", "local", "--podman", podman,
    ];
    succeed(sshpod(&f, &add).output()?)?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "extra"]).output()?)?;
    let path = f.0.join("sshpod/config.yaml");
    let before = settings(&f)?;

    let deleting = hold_provider_lock(&f, "extra")?;
    let refused = fail(sshpod(&f, &["provider", "delete", "extra"]).output()?)?;
    assert!(refused.contains(BUSY), "{refused}");
    let refused = fail(sshpod(&f, &add).output()?)?;
    assert!(refused.contains("already exists"), "{refused}");
    let refused = fail(sshpod(&f, &["up", "demo", "--provider", "extra"]).output()?)?;
    assert!(refused.contains(BUSY), "{refused}");
    assert_eq!(settings(&f)?, before);

    // Once the held delete has committed, a second delete still never reads
    // the configuration while the first holds the lock: it is refused as
    // busy, not as a missing provider.
    let committed = before.patch("extra:", "spare:");
    ensure!(
        committed != before,
        "the provider was not renamed: {before}"
    );
    fs::write(&path, &committed)?;
    let refused = fail(sshpod(&f, &["provider", "delete", "extra"]).output()?)?;
    assert!(refused.contains(BUSY), "{refused}");
    assert_eq!(settings(&f)?, committed);

    fs::write(&path, &before)?;
    drop(deleting);
    succeed(sshpod(&f, &["provider", "delete", "extra"]).output()?)?;
    assert!(config(&f)?.pointer("/providers/extra").is_none());
    assert!(
        config(&f)?
            .pointer("/workspaces/demo/targets/extra")
            .is_none()
    );
    Ok(())
}

fn compose_up(f: &Fixture, (workspace, provider): (&str, &str)) -> Command {
    let mut command = f.command(provider);
    command
        .env("COMPOSE_OWNER", workspace)
        .current_dir(f.0.join("project"))
        .args(["up", workspace, "--provider", provider]);
    command
}

/// Forget the single stack the Compose fixture models.
fn remove_compose_stack(f: &Fixture) -> Result<()> {
    for file in [
        "compose-state",
        "compose-project",
        "compose-override",
        "compose-events",
    ] {
        let path = f.0.join(file);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Two providers that reach one Podman and two bindings, `a` on `b-c` and
/// `a-b` on `c`, whose legacy service names are both [`SHARED_LEGACY`].
fn compose_targets_config(f: &Fixture, target_options: &str) -> String {
    let root = f.0.display();
    format!(
        "providers:\n  b-c:\n    type: local\n    podman: '{root}/custom podman'\n  c:\n    type: local\n    podman: '{root}/custom podman'\nworkspaces:\n  a:\n    targets:\n      b-c:\n        source: '{root}/project'\n  a-b:\n    targets:\n      c:\n        source: '{root}/project'\n{target_options}"
    )
}

/// Create the stack of `target` under the shared legacy name and return its
/// saved Compose state as `targetOptions` YAML without the recorded name, as
/// an earlier release saved it.
fn legacy_compose_state(f: &Fixture, target: (&str, &str)) -> Result<String> {
    let (workspace, provider) = target;
    let path = f.0.join("sshpod/config.yaml");
    let entry = format!("  {workspace}:\n    {provider}:\n");
    fs::write(
        &path,
        compose_targets_config(
            f,
            &format!("targetOptions:\n{entry}      containerName: {SHARED_LEGACY}\n"),
        ),
    )?;
    succeed(compose_up(f, target).output()?)?;
    let saved = config(f)?;
    let state = saved
        .pointer(&format!("/targetOptions/{workspace}/{provider}/compose"))
        .and_then(Value::as_object)
        .context("missing Compose state")?;
    let yaml = legacy_compose_yaml(&entry, state)?;
    remove_compose_stack(f)?;
    Ok(yaml)
}

fn legacy_compose_yaml(entry: &str, state: &serde_json::Map<String, Value>) -> Result<String> {
    let mut yaml = format!("{entry}      compose:\n");
    for key in [
        "project",
        "file",
        "fingerprint",
        "source_key",
        "feature_image",
    ] {
        let Some(value) = state.get(key) else {
            continue;
        };
        let value = value.as_str().context("non-string Compose state")?;
        writeln!(yaml, "        {key}: '{value}'")?;
    }
    // Preserve relabel_checkout so it stays consistent with the saved fingerprint on SELinux hosts.
    if let Some(relabel) = state.get("relabel_checkout") {
        let relabel = relabel.as_bool().context("non-boolean relabel_checkout")?;
        writeln!(yaml, "        relabel_checkout: {relabel}")?;
    }
    Ok(yaml)
}

#[test]
fn legacy_compose_state_keeps_relabel_matching_fingerprint_on_selinux_hosts() -> Result<()> {
    let current = serde_json::json!({
        "project": "sshpod-legacy",
        "file": "/checkout/compose.yaml",
        "fingerprint": "compose-v2:legacy",
        "source_key": "legacy-source",
        "relabel_checkout": true,
        "recovery": {"user": "1000:1000"},
    });
    let state = current.as_object().context("Compose state")?;
    let yaml = legacy_compose_yaml("  demo:\n    local:\n", state)?;
    let legacy: Value = serde_saphyr::from_str(&yaml)?;
    let expected = serde_json::json!({"demo":{"local":{"compose":{
        "project":"sshpod-legacy", "file":"/checkout/compose.yaml",
        "fingerprint":"compose-v2:legacy", "source_key":"legacy-source",
        "relabel_checkout": true
    }}}});
    assert_eq!(legacy, expected);
    Ok(())
}

#[test]
fn legacy_compose_targets_sharing_a_name_across_providers_never_both_start() -> Result<()> {
    let f = super::compose::fixture()?;
    let podman = f.0.join("custom podman");
    let holding =
        fs::read_to_string(&podman)?.replacen("set -eu\n", &format!("set -eu\n{HOLD}"), 1);
    script(&podman, &holding)?;
    let (first, second) = (("a", "b-c"), ("a-b", "c"));
    let mut options = String::from("targetOptions:\n");
    for target in [first, second] {
        options.push_str(&legacy_compose_state(&f, target)?);
    }
    let legacy = compose_targets_config(&f, &options);

    for (index, (parked, finished)) in [(first, second), (second, first)].into_iter().enumerate() {
        fs::write(f.0.join("sshpod/config.yaml"), &legacy)?;
        remove_compose_stack(&f)?;
        // The first Compose call plans the stack after the parked target
        // resolved the free legacy name and before its first checkpoint.
        let held = Parked::start(
            &f,
            &format!("compose-{index}"),
            &mut compose_up(&f, parked),
            Some("compose"),
        )?;
        succeed(compose_up(&f, finished).output()?)?;
        let refused = fail(held.release()?)?;
        assert!(
            refused.contains("also records")
                && refused.contains(&format!("{:?}", parked.0))
                && refused.contains(&format!("{:?}", finished.0)),
            "{parked:?}: {refused}"
        );
        assert_eq!(
            fs::read_to_string(f.0.join("compose-events"))?,
            "-- app db\n"
        );

        let saved = config(&f)?;
        let name = |(workspace, provider): (&str, &str)| {
            saved
                .pointer(&format!(
                    "/targetOptions/{workspace}/{provider}/containerName"
                ))
                .and_then(Value::as_str)
        };
        assert_eq!(name(finished), Some(SHARED_LEGACY));
        assert_eq!(name(parked), None);
    }
    Ok(())
}

#[test]
fn terminating_an_operation_releases_its_target() -> Result<()> {
    let f = fixture()?;
    succeed(sshpod(&f, &["up", "demo", "--provider", "local"]).output()?)?;
    let parked = Parked::start(
        &f,
        "down",
        &mut sshpod(&f, &["down", "demo", "--provider", "local"]),
        None,
    )?;
    fail(sshpod(&f, &["down", "demo", "--provider", "local"]).output()?)?;
    parked.kill()?;
    succeed(sshpod(&f, &["down", "demo", "--provider", "local"]).output()?)?;
    Ok(())
}

#[test]
fn concurrent_targets_whose_names_sanitize_alike_never_share_a_container() -> Result<()> {
    let f = fixture()?;
    let podman = f.0.join("custom podman");
    let podman = podman.to_str().context("fixture path is not UTF-8")?;
    for provider in ["b-c", "c"] {
        succeed(
            sshpod(
                &f,
                &[
                    "provider", "add", provider, "--type", "local", "--podman", podman,
                ],
            )
            .output()?,
        )?;
    }
    for (index, (left, right)) in [
        (("foo.bar", "local"), ("foo-bar", "local")),
        (("a", "b-c"), ("a-b", "c")),
    ]
    .into_iter()
    .enumerate()
    {
        let before = container_count(&f).unwrap_or(0);
        let parked = Parked::start(
            &f,
            &format!("alias-{index}"),
            &mut sshpod(&f, &["up", left.0, "--provider", left.1]),
            Some("create"),
        )?;
        succeed(sshpod(&f, &["up", right.0, "--provider", right.1]).output()?)?;
        succeed(parked.release()?)?;
        assert_eq!(container_count(&f)?, before + 2);

        let saved = config(&f)?;
        let name = |(workspace, provider): (&str, &str)| {
            saved
                .pointer(&format!(
                    "/targetOptions/{workspace}/{provider}/containerName"
                ))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .context("missing recorded container name")
        };
        let (dotted, hyphenated) = (name(left)?, name(right)?);
        assert_ne!(dotted, hyphenated);
        for recorded in [&dotted, &hyphenated] {
            assert!(container(&f, recorded)?.is_some(), "{recorded} is missing");
        }
    }
    Ok(())
}

#[test]
fn many_targets_and_provider_changes_all_finish() -> Result<()> {
    const WORKSPACES: [&str; 6] = ["w0", "w1", "w2", "w3", "w4", "w5"];
    let f = fixture()?;
    succeed(sshpod(&f, &["provider", "add", "extra", "--type", "local"]).output()?)?;
    for workspace in WORKSPACES {
        succeed(sshpod(&f, &["up", workspace, "--provider", "local"]).output()?)?;
        succeed(sshpod(&f, &["down", workspace, "--provider", "local"]).output()?)?;
    }
    let mut children = Vec::with_capacity(WORKSPACES.len() + 2);
    for workspace in WORKSPACES {
        children.push(
            sshpod(&f, &["up", workspace, "--provider", "local"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
    }
    for args in [
        ["provider", "add", "spare", "--type", "local"].as_slice(),
        &["provider", "delete", "extra"],
    ] {
        children.push(
            sshpod(&f, args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
    }
    for child in children {
        succeed(child.wait_with_output()?)?;
    }

    let saved = config(&f)?;
    assert!(saved.pointer("/providers/spare").is_some());
    assert!(saved.pointer("/providers/extra").is_none());
    for workspace in WORKSPACES {
        assert!(has_target(&saved, workspace), "{workspace} was lost");
        assert!(
            saved
                .pointer(&format!(
                    "/workspaces/{workspace}/targets/local/pendingHook"
                ))
                .is_none(),
            "{workspace} kept a pending hook"
        );
    }
    Ok(())
}
