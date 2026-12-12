use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};

use super::*;
use crate::{config::Store, provider::Provider};

const HOLDER: &str = "config::lock::tests::lock_holder_process";
const READY: &str = "sshpod-lock-holder-ready";
const TARGET_BUSY: &str =
    "workspace \"demo\" on provider \"local\" is busy with another sshpod operation";
const CONFIGURATION_BUSY: &str =
    "another sshpod operation holds the configuration lock; retry after it finishes";

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// A private, uniquely named directory under `/tmp` rather than
    /// `$TMPDIR`: macOS temporary directories are long enough to push agent
    /// socket fixtures past the platform's socket path limit.
    pub(crate) fn new() -> Result<Self> {
        let output = Command::new("mktemp")
            .args(["-d", "/tmp/sshpod-test.XXXXXXXXXX"])
            .output()?;
        ensure!(output.status.success(), "mktemp failed");
        Ok(Self(PathBuf::from(
            String::from_utf8(output.stdout)?.trim(),
        )))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.0);
    }
}

/// This test binary re-run as a separate process that holds one lock.
struct Holder {
    child: Child,
    stdout: BufReader<ChildStdout>,
}

impl Holder {
    fn spawn(directory: &Path, kind: &str, hold: Option<Duration>) -> Result<Self> {
        let mut command = Command::new(env::current_exe()?);
        command
            .args(["--exact", HOLDER, "--nocapture", "--test-threads=1", "-q"])
            .env("SSHPOD_LOCK_HOLDER", kind)
            .env("SSHPOD_LOCK_HOLDER_DIR", directory)
            .env_remove("SSHPOD_LOCK_HOLDER_MS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(hold) = hold {
            command.env("SSHPOD_LOCK_HOLDER_MS", hold.as_millis().to_string());
        }
        let mut child = command.spawn()?;
        let mut stdout = BufReader::new(child.stdout.take().context("holder stdout")?);
        // Wait for the holder to report the lock instead of for a delay.
        let mut line = String::new();
        while line.trim_end() != READY {
            line.clear();
            ensure!(
                stdout.read_line(&mut line)? > 0,
                "lock holder exited before locking"
            );
        }
        Ok(Self { child, stdout })
    }

    fn release(mut self) -> Result<()> {
        drop(self.child.stdin.take());
        self.stdout.read_to_end(&mut Vec::new())?;
        ensure!(self.child.wait()?.success(), "lock holder failed");
        Ok(())
    }

    fn kill(mut self) -> Result<()> {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _kill = self.child.kill();
        let _reap = self.child.wait();
    }
}

#[test]
fn lock_holder_process() -> Result<()> {
    // A no-op unless another test runs this binary as a separate lock holder.
    let (Some(directory), Ok(kind)) = (
        env::var_os("SSHPOD_LOCK_HOLDER_DIR"),
        env::var("SSHPOD_LOCK_HOLDER"),
    ) else {
        return Ok(());
    };
    let directory = PathBuf::from(directory);
    let _guard = match kind.as_str() {
        "configuration" => configuration(&directory)?,
        "target" => target(&directory, "demo", "local")?,
        "provider" => provider(&directory, "local", Access::Shared)?,
        _ => bail!("unknown lock kind {kind:?}"),
    };
    let mut stdout = std::io::stdout();
    writeln!(stdout, "{READY}")?;
    stdout.flush()?;
    if let Ok(milliseconds) = env::var("SSHPOD_LOCK_HOLDER_MS") {
        thread::sleep(Duration::from_millis(milliseconds.parse()?));
    } else {
        std::io::stdin().read_to_end(&mut Vec::new())?;
    }
    Ok(())
}

fn expect_error(result: Result<LockGuard>, what: &str) -> Result<anyhow::Error> {
    match result {
        Ok(_) => bail!("{what} was locked unexpectedly"),
        Err(error) => Ok(error),
    }
}

#[test]
fn distinct_targets_lock_concurrently_and_the_same_target_is_refused() -> Result<()> {
    let temp = TempDir::new()?;
    let directory = temp.path();
    let holder = Holder::spawn(directory, "target", None)?;
    let _other_workspace = target(directory, "other", "local")?;
    let _other_provider = target(directory, "demo", "remote")?;
    let _first_user = provider(directory, "local", Access::Shared)?;
    let _second_user = provider(directory, "local", Access::Shared)?;

    let busy = expect_error(target(directory, "demo", "local"), "the busy target")?;
    assert_eq!(busy.to_string(), TARGET_BUSY);

    holder.release()?;
    let _reacquired = target(directory, "demo", "local")?;
    Ok(())
}

#[test]
fn provider_deletion_fails_fast_against_a_target_in_use() -> Result<()> {
    let temp = TempDir::new()?;
    let directory = temp.path();
    let holder = Holder::spawn(directory, "provider", None)?;
    let busy = expect_error(
        provider(directory, "local", Access::Exclusive),
        "the provider in use",
    )?;
    assert_eq!(
        busy.to_string(),
        "provider \"local\" is in use by another sshpod operation"
    );
    let _unrelated = provider(directory, "remote", Access::Exclusive)?;

    holder.release()?;
    let deleting = provider(directory, "local", Access::Exclusive)?;
    expect_error(
        provider(directory, "local", Access::Shared),
        "a provider being deleted",
    )?;
    drop(deleting);
    Ok(())
}

#[test]
fn terminating_a_holder_releases_its_lock() -> Result<()> {
    let temp = TempDir::new()?;
    let directory = temp.path();
    let holder = Holder::spawn(directory, "target", None)?;
    expect_error(target(directory, "demo", "local"), "the held target")?;
    holder.kill()?;
    let _after = target(directory, "demo", "local")?;
    Ok(())
}

#[test]
fn a_commit_waits_for_a_brief_configuration_holder() -> Result<()> {
    let temp = TempDir::new()?;
    let store = Store::new(temp.path().join("config.yaml"));
    let holder = Holder::spawn(temp.path(), "configuration", Some(Duration::from_secs(1)))?;
    expect_error(
        configuration_within(temp.path(), Duration::ZERO),
        "the held configuration",
    )?;
    store.commit(|config| {
        config.add_provider(
            "spare",
            Provider::Local {
                podman: "/usr/bin/podman".into(),
            },
        )
    })?;
    holder.release()?;
    assert!(store.load()?.providers.contains_key("spare"));
    Ok(())
}

#[test]
fn a_commit_gives_up_after_the_configuration_wait() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("config.yaml");
    let holder = Holder::spawn(temp.path(), "configuration", None)?;
    let Err(error) = Store::new(path.clone()).commit(|_| Ok(())) else {
        bail!("commit succeeded while another process held the configuration lock");
    };
    holder.release()?;
    assert_eq!(error.to_string(), CONFIGURATION_BUSY);
    assert!(LockError::is_configuration_busy(&error));
    assert!(!path.exists(), "a refused commit wrote the configuration");
    Ok(())
}

#[test]
fn real_lock_failures_are_reported_as_io_errors() -> Result<()> {
    let temp = TempDir::new()?;
    let missing = temp.path().join("missing");
    let error = expect_error(configuration(&missing), "a missing directory")?;
    assert!(!LockError::is_configuration_busy(&error));
    assert!(error.to_string().starts_with("cannot lock "), "{error}");
    assert!(
        error
            .chain()
            .any(|cause| cause.downcast_ref::<io::Error>().is_some()),
        "{error:?}"
    );
    Ok(())
}

#[test]
fn creates_a_private_directory_and_private_lock_files() -> Result<()> {
    let temp = TempDir::new()?;
    let _guard = target(temp.path(), "demo", "local")?;
    let locks = temp.path().join(LOCK_DIRECTORY);
    assert_eq!(
        fs::symlink_metadata(&locks)?.permissions().mode() & 0o777,
        0o700
    );
    for entry in fs::read_dir(&locks)? {
        let metadata = fs::symlink_metadata(entry?.path())?;
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o077, 0);
    }
    Ok(())
}

#[test]
fn creates_the_configuration_lock_private() -> Result<()> {
    let temp = TempDir::new()?;
    let _guard = configuration(temp.path())?;
    let metadata = fs::symlink_metadata(temp.path().join(CONFIGURATION_LOCK))?;
    assert!(metadata.is_file());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn refuses_a_symlinked_lock_directory() -> Result<()> {
    let temp = TempDir::new()?;
    let elsewhere = temp.path().join("elsewhere");
    DirBuilder::new().mode(0o700).create(&elsewhere)?;
    symlink(&elsewhere, temp.path().join(LOCK_DIRECTORY))?;
    let error = expect_error(
        target(temp.path(), "demo", "local"),
        "a symlinked directory",
    )?;
    assert!(error.to_string().contains("not a directory"), "{error}");
    assert_eq!(fs::read_dir(&elsewhere)?.count(), 0);
    Ok(())
}

#[test]
fn refuses_a_lock_directory_other_users_can_reach() -> Result<()> {
    let temp = TempDir::new()?;
    let locks = temp.path().join(LOCK_DIRECTORY);
    fs::create_dir(&locks)?;
    fs::set_permissions(&locks, fs::Permissions::from_mode(0o755))?;
    let error = expect_error(target(temp.path(), "demo", "local"), "a loose directory")?;
    assert!(
        error.to_string().contains("other users have access"),
        "{error}"
    );
    assert_eq!(fs::read_dir(&locks)?.count(), 0);
    Ok(())
}

#[test]
fn refuses_symlinked_lock_files() -> Result<()> {
    let temp = TempDir::new()?;
    let locks = temp.path().join(LOCK_DIRECTORY);
    DirBuilder::new().mode(0o700).create(&locks)?;
    let victim = temp.path().join("victim");
    fs::write(&victim, "keep")?;
    symlink(
        &victim,
        locks.join(lock_name("target", &["demo", "local"])?),
    )?;
    symlink(&victim, temp.path().join(CONFIGURATION_LOCK))?;

    let error = expect_error(target(temp.path(), "demo", "local"), "a symlinked file")?;
    assert!(error.to_string().contains("symbolic link"), "{error}");
    let error = expect_error(configuration(temp.path()), "a symlinked config.lock")?;
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert_eq!(fs::read_to_string(&victim)?, "keep");
    Ok(())
}

#[test]
fn refuses_a_lock_path_that_is_not_a_regular_file() -> Result<()> {
    let temp = TempDir::new()?;
    let locks = temp.path().join(LOCK_DIRECTORY);
    DirBuilder::new().mode(0o700).create(&locks)?;
    let fifo = locks.join(lock_name("provider", &["local"])?);
    ensure!(
        Command::new("mkfifo").arg(&fifo).status()?.success(),
        "mkfifo failed"
    );
    let error = expect_error(
        provider(temp.path(), "local", Access::Shared),
        "a named pipe",
    )?;
    assert!(error.to_string().contains("not a regular file"), "{error}");
    Ok(())
}

#[test]
fn refuses_a_lock_directory_that_is_a_regular_file() -> Result<()> {
    let temp = TempDir::new()?;
    let locks = temp.path().join(LOCK_DIRECTORY);
    fs::write(&locks, "keep")?;
    for (what, result) in [
        ("target", target(temp.path(), "demo", "local")),
        ("provider", provider(temp.path(), "local", Access::Shared)),
    ] {
        let error = expect_error(result, what)?;
        assert!(
            matches!(error.downcast_ref(), Some(LockError::Insecure { .. })),
            "{what}: {error:?}"
        );
        assert!(
            error
                .to_string()
                .contains("not a directory; remove it so sshpod can recreate it"),
            "{what}: {error}"
        );
    }
    assert_eq!(fs::read_to_string(&locks)?, "keep");
    Ok(())
}

#[test]
fn refuses_a_configuration_lock_that_is_a_fifo_or_a_directory() -> Result<()> {
    for kind in ["fifo", "directory"] {
        let temp = TempDir::new()?;
        let path = temp.path().join(CONFIGURATION_LOCK);
        if kind == "fifo" {
            ensure!(
                Command::new("mkfifo").arg(&path).status()?.success(),
                "mkfifo failed"
            );
        } else {
            fs::create_dir(&path)?;
        }
        let error = expect_error(configuration(temp.path()), kind)?;
        assert!(
            matches!(error.downcast_ref(), Some(LockError::Insecure { .. })),
            "{kind}: {error:?}"
        );
        assert!(
            error
                .to_string()
                .contains("config.lock: not a regular file"),
            "{kind}: {error}"
        );
        assert!(!LockError::is_configuration_busy(&error), "{kind}");
    }
    Ok(())
}

#[test]
fn hostile_and_long_names_stay_inside_the_lock_directory() -> Result<()> {
    let temp = TempDir::new()?;
    let long = "x".repeat(4096);
    let names = [
        "../../escape",
        "a/b",
        "/",
        "\n",
        "..",
        "\u{fc}",
        long.as_str(),
    ];
    let mut guards = Vec::new();
    for name in names {
        guards.push(target(temp.path(), name, name)?);
        guards.push(provider(temp.path(), name, Access::Shared)?);
    }
    let top: Vec<_> = fs::read_dir(temp.path())?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<Result<_, _>>()?;
    assert_eq!(top, [LOCK_DIRECTORY]);
    let mut count = 0;
    for entry in fs::read_dir(temp.path().join(LOCK_DIRECTORY))? {
        let name = entry?.file_name();
        let name = name.to_str().context("lock file name is not UTF-8")?;
        let digest = name
            .strip_prefix("target-")
            .or_else(|| name.strip_prefix("provider-"))
            .and_then(|rest| rest.strip_suffix(".lock"))
            .context("unexpected lock file name")?;
        assert!(
            digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "{name}"
        );
        count += 1;
    }
    assert_eq!(count, names.len() * 2);
    Ok(())
}

#[test]
fn targets_whose_names_sanitize_alike_use_different_locks() -> Result<()> {
    for (left, right) in [
        (["foo.bar", "local"], ["foo-bar", "local"]),
        (["a", "b-c"], ["a-b", "c"]),
    ] {
        assert_ne!(lock_name("target", &left)?, lock_name("target", &right)?);
    }
    let temp = TempDir::new()?;
    let _dotted = target(temp.path(), "foo.bar", "local")?;
    let _hyphenated = target(temp.path(), "foo-bar", "local")?;
    let _split_provider = target(temp.path(), "a", "b-c")?;
    let _split_workspace = target(temp.path(), "a-b", "c")?;
    Ok(())
}
