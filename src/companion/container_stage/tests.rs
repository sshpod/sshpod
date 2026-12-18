//! Exercise staging through the real executor and shell scripts, with fake
//! SSH and Podman transports. A subprocess isolates fixture environment.

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Barrier,
    thread,
};

use anyhow::Result;
use rustix::process::{Signal, getegid, geteuid, kill_process, test_kill_process};

use crate::{
    companion::{
        cache::{ClientBinary, acquire_at},
        provider_stage,
        release::{sha256, tests::Fixture},
    },
    config::TempDir,
    identity::Ids,
    provider::Provider,
};

use super::*;

const FIXTURE_WORKER: &str = "companion::container_stage::tests::fixture_worker";
const ARCHITECTURE_TIMEOUT_CASE: &str = "architecture-timeout";
const CONTAINER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const IMAGE: &str = "fixture:image";
const IMAGE_ID: &str = "123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0";
const AGENT: &[u8] = br#"#!/bin/sh
case "${1:-}" in
    --version) printf 'fixture\n' ;;
    read) IFS= read -r input && printf '%s\n' "$input" ;;
    wait) printf '%s\n' "$$"; exec sleep 15 ;;
    *) exit 17 ;;
esac
"#;

fn fixture(case: &str) -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().canonicalize()?;
    let bin = root.join("bin");
    fs::create_dir(&bin)?;
    for (name, script) in [
        (
            "ssh",
            include_str!("../../../tests/fixtures/companion/ssh.sh"),
        ),
        (
            "curl",
            include_str!("../../../tests/fixtures/companion/curl.sh"),
        ),
        (
            "podman",
            include_str!("../../../tests/fixtures/companion/podman.sh"),
        ),
        (
            "chmod",
            include_str!("../../../tests/fixtures/companion/chmod.sh"),
        ),
        (
            "head",
            include_str!("../../../tests/fixtures/companion/head.sh"),
        ),
        (
            "mktemp",
            include_str!("../../../tests/fixtures/companion/mktemp.sh"),
        ),
        (
            "mv",
            include_str!("../../../tests/fixtures/companion/mv.sh"),
        ),
        (
            "id",
            include_str!("../../../tests/fixtures/companion/id.sh"),
        ),
        (
            "stat",
            include_str!("../../../tests/fixtures/companion/stat.sh"),
        ),
    ] {
        executable(&bin.join(name), script.as_bytes())?;
    }
    let search = env::var_os("PATH").context("test runner needs PATH")?;
    let path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&search)))?;
    let user = session_user();
    let short_timeout = if case == ARCHITECTURE_TIMEOUT_CASE {
        "1"
    } else {
        "0"
    };
    let output = Command::new(env::current_exe()?)
        .args(["--exact", FIXTURE_WORKER, "--nocapture"])
        .env("PATH", path)
        .env("FIXTURE", root)
        .env("COMPANION_CASE", case)
        .env("COMPANION_UID", user.uid.to_string())
        .env("COMPANION_GID", user.gid.to_string())
        .env("COMPANION_IMAGE_ID", IMAGE_ID)
        .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", short_timeout)
        .output()?;
    ensure!(
        output.status.success(),
        "companion fixture {case} failed\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn executable(path: &Path, content: &[u8]) -> Result<()> {
    fs::write(path, content)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o500))?;
    Ok(())
}

#[test]
fn container_arch_detection_and_image_fallback() -> Result<()> {
    fixture("architecture")
}

#[test]
fn stalled_container_arch_probe_times_out() -> Result<()> {
    fixture(ARCHITECTURE_TIMEOUT_CASE)
}

#[test]
fn bsd_stat_preserves_sticky_and_setgid_bits() -> Result<()> {
    let output = Command::new("/bin/sh")
        .args([
            "-ec",
            concat!(
                r#"
stat() {
    case "$1:$2:$3" in
        -f:%u:%p:/shared) printf '0:41777\n' ;;
        -f:%u:%p:/private) printf '123:40700\n' ;;
        -f:%u:%p:/setgid) printf '123:42700\n' ;;
        -f:%u:%Lp:/shared) printf '0:777\n' ;;
        -f:%u:%Lp:/private|-f:%u:%Lp:/setgid) printf '123:700\n' ;;
        *) return 1 ;;
    esac
}
"#,
                include_str!("../staging_common.sh"),
                r#"
metadata /shared
metadata /private
metadata /setgid
"#,
            ),
        ])
        .output()?;
    ensure!(output.status.success(), "BSD stat mode check: {output:?}");
    assert_eq!(output.stdout, b"0:1777\n123:700\n123:2700\n");
    Ok(())
}

#[test]
fn downloads_pinned_urls_and_enforces_an_independent_stdout_bound() -> Result<()> {
    fixture("https")
}

#[test]
fn stages_locally_and_reuses_persistent_cache_with_concurrent_writers() -> Result<()> {
    fixture("persistent")
}

#[test]
fn stages_once_over_ssh_and_reuses_the_provider_cache() -> Result<()> {
    fixture("ssh")
}

#[test]
fn falls_back_to_private_runtime_when_state_is_noexec_or_has_symlinks() -> Result<()> {
    fixture("runtime")
}

#[test]
fn uses_an_unpredictable_ephemeral_directory_and_cleans_it_on_exit_and_signal() -> Result<()> {
    fixture("ephemeral")
}

#[test]
fn all_read_only_candidates_fail_with_remediation_and_no_temp_files() -> Result<()> {
    fixture("read-only")
}

#[test]
fn provider_refuses_symlinks_and_unsafe_modes() -> Result<()> {
    fixture("provider-symlink")
}

#[test]
fn supports_system_aliases_but_refuses_a_user_link_in_the_chain() -> Result<()> {
    fixture("system-alias")
}

#[test]
fn provider_and_container_publish_when_mv_lacks_no_target_directory() -> Result<()> {
    fixture("busybox-mv")
}

#[test]
fn stages_as_default_named_and_numeric_container_users() -> Result<()> {
    fixture("session-users")
}

#[test]
fn fixture_worker() -> Result<()> {
    let Ok(case) = env::var("COMPANION_CASE") else {
        return Ok(());
    };
    let root = PathBuf::from(env::var_os("FIXTURE").context("missing fixture directory")?);
    let executor = Executor::new(
        "local-fixture",
        &Provider::Local {
            podman: root.join("bin/podman"),
        },
    );
    match case.as_str() {
        "architecture" => architecture(&root, &executor),
        ARCHITECTURE_TIMEOUT_CASE => architecture_timeout(&root, &executor),
        "https" => https(&root),
        _ => dispatch(&case, &root, &executor, Some(&session_user().to_string())),
    }
}

fn session_user() -> Ids {
    Ids {
        uid: geteuid().as_raw(),
        gid: getegid().as_raw(),
    }
}

fn https(root: &Path) -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_to(&root.join("assets"))?;
    let config = CompanionConfig {
        release_base_url: Some("https://mirror.test/releases/".into()),
        release_dir: None,
    };
    acquire_at(&config, &root.join("mirror-cache"), fixture.release())?;
    acquire_at(
        &CompanionConfig::default(),
        &root.join("default-cache"),
        fixture.release(),
    )?;
    assert_eq!(
        fs::read_to_string(root.join("downloads"))?,
        "https://mirror.test/releases/0.1.3/SHA256SUMS\nhttps://mirror.test/releases/0.1.3/fixture.tar.gz\nhttps://github.com/sshpod/agent/releases/download/0.1.3/SHA256SUMS\nhttps://github.com/sshpod/agent/releases/download/0.1.3/fixture.tar.gz\n"
    );
    fs::write(root.join("oversized"), "")?;
    let error = acquire_at(&config, &root.join("oversized-cache"), fixture.release())
        .err()
        .context("oversized download must fail")?;
    assert!(format!("{error:#}").contains("exceeds its size limit"));
    Ok(())
}

fn dispatch(case: &str, root: &Path, executor: &Executor, user: Option<&str>) -> Result<()> {
    for dir in ["home", "runtime", "state", "temp"] {
        fs::create_dir(root.join(dir))?;
        fs::set_permissions(root.join(dir), fs::Permissions::from_mode(0o700))?;
    }
    let digest = sha256(AGENT);
    let path = root.join("client agent");
    executable(&path, AGENT)?;
    let client = ClientBinary {
        path,
        bytes: AGENT.to_vec(),
        release: Release {
            binary_size: AGENT.len(),
            binary_sha256: &digest,
            ..Arch::X86_64.release()
        },
    };
    match case {
        "persistent" => persistent(root, executor, &client, user),
        "ssh" => ssh(root, &client, user),
        "runtime" => runtime(root, executor, &client, user),
        "ephemeral" => ephemeral(root, executor, &client, user),
        "read-only" => read_only(root, executor, &client, user),
        "provider-symlink" => provider_symlink(root, &client),
        "system-alias" => system_alias(root, executor, &client, user),
        "busybox-mv" => busybox_mv(root, &client, user),
        "session-users" => session_users(root, executor, &client, user),
        _ => bail!("unknown companion test case"),
    }
}

fn architecture(root: &Path, executor: &Executor) -> Result<()> {
    let set = |uname: &str, status: u8, image: &str| -> Result<()> {
        fs::write(root.join("uname-arch"), uname)?;
        fs::write(root.join("uname-status"), status.to_string())?;
        fs::write(root.join("image-arch"), image)?;
        fs::write(root.join("podman.log"), "")?;
        Ok(())
    };
    for (text, arch) in [
        ("x86_64\n", Arch::X86_64),
        ("aarch64\n", Arch::Aarch64),
        ("arm64", Arch::Aarch64),
    ] {
        set(text, 0, "riscv64")?;
        assert_eq!(detect_arch(executor, CONTAINER, IMAGE)?, arch);
        assert_eq!(fs::read_to_string(root.join("podman.log"))?, "uname\n");
    }
    for (status, image, arch) in [
        (127, "amd64\n", Arch::X86_64),
        (126, "arm64\n", Arch::Aarch64),
    ] {
        set("", status, image)?;
        assert_eq!(detect_arch(executor, CONTAINER, IMAGE)?, arch);
        assert_eq!(
            fs::read_to_string(root.join("podman.log"))?,
            "uname\ninspect\n"
        );
    }
    for image in [IMAGE_ID, &format!("sha256:{IMAGE_ID}")] {
        set("", 127, "arm64")?;
        assert_eq!(detect_arch(executor, CONTAINER, image)?, Arch::Aarch64);
        assert_eq!(
            fs::read_to_string(root.join("podman.log"))?,
            "uname\ninspect\n"
        );
    }
    for (text, status) in [("riscv64\n", 0), ("x86_64\naarch64", 0), ("", 125), ("", 1)] {
        set(text, status, "amd64")?;
        assert!(detect_arch(executor, CONTAINER, IMAGE).is_err());
        assert_eq!(fs::read_to_string(root.join("podman.log"))?, "uname\n");
    }
    set("", 127, "386")?;
    assert!(detect_arch(executor, CONTAINER, IMAGE).is_err());
    set("", 127, "amd64")?;
    assert!(detect_arch(executor, CONTAINER, "-untrusted").is_err());
    assert_eq!(fs::read_to_string(root.join("podman.log"))?, "uname\n");
    set(&"x".repeat(257), 0, "amd64")?;
    assert!(detect_arch(executor, CONTAINER, IMAGE).is_err());
    Ok(())
}

fn architecture_timeout(root: &Path, executor: &Executor) -> Result<()> {
    fs::write(root.join("slow-uname"), "")?;
    let error = detect_arch(executor, CONTAINER, IMAGE)
        .err()
        .context("uname should time out")?;
    assert!(format!("{:#}", anyhow::Error::from(error)).contains("timed out"));
    assert_eq!(fs::read_to_string(root.join("podman.log"))?, "uname\n");
    Ok(())
}

fn persistent(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let provider = provider_stage::stage(executor, client)?;
    assert_eq!(provider.parts().1, client.path);
    fs::write(root.join("no-state-env"), "")?;
    let expected = staged_path(&root.join("home/.local/state"), client);
    let start = Barrier::new(4);
    thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    stage(&provider, CONTAINER, user)
                })
            })
            .collect();
        for worker in workers {
            let staged = worker
                .join()
                .ok()
                .context("container staging worker stopped")??;
            assert_persistent(&staged, &expected)?;
        }
        Ok(())
    })?;
    let inode = fs::metadata(&expected)?;
    assert_persistent(&stage(&provider, CONTAINER, user)?, &expected)?;
    assert_eq!(inode.ino(), fs::metadata(&expected)?.ino());
    fs::set_permissions(&expected, fs::Permissions::from_mode(0o700))?;
    fs::write(&expected, vec![0; AGENT.len()])?;
    fs::set_permissions(&expected, fs::Permissions::from_mode(0o500))?;
    assert_persistent(&stage(&provider, CONTAINER, user)?, &expected)?;
    assert_eq!(
        fs::read_dir(expected.parent().context("missing parent")?)?.count(),
        1
    );
    Ok(())
}

fn remote() -> Executor {
    Executor::new(
        "ssh-fixture",
        &Provider::Ssh {
            host: "fixture".into(),
            podman: "podman".into(),
            ssh_args: Vec::new(),
        },
    )
}

fn ssh(root: &Path, client: &ClientBinary<'_>, user: Option<&str>) -> Result<()> {
    let remote = remote();
    let provider = provider_stage::stage(&remote, client)?;
    let path = provider.parts().1;
    assert!(path.starts_with(root.join("provider cache")));
    assert_eq!(fs::read(path)?, AGENT);
    assert_eq!(fs::read_to_string(root.join("uploads"))?, "upload\n");
    let hit = provider_stage::stage(&remote, client)?;
    assert_eq!(hit.parts().1, path);
    assert_eq!(fs::read_to_string(root.join("uploads"))?, "upload\n");

    // Staging will succeed even after the client executable is removed.
    fs::remove_file(&client.path)?;
    let expected = staged_path(&root.join("state"), client);
    assert_persistent(&stage(&hit, CONTAINER, user)?, &expected)?;
    assert_eq!(
        fs::read_to_string(root.join("ssh-container-stdin"))?.trim(),
        "0"
    );
    assert_eq!(fs::read_to_string(root.join("uploads"))?, "upload\n");

    // The provider checks the digest on cache hits and repairs corruption.
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    fs::write(path, vec![0; AGENT.len()])?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o500))?;
    let repaired = provider_stage::stage(&remote, client)?;
    assert_eq!(fs::read(repaired.parts().1)?, AGENT);
    assert_eq!(
        fs::read_to_string(root.join("uploads"))?,
        "upload\nupload\n"
    );
    Ok(())
}

fn provider_symlink(root: &Path, client: &ClientBinary<'_>) -> Result<()> {
    let remote = remote();
    let cache = root.join("provider cache");
    symlink(root.join("state"), &cache)?;
    assert!(provider_stage::stage(&remote, client).is_err());
    assert!(!root.join("uploads").exists());
    fs::remove_file(cache)?;
    let provider = provider_stage::stage(&remote, client)?;
    let path = provider.parts().1;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    assert!(provider_stage::stage(&remote, client).is_err());
    fs::remove_file(path)?;
    symlink(&client.path, path)?;
    assert!(provider_stage::stage(&remote, client).is_err());
    assert_eq!(fs::read_to_string(root.join("uploads"))?, "upload\n");
    Ok(())
}

fn system_alias(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let physical = root.join("platform/home");
    fs::create_dir(root.join("platform"))?;
    fs::rename(root.join("home"), &physical)?;
    let alias = root.join("home-alias");
    symlink("platform/home", &alias)?;
    fs::write(root.join("trusted-links"), format!("{}\n", alias.display()))?;
    for marker in [
        "home-alias-mode",
        "no-state-env",
        "no-runtime-env",
        "no-tmp-env",
    ] {
        fs::write(root.join(marker), "")?;
    }

    let remote = remote();
    let on_host = provider_stage::stage(&remote, client)?;
    assert!(on_host.parts().1.starts_with(physical.join(".cache")));
    let local = provider_stage::stage(executor, client)?;
    assert_persistent(
        &stage(&local, CONTAINER, user)?,
        &staged_path(&physical.join(".local/state"), client),
    )?;

    fs::remove_file(&alias)?;
    symlink("user-link", &alias)?;
    symlink(&physical, root.join("user-link"))?;
    assert!(provider_stage::stage(&remote, client).is_err());
    assert!(stage(&local, CONTAINER, user).is_err());
    Ok(())
}

fn busybox_mv(root: &Path, client: &ClientBinary<'_>, user: Option<&str>) -> Result<()> {
    fs::write(root.join("busybox-mv"), "")?;
    let remote = remote();
    let provider = provider_stage::stage(&remote, client)?;
    assert_eq!(fs::read(provider.parts().1)?, AGENT);
    assert_persistent(
        &stage(&provider, CONTAINER, user)?,
        &staged_path(&root.join("state"), client),
    )?;
    assert_eq!(
        fs::read_to_string(root.join("mv.log"))?,
        "reject-T\nportable\nreject-T\nportable\n"
    );
    Ok(())
}

fn session_users(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let provider = provider_stage::stage(executor, client)?;
    fs::write(root.join("log-user"), "")?;
    let expected = staged_path(&root.join("state"), client);
    for user in [None, Some("developer"), user, Some("0:0")] {
        assert_persistent(&stage(&provider, CONTAINER, user)?, &expected)?;
    }
    assert!(stage(&provider, CONTAINER, Some("--user=root")).is_err());
    assert_eq!(
        fs::read_to_string(root.join("session-users"))?,
        format!("default\ndeveloper\n{}\n0:0\n", session_user())
    );
    fs::write(root.join("uid-mismatch"), "")?;
    let error = stage(&provider, CONTAINER, Some("0:0"))
        .err()
        .context("numeric UID mismatch must fail")?;
    assert!(
        format!("{:#}", anyhow::Error::from(error))
            .contains("could not confirm the container session UID")
    );
    Ok(())
}

fn runtime(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let provider = provider_stage::stage(executor, client)?;
    fs::write(root.join("noexec-state"), "")?;
    let expected = staged_path(&root.join("runtime"), client);
    assert_persistent(&stage(&provider, CONTAINER, user)?, &expected)?;
    assert_eq!(
        fs::read_to_string(root.join("podman.log"))?,
        "state\nruntime\n"
    );
    let state_binary = staged_path(&root.join("state"), client);
    let state_dir = state_binary.parent().context("missing state directory")?;
    assert_eq!(fs::read_dir(state_dir)?.count(), 0);
    symlink(&client.path, &state_binary)?;
    assert_persistent(&stage(&provider, CONTAINER, user)?, &expected)?;
    assert!(state_binary.is_symlink());

    // A symlink at the runtime base rules out that fallback as well.
    fs::rename(root.join("runtime"), root.join("held-runtime"))?;
    symlink(root.join("held-runtime"), root.join("runtime"))?;
    fs::write(
        root.join("trusted-links"),
        format!("{}\n", root.join("runtime").display()),
    )?;
    let StagedBinary::Ephemeral { directory, .. } = stage(&provider, CONTAINER, user)? else {
        bail!("unsafe runtime path was used");
    };
    fs::remove_dir_all(directory)?;
    Ok(())
}

fn ephemeral(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let provider = provider_stage::stage(executor, client)?;
    fs::write(root.join("noexec-state"), "")?;
    fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o755))?;
    symlink("temp", root.join("tmp-alias"))?;
    fs::write(root.join("tmp-alias-mode"), "")?;
    fs::write(
        root.join("trusted-links"),
        format!("{}\n", root.join("tmp-alias").display()),
    )?;
    let staged = stage(&provider, CONTAINER, user)?;
    let dir = temporary_path(root, &staged)?;
    let args = staged.execution_args(&["read".into()]);
    let mut child = command(&args)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing fixture stdin")?
        .write_all(b"session input\n")?;
    let outcome = child.wait_with_output()?;
    assert!(outcome.status.success());
    assert_eq!(outcome.stdout, b"session input\n");
    assert!(!dir.exists());

    let staged = stage(&provider, CONTAINER, user)?;
    let next = temporary_path(root, &staged)?;
    assert_ne!(next, dir);
    let args = staged.execution_args(&["wait".into()]);
    let mut child = command(&args)?.stdout(Stdio::piped()).spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().context("missing wrapper stdout")?);
    let mut line = String::new();
    stdout.read_line(&mut line)?;
    let agent_pid =
        rustix::process::Pid::from_raw(line.trim().parse()?).context("invalid agent PID")?;
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id())?)
        .context("invalid fixture PID")?;
    kill_process(pid, Signal::TERM)?;
    assert_eq!(child.wait()?.code(), Some(143));
    assert!(test_kill_process(agent_pid).is_err());
    assert!(!next.exists());

    let staged = stage(&provider, CONTAINER, user)?;
    let dir = temporary_path(root, &staged)?;
    let args = staged
        .cleanup_args()
        .context("missing cleanup for abandoned staging")?;
    assert_eq!(
        args.get(4..).context("missing cleanup directory")?,
        [dir.to_str().context("invalid fixture path")?]
    );
    assert!(command(&args)?.status()?.success());
    assert!(!dir.exists());
    Ok(())
}

fn read_only(
    root: &Path,
    executor: &Executor,
    client: &ClientBinary<'_>,
    user: Option<&str>,
) -> Result<()> {
    let provider = provider_stage::stage(executor, client)?;
    fs::write(root.join("read-only"), "")?;
    let error = stage(&provider, CONTAINER, user)
        .err()
        .context("read-only directories must fail")?;
    let message = format!("{:#}", anyhow::Error::from(error));
    assert!(
        message.contains("no writable, executable location"),
        "{message}"
    );
    assert!(message.contains("XDG_STATE_HOME"));
    assert_eq!(fs::read_dir(root.join("temp"))?.count(), 0);
    assert_eq!(
        fs::read_to_string(root.join("podman.log"))?,
        "state\nruntime\nenvtmp\ntmp\nshm\nvartmp\n"
    );
    Ok(())
}

fn staged_path(base: &Path, client: &ClientBinary<'_>) -> PathBuf {
    base.join("sshpod-agent")
        .join(VERSION)
        .join(client.release.target)
        .join(BINARY)
}

fn assert_persistent(binary: &StagedBinary, expected: &Path) -> Result<()> {
    let StagedBinary::Persistent(path) = binary else {
        bail!("expected persistent staging");
    };
    assert_eq!(Path::new(path), expected);
    assert_eq!(fs::read(path)?, AGENT);
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o500);
    assert!(binary.cleanup_args().is_none());
    Ok(())
}

fn temporary_path(root: &Path, staged: &StagedBinary) -> Result<PathBuf> {
    let StagedBinary::Ephemeral { binary, directory } = staged else {
        bail!("expected ephemeral staging");
    };
    let dir = PathBuf::from(directory);
    assert_eq!(dir.parent(), Some(root.join("temp").as_path()));
    assert_eq!(fs::read(binary)?, AGENT);
    assert_eq!(fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(binary)?.permissions().mode() & 0o777, 0o500);
    assert!(!dir.is_symlink());
    Ok(dir)
}

fn command(args: &[String]) -> Result<Command> {
    let (program, args) = args.split_first().context("missing command")?;
    let mut command = Command::new(program);
    command.args(args);
    Ok(command)
}
