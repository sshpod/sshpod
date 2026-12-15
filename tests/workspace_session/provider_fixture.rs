//! Execute the simulated Linux provider with macOS utilities and descriptors.

use std::{fs, os::unix::fs::symlink, path::PathBuf};

use anyhow::{Context, Result};

use super::{Fixture, script};

pub(super) fn path(f: &Fixture) -> String {
    if cfg!(target_os = "macos") {
        simulated_path(f)
    } else {
        format!("{}:/usr/bin:/bin", f.0.display())
    }
}

/// A Linux provider `PATH` without `program`: the fixture's shims, then links
/// to every other program in `/usr/bin` and `/bin`.
pub(super) fn path_without(f: &Fixture, program: &str) -> Result<String> {
    let bin = f.0.join(format!("without-{program}"));
    fs::create_dir(&bin)?;
    for directory in ["/usr/bin", "/bin"] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let link = bin.join(entry.file_name());
            if entry.file_name() != program && fs::symlink_metadata(&link).is_err() {
                symlink(entry.path(), link)?;
            }
        }
    }
    Ok(format!("{}:{}", f.0.display(), bin.display()))
}

fn simulated_path(f: &Fixture) -> String {
    format!(
        "{}:{}:{}:/usr/bin:/bin",
        f.0.join("provider-bin/transport").display(),
        f.0.display(),
        f.0.join("provider-bin").display()
    )
}

/// Resolve a client-side utility before a fixture replaces PATH.
pub(super) fn host_tool(name: &str) -> Result<PathBuf> {
    let search = std::env::var_os("PATH").context("missing PATH")?;
    std::env::split_paths(&search)
        .map(|directory| directory.join(name))
        .find(|program| program.is_absolute() && program.is_file())
        .with_context(|| format!("the test needs {name} on PATH"))
}

pub(super) fn install(f: &Fixture) -> Result<()> {
    let bin = f.0.join("provider-bin");
    fs::create_dir_all(bin.join("transport"))?;
    let native = bin.join("native");
    fs::create_dir_all(&native)?;
    // Resolve before the fixture replaces PATH. CI puts Homebrew's GNU tools
    // first; neither the ordinary provider nor its trusted reader may fall
    // back to BSD implementations of Linux command arguments.
    let search = std::env::var_os("PATH").context("missing PATH")?;
    for name in [
        "awk",
        "cat",
        "chmod",
        "cp",
        "cut",
        "df",
        "dirname",
        "du",
        "env",
        "find",
        "getconf",
        "git",
        "grep",
        "head",
        "id",
        "ln",
        "ls",
        "mkdir",
        "mktemp",
        "mv",
        "nproc",
        "pwd",
        "readlink",
        "realpath",
        "rm",
        "rmdir",
        "sed",
        "sha256sum",
        "sleep",
        "sort",
        "stat",
        "tail",
        "tar",
        "test",
        "timeout",
        "touch",
        "tr",
        "uname",
        "wc",
        "xargs",
    ] {
        let program = std::env::split_paths(&search)
            .map(|directory| directory.join(name))
            .find(|program| program.is_file())
            .with_context(|| format!("the simulated Linux provider needs {name} on PATH"))?;
        // Multicall utilities dispatch on their invocation basename. Separate
        // the wrapped readlink by directory so its native name stays intact.
        let destination = if name == "readlink" { &native } else { &bin };
        symlink(fs::canonicalize(program)?, destination.join(name))?;
    }
    script(
        &bin.join("readlink"),
        include_str!("../fixtures/provider-readlink.py"),
    )?;
    script(
        &bin.join("transport/ssh"),
        include_str!("../fixtures/provider-ssh.py"),
    )
}

#[test]
fn cli_fixture_removes_inherited_backtrace_settings() -> Result<()> {
    let f = Fixture::new()?;
    let command = f.command("remote");
    for name in ["RUST_BACKTRACE", "RUST_LIB_BACKTRACE"] {
        assert_eq!(
            command.get_envs().find(|(key, _)| *key == name),
            Some((std::ffi::OsStr::new(name), None))
        );
    }
    Ok(())
}

#[test]
fn simulated_provider_preserves_native_readlink_invocation() -> Result<()> {
    let f = Fixture::new()?;
    if !cfg!(target_os = "macos") {
        install(&f)?;
    }
    let target = "back\\slash ' and unicode-λ\n";
    symlink(target, f.0.join("link"))?;
    // Check the exec boundary even on hosts whose standalone GNU readlink
    // tolerates renaming; then execute the real utility to check forwarding.
    let output = std::process::Command::new("/usr/bin/python3")
        .args([
            "-B",
            "-c",
            r#"
import os
from pathlib import Path
import runpy
import sys

sys.argv = sys.argv[1:]
native = Path(sys.argv[0]).parent / "native" / "readlink"
execv = os.execv
def checked_execv(path, args):
    assert Path(path) == native, (path, native)
    assert native.is_symlink(), native
    assert args == ["readlink", *sys.argv[1:]], args
    execv(path, args)
os.execv = checked_execv
runpy.run_path(sys.argv[0], run_name="__main__")
"#,
        ])
        .arg(f.0.join("provider-bin/readlink"))
        .arg("--")
        .arg(f.0.join("link"))
        .output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, format!("{target}\n").as_bytes());
    Ok(())
}

#[test]
fn simulated_provider_preserves_descriptor_path_bytes() -> Result<()> {
    let f = Fixture::new()?;
    if !cfg!(target_os = "macos") {
        install(&f)?;
    }
    let path = f.0.join("back\\slash ' and unicode-λ\n");
    fs::write(&path, "configuration")?;
    let output = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "exec 3< \"$1\"; exec \"$2\" /proc/self/fd/3",
            "descriptor",
        ])
        .arg(&path)
        .arg(f.0.join("provider-bin/readlink"))
        .output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, format!("{}\n", path.display()).as_bytes());
    Ok(())
}

#[test]
fn simulated_provider_resolves_gnu_utilities_without_the_host_path() -> Result<()> {
    let f = Fixture::new()?;
    if !cfg!(target_os = "macos") {
        install(&f)?;
    }
    let output = std::process::Command::new("/bin/sh")
        .env("PATH", f.0.join("provider-bin"))
        .current_dir(&f.0)
        .args(["-ec", r#"
printf abc > 'file with spaces'
test "$(sha256sum < 'file with spaces')" = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  -'
test "$(stat -c %s -- 'file with spaces')" = 3
test "$(timeout 2 head -c 2 -- 'file with spaces')" = ab
ln -s -- 'file with spaces' link
test "$(readlink -- link)" = 'file with spaces'
test "$(realpath -e -- link)" = "$PWD/file with spaces"
directory=$(mktemp -d -- "$PWD/private.XXXXXXXX")
test -d "$directory"
find . -maxdepth 1 -type f -name 'file with spaces' -printf '%f\0' | sort -z > names
test "$(head -c 16 names)" = 'file with spaces'
tar --sort=name --mtime=@0 --numeric-owner --owner=0 --group=0 -cf archive -- 'file with spaces'
"#])
        .output()?;
    anyhow::ensure!(output.status.success(), "{output:?}");
    Ok(())
}

#[test]
fn simulated_provider_maps_only_fixed_linux_paths_and_preserves_arguments() -> Result<()> {
    let f = Fixture::new()?;
    if !cfg!(target_os = "macos") {
        install(&f)?;
    }
    script(&f.0.join("ssh"), "#!/bin/sh\nprintf '%s\\0' \"$@\"\n")?;
    let remote = "PATH=/usr/bin:/bin:/usr/sbin:/sbin\n[ ! -d /proc/self/fd ]\n[ ! -f /proc/self/fd/3 ]\nreadlink /proc/self/fd/3";
    let output = std::process::Command::new(f.0.join("provider-bin/transport/ssh"))
        .args(["-i", "identity file", "--", "host", remote])
        .output()?;
    anyhow::ensure!(output.status.success(), "fixture SSH failed");
    let args: Vec<_> = output.stdout.split(|byte| *byte == 0).collect();
    assert_eq!(
        args.get(..4).context("missing SSH arguments")?,
        [b"-i".as_slice(), b"identity file", b"--", b"host"]
    );
    let command = std::str::from_utf8(args.get(4).context("missing SSH command")?)?;
    assert!(command.contains("PATH=\"$SSHPOD_FIXTURE_TRUSTED_PATH\""));
    assert!(command.contains("[ ! -d /dev/fd ]"));
    assert!(command.contains("[ ! -f /dev/fd/3 ]"));
    assert!(command.contains("readlink /proc/self/fd/3"));
    // Explicit prerequisite-failure fixtures must still control the read PATH.
    fs::write(f.0.join("read-path.py"), "")?;
    let output = std::process::Command::new(f.0.join("provider-bin/transport/ssh"))
        .arg(remote)
        .output()?;
    anyhow::ensure!(output.status.success(), "fixture SSH failed");
    assert!(String::from_utf8(output.stdout)?.starts_with("PATH=/usr/bin:/bin:/usr/sbin:/sbin"));
    Ok(())
}

#[test]
fn simulated_provider_reads_configuration_with_trusted_utilities() -> Result<()> {
    let f = Fixture::new()?;
    if !cfg!(target_os = "macos") {
        install(&f)?;
    }
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","appPort":[8080]}"#,
    )?;
    // General provider PATH shims must never replace the bounded reader.
    for name in ["timeout", "head"] {
        script(&f.0.join(name), "#!/bin/sh\nexit 99\n")?;
    }
    let output = f
        .command("remote")
        .env("PATH", simulated_path(&f))
        .args(["status", "demo", "--provider", "remote", "--output", "json"])
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        status.get("requested_ports"),
        Some(&serde_json::json!(["127.0.0.1:8080:8080/tcp"]))
    );
    Ok(())
}
