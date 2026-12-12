//! Execute the simulated Linux provider with macOS utilities and descriptors.

use std::fs;

use anyhow::{Context, Result};

use super::{Fixture, script};

pub(super) fn path(f: &Fixture) -> String {
    if cfg!(target_os = "macos") {
        simulated_path(f)
    } else {
        format!("{}:/usr/bin:/bin", f.0.display())
    }
}

fn simulated_path(f: &Fixture) -> String {
    format!(
        "{}:{}:{}:/usr/bin:/bin",
        f.0.join("provider-bin/transport").display(),
        f.0.display(),
        f.0.join("provider-bin").display()
    )
}

pub(super) fn install(f: &Fixture) -> Result<()> {
    let bin = f.0.join("provider-bin");
    fs::create_dir_all(bin.join("transport"))?;
    // CI supplies GNU coreutils through Homebrew's unprefixed gnubin PATH.
    let timeout = std::env::split_paths(&std::env::var_os("PATH").context("missing PATH")?)
        .map(|directory| directory.join("timeout"))
        .find(|program| program.is_file())
        .context("the simulated Linux provider needs GNU coreutils on PATH")?;
    let timeout = format!(
        "#!/bin/sh\nexec '{}' \"$@\"\n",
        timeout.to_string_lossy().replace('\'', "'\\''")
    );
    script(&bin.join("timeout"), &timeout)?;
    script(
        &bin.join("readlink"),
        r#"#!/bin/sh
if [ "$#" -eq 1 ] && [ "$1" = /proc/self/fd/3 ]; then
    lsof -a -p "$$" -d 3 -Fn | sed -n 's/^n//p'
else
    exec /usr/bin/readlink "$@"
fi
"#,
    )?;
    script(
        &bin.join("transport/ssh"),
        include_str!("../fixtures/provider-ssh.py"),
    )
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
