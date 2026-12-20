use super::*;
use crate::config::TempDir;
use std::{
    os::unix::{fs::symlink, net::UnixListener},
    process::{Command, Output},
};

const NAME: &str = "0123456789abcdef";

fn local() -> Executor {
    Executor::new(
        "local",
        &Provider::Local {
            podman: "unused".into(),
        },
    )
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::symlink_metadata(path)?.mode() & 0o7777)
}

/// A private runtime directory, as a login creates it.
fn runtime_root(temp: &TempDir) -> Result<PathBuf> {
    let root = temp.path().join("runtime");
    DirBuilder::new().mode(0o700).create(&root)?;
    Ok(root)
}

fn generation(root: &Path) -> Result<Generation> {
    Generation::recorded(
        NAME,
        root.join("sshpod-agent")
            .join(NAME)
            .to_str()
            .context("fixture path")?,
    )
}

#[test]
fn runtime_must_be_an_absolute_private_real_directory() -> Result<()> {
    let temp = TempDir::new()?;
    let root = runtime_root(&temp)?;
    assert_eq!(
        runtime_from(Some(root.clone().into()))?,
        root.canonicalize()?
    );
    let link = temp.path().join("link");
    symlink(&root, &link)?;
    for (value, message) in [
        (None, "set XDG_RUNTIME_DIR"),
        (Some("relative/runtime".into()), "absolute"),
        (Some(link.into_os_string()), "real directory"),
        (Some(temp.path().join("missing").into()), "missing"),
    ] {
        let error = runtime_from(value).err().context("accepted runtime")?;
        assert!(format!("{error:#}").contains(message), "{error:#}");
    }
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755))?;
    assert!(runtime_from(Some(root.into())).is_err());
    Ok(())
}

#[test]
fn generation_names_and_directories_must_be_plain_mount_sources() {
    let valid = format!("/run/user/1000/sshpod-agent/{NAME}");
    assert!(Generation::recorded(NAME, &valid).is_ok());
    for name in [
        "",
        "0123456789ABCDEF",
        "0123456789abcdeg",
        "0123456789abcde",
        "../0123456789abc",
    ] {
        assert!(Generation::recorded(name, &valid).is_err(), "{name}");
    }
    for directory in [
        format!("/run/user/1,000/sshpod-agent/{NAME}"),
        format!("/run/user/\"1000\"/sshpod-agent/{NAME}"),
        format!("/run/user/1000\n/sshpod-agent/{NAME}"),
        format!("/run/user/1000/\u{7f}/sshpod-agent/{NAME}"),
        format!("/run/user/1000/../sshpod-agent/{NAME}"),
        format!("run/user/1000/sshpod-agent/{NAME}"),
        format!("/run/user/1000/other/{NAME}"),
        "/run/user/1000/sshpod-agent/fedcba9876543210".to_owned(),
        format!("/{}/sshpod-agent/{NAME}", "x".repeat(80)),
    ] {
        assert!(
            Generation::recorded(NAME, &directory).is_err(),
            "{directory:?}"
        );
    }
}

#[test]
fn ensure_repairs_mode_drift_but_refuses_a_symlinked_generation() -> Result<()> {
    let temp = TempDir::new()?;
    let root = runtime_root(&temp)?;
    let generation = generation(&root)?;
    generation.ensure(&local())?;
    assert_eq!(mode(&root.join("sshpod-agent"))?, 0o700);
    assert_eq!(mode(generation.path())?, 0o711);
    // A container root process can change the mode through the mount.
    fs::set_permissions(generation.path(), fs::Permissions::from_mode(0o755))?;
    generation.ensure(&local())?;
    assert_eq!(mode(generation.path())?, 0o711);
    fs::remove_dir(generation.path())?;
    let elsewhere = temp.path().join("elsewhere");
    DirBuilder::new().mode(0o711).create(&elsewhere)?;
    symlink(&elsewhere, generation.path())?;
    let error = generation
        .ensure(&local())
        .err()
        .context("followed symlink")?;
    assert!(format!("{error:#}").contains(NAME), "{error:#}");
    assert!(generation.path().is_symlink());
    assert_eq!(mode(&elsewhere)?, 0o711);
    let mut fresh = generation;
    assert!(fresh.create(&local()).is_err());
    Ok(())
}

#[test]
fn removal_without_a_runtime_directory_is_complete_but_unsafe_ancestors_fail() -> Result<()> {
    let temp = TempDir::new()?;
    let root = runtime_root(&temp)?;
    let generation = generation(&root)?;
    generation.ensure(&local())?;
    fs::write(generation.path().join("0000000000000000.sock"), "")?;
    let parent = root.join("sshpod-agent");
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))?;
    assert!(generation.remove(&local()).is_err());
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))?;
    generation.remove(&local())?;
    assert!(!generation.path().exists() && parent.is_dir());
    fs::remove_dir(&parent)?;
    generation.remove(&local())?;
    fs::remove_dir(&root)?;
    generation.remove(&local())?;
    let elsewhere = temp.path().join("elsewhere");
    DirBuilder::new().mode(0o700).create(&elsewhere)?;
    symlink(&elsewhere, &root)?;
    assert!(generation.remove(&local()).is_err());
    Ok(())
}

/// Run the provider script with its runtime root moved under `root`.
fn provider_script(temp: &TempDir, root: &Path, args: &[&str]) -> Result<Output> {
    Ok(provider_command(temp, root, args)?.output()?)
}

#[test]
fn persistent_provider_generation_survives_the_runtime_and_checks_its_home() -> Result<()> {
    let temp = TempDir::new()?;
    let runtime = runtime_root(&temp)?;
    let home = temp.path().join("home");
    fs::create_dir(&home)?;
    let home = home.canonicalize()?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755))?;
    let parent = home.join(".sshpod-agent");
    let generation = parent.join(NAME);
    let path = generation.to_str().context("fixture path")?;
    let run = |args: &[&str]| -> Result<Output> {
        Ok(provider_command(&temp, &runtime, args)?
            .env("HOME", &home)
            .output()?)
    };
    let located = run(&["home", NAME, ""])?;
    ensure!(located.status.success());
    assert_eq!(Path::new(std::str::from_utf8(&located.stdout)?), home);
    ensure!(run(&["create", NAME, path])?.status.success());
    fs::remove_dir(&runtime)?;
    ensure!(run(&["ensure", NAME, path])?.status.success());
    assert_eq!((mode(&parent)?, mode(&generation)?), (0o700, 0o711));
    fs::set_permissions(&home, fs::Permissions::from_mode(0o775))?;
    assert!(!run(&["remove", NAME, path])?.status.success());
    assert!(generation.exists());
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755))?;
    ensure!(run(&["remove", NAME, path])?.status.success());
    assert!(!generation.exists());

    // Command substitution must not silently resolve "home\n" to "home".
    let malformed = home.with_file_name("home\n");
    fs::create_dir(&malformed)?;
    let refused = provider_command(&temp, &runtime, &["home", NAME, ""])?
        .env("HOME", &malformed)
        .output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("control characters"));
    Ok(())
}

fn provider_command(temp: &TempDir, root: &Path, args: &[&str]) -> Result<Command> {
    let body = include_str!("../generation.sh").replace("root=/run/user/$uid", "root=$TEST_ROOT");
    ensure!(body.contains("root=$TEST_ROOT"));
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", &body, "sshpod-agent-generation"])
        .args(args)
        .env("TEST_ROOT", root);
    if cfg!(target_os = "macos") {
        // The script uses GNU stat, as Linux providers do.
        let bin = temp.path().join("bin");
        if !bin.exists() {
            fs::create_dir(&bin)?;
            fs::write(
                bin.join("stat"),
                "#!/bin/sh\n[ \"$1 $2 $3\" = '-c %u:%a --' ] || exit 98\nexec /usr/bin/stat -f '%u:%Lp' \"$4\"\n",
            )?;
            fs::set_permissions(bin.join("stat"), fs::Permissions::from_mode(0o700))?;
        }
        let path = env::var_os("PATH").unwrap_or_default();
        command.env(
            "PATH",
            env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?,
        );
    }
    Ok(command)
}

#[test]
fn ensure_needs_python_only_to_repair_a_drifted_generation() -> Result<()> {
    let temp = TempDir::new()?;
    let root = runtime_root(&temp)?;
    let generation = root.join("sshpod-agent").join(NAME);
    let directory = generation.to_str().context("fixture path")?;
    let mut command = provider_command(&temp, &root, &["ensure", NAME, directory])?;
    // Offer only the tools the shell checks use, so python3 is unavailable.
    let search = command
        .get_envs()
        .find_map(|(key, value)| (key == "PATH").then_some(value))
        .flatten()
        .map(std::ffi::OsStr::to_os_string)
        .or_else(|| env::var_os("PATH"))
        .unwrap_or_default();
    let bin = temp.path().join("without-python");
    fs::create_dir(&bin)?;
    for tool in ["id", "stat", "mkdir", "chmod"] {
        let found = env::split_paths(&search)
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
            .with_context(|| format!("{tool} is not on PATH"))?;
        symlink(found, bin.join(tool))?;
    }
    command.env("PATH", &bin);
    // Creating, then restarting with an intact generation, needs no Python.
    for _ in 0..2 {
        let output = command.output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(mode(&generation)?, 0o711);
    }
    fs::set_permissions(&generation, fs::Permissions::from_mode(0o755))?;
    let output = command.output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(!output.status.success());
    assert!(
        stderr.contains(directory) && stderr.contains("install python3"),
        "{stderr}"
    );
    assert_eq!(mode(&generation)?, 0o755);
    Ok(())
}

#[test]
fn provider_script_checks_every_directory_and_repairs_only_a_real_generation() -> Result<()> {
    let temp = TempDir::new()?;
    let root = runtime_root(&temp)?;
    let parent = root.join("sshpod-agent");
    let generation = parent.join(NAME);
    let directory = generation.to_str().context("fixture path")?;
    let run = |action: &str| provider_script(&temp, &root, &[action, NAME, directory]);
    let refused = |action: &str, message: &str| -> Result<()> {
        let output = run(action)?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{action}");
        assert!(stderr.contains(message), "{action}: {stderr}");
        Ok(())
    };
    ensure!(run("ensure")?.status.success());
    assert_eq!((mode(&parent)?, mode(&generation)?), (0o700, 0o711));
    fs::set_permissions(&generation, fs::Permissions::from_mode(0o755))?;
    ensure!(run("ensure")?.status.success());
    assert_eq!(mode(&generation)?, 0o711);
    refused("create", "Cannot create a new agent generation")?;
    let other = format!("{}/sshpod-agent/fedcba9876543210", root.display());
    let output = provider_script(&temp, &root, &["ensure", NAME, &other])?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("recorded agent directory"));

    let elsewhere = temp.path().join("elsewhere");
    DirBuilder::new().mode(0o711).create(&elsewhere)?;
    fs::remove_dir(&generation)?;
    symlink(&elsewhere, &generation)?;
    refused("ensure", "real directory")?;
    refused("remove", "Invalid agent generation directory")?;
    fs::remove_file(&generation)?;
    for (path, mode) in [(&parent, 0o700), (&root, 0o700)] {
        let shown = path.display().to_string();
        fs::set_permissions(path, fs::Permissions::from_mode(0o750))?;
        refused("ensure", &shown)?;
        refused("remove", &shown)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        let moved = temp.path().join("moved");
        fs::rename(path, &moved)?;
        symlink(&moved, path)?;
        refused("ensure", &shown)?;
        refused("remove", &shown)?;
        fs::remove_file(path)?;
        fs::rename(&moved, path)?;
    }
    // A runtime directory removed with its contents leaves nothing to do.
    fs::remove_dir(&parent)?;
    ensure!(run("remove")?.status.success());
    fs::remove_dir(&root)?;
    ensure!(run("remove")?.status.success());
    Ok(())
}

#[test]
fn socket_limits_count_encoded_bytes() -> Result<()> {
    let longest = format!(
        "/{}{}",
        "é".repeat((SOCKET_PATH_MAX - 1) / 2),
        "a".repeat((SOCKET_PATH_MAX - 1) % 2)
    );
    assert_eq!(longest.len(), SOCKET_PATH_MAX);
    socket_path(Path::new(&longest))?;
    let error = socket_path(Path::new(&format!("{longest}a")))
        .err()
        .context("accepted an overlong socket path")?;
    assert!(
        error
            .to_string()
            .contains(&format!("at most {SOCKET_PATH_MAX} bytes")),
        "{error}"
    );
    assert!(socket_path(Path::new("relative")).is_err());
    Ok(())
}

#[test]
fn socket_limit_is_the_longest_path_the_platform_binds() -> Result<()> {
    let temp = TempDir::new()?;
    let base = temp.path().join("s");
    let pad = SOCKET_PATH_MAX
        .checked_sub(base.as_os_str().len())
        .context("temporary directory too long for a socket")?;
    let longest = PathBuf::from(format!("{}{}", base.display(), "x".repeat(pad)));
    socket_path(&longest)?;
    drop(UnixListener::bind(&longest)?);
    let overlong = PathBuf::from(format!("{}x", longest.display()));
    assert!(socket_path(&overlong).is_err());
    assert!(UnixListener::bind(&overlong).is_err());
    Ok(())
}

#[test]
fn validates_runtime_ownership_and_prunes_only_dead_sockets() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let uid = rustix::process::geteuid().as_raw();
    directory(root, uid, 0o700)?;
    assert!(directory(root, uid.wrapping_add(1), 0o700).is_err());
    assert!(directory(root, uid, 0o711).is_err());
    assert!(directory(&root.join("missing"), uid, 0o700).is_err());
    symlink(root, root.join("link"))?;
    assert!(directory(&root.join("link"), uid, 0o700).is_err());
    let live = root.join("0000000000000000.sock");
    let dead = root.join("0000000000000001.sock");
    let _listener = UnixListener::bind(&live)?;
    stale_socket(&dead)?;
    let private_live = root.join("sshpod-0000000000000000.sock");
    let private_dead = root.join("sshpod-0000000000000001.sock");
    let _private_listener = UnixListener::bind(&private_live)?;
    stale_socket(&private_dead)?;
    super::super::relay::clean_stale(root, "")?;
    super::super::relay::clean_stale(root, "sshpod-")?;
    assert!(dead.exists() && private_dead.exists());
    ensure!(
        std::process::Command::new("touch")
            .args(["-c", "-t", "200001010000"])
            .args([&dead, &private_dead, &live, &private_live])
            .status()?
            .success()
    );
    super::super::relay::clean_stale(root, "sshpod-")?;
    assert!(private_live.exists());
    assert!(!private_dead.exists());
    assert!(dead.exists());
    super::super::relay::clean_stale(root, "")?;
    assert!(!dead.exists());
    assert!(live.exists());
    assert!(root.join("link").is_symlink());
    Ok(())
}

// Bind without listening: even a concurrent fork that briefly inherits the
// descriptor cannot make the stale fixture accept a connection.
fn stale_socket(path: &Path) -> Result<()> {
    use rustix::net::{SocketAddrUnix, bind};
    let fd = super::super::relay::probe_socket()?;
    bind(&fd, &SocketAddrUnix::new(path)?)?;
    Ok(())
}
