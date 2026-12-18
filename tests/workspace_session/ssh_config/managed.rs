//! Exercise managed files through the CLI, with a real OpenSSH config parser.

use crate::Patch as _;
use std::{
    fmt::Write,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, ensure};

use super::Fixture;

const ALIAS: &str = "demo.local.sshpod";
const OTHER: &str = "# unrelated\n# sshpod Start other.local.sshpod\nHost other.local.sshpod\n  User keep\n# sshpod End other.local.sshpod\n";

fn config(f: &Fixture, extra: &[&str]) -> Command {
    let mut command = f.command("local");
    command
        .current_dir(&f.0)
        .args(["ssh-config", "demo", "--provider", "local"])
        .args(extra);
    command
}

fn success(output: Output) -> Result<(String, String)> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
    ))
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)?.permissions().mode() & 0o777)
}

fn set_global_path(f: &Fixture, path: &str) -> Result<()> {
    let config = f.0.join("sshpod/config.yaml");
    fs::write(
        &config,
        format!("sshConfigPath: {path}\n{}", fs::read_to_string(&config)?),
    )?;
    Ok(())
}

#[test]
fn creation_reauthorization_preserves_managed_login_options() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","userEnvProbe":"none"}"#,
    )?;
    let podman = include_str!("../../fixtures/podman-rebuild.sh").patch(
        "    exec)\n",
        r#"    exec)
        case "$*" in
            *sshpod-ssh-check-keys*) exit 1 ;;
            *' id -un') printf '%s\n' developer; exit 0 ;;
        esac
"#,
    );
    super::script(&f.0.join("custom podman"), &podman)?;
    success(
        config(
            &f,
            &["--user", "developer", "--forward-agent", "--sshpod-agent"],
        )
        .output()?,
    )?;
    let up = f
        .command("local")
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    let (_, warning) = success(up)?;
    assert!(warning.contains(
        "sshpod ssh-config demo --provider local --sshpod-agent --user developer --forward-agent --authorize-agent --check"
    ), "{warning}");
    success(config(&f, &["--user", "another-account"]).output()?)?;
    let rebuild = f
        .command("local")
        .args(["rebuild", "demo", "--provider", "local"])
        .output()?;
    let (_, warning) = success(rebuild)?;
    assert!(!warning.contains("no authorized keys"), "{warning}");
    assert!(
        !warning.contains("could not verify SSH authorization"),
        "{warning}"
    );
    Ok(())
}

#[test]
fn writes_secure_default_and_custom_files_with_private_parents() -> Result<()> {
    let f = Fixture::new()?;
    let main = f.0.join(".ssh/config");
    let (stdout, stderr) = success(config(&f, &[]).output()?)?;
    let default = f.0.join(".ssh/sshpod");
    assert_eq!(
        stdout,
        format!("Wrote OpenSSH host {ALIAS:?} to {}\n", default.display())
    );
    assert_eq!(
        stderr,
        "Add this line near the top of ~/.ssh/config: Include ~/.ssh/sshpod\n"
    );
    assert!(!main.exists());
    assert_eq!(mode(&f.0.join(".ssh"))?, 0o700);
    assert_eq!(mode(&default)?, 0o600);
    let contents = fs::read_to_string(&default)?;
    assert!(contents.starts_with(&format!("# sshpod Start {ALIAS}\nHost {ALIAS}\n")));
    assert!(contents.ends_with(&format!("# sshpod End {ALIAS}\n")));
    assert!(!contents.contains("StrictHostKeyChecking"));
    assert!(!contents.contains("UserKnownHostsFile"));

    let (_, stderr) = success(config(&f, &["--file", "~/.ssh/config.d/sshpod"]).output()?)?;
    let nested = f.0.join(".ssh/config.d");
    assert!(
        stderr.ends_with("Include ~/.ssh/config.d/sshpod\n"),
        "{stderr}"
    );
    assert_eq!(mode(&nested)?, 0o700);
    assert_eq!(mode(&nested.join("sshpod"))?, 0o600);
    assert_eq!(fs::read_to_string(nested.join("sshpod"))?, contents);
    Ok(())
}

#[test]
fn honors_configured_path_cli_override_and_stdout() -> Result<()> {
    let f = Fixture::new()?;
    set_global_path(&f, "'~/.ssh/config.d/workspaces'")?;
    let managed = f.0.join(".ssh/config.d/workspaces");
    let (stdout, stderr) = success(config(&f, &["--stdout"]).output()?)?;
    assert!(stdout.starts_with(&format!("Host {ALIAS}\n")));
    assert!(!stdout.contains("# sshpod"));
    assert_eq!(stderr, "");
    assert!(!f.0.join(".ssh").exists());

    success(config(&f, &[]).output()?)?;
    assert!(managed.is_file());
    let override_path = f.0.join("relative/path");
    let (stdout, _) = success(config(&f, &["--file", "relative/path"]).output()?)?;
    assert!(stdout.ends_with(&format!("{}\n", override_path.display())));
    assert_eq!(fs::read(&managed)?, fs::read(override_path)?);
    assert!(!f.0.join(".ssh/sshpod").exists());
    Ok(())
}

#[test]
fn replaces_in_place_and_removes_only_the_selected_block() -> Result<()> {
    let f = Fixture::new()?;
    let (stdout, _) = success(config(&f, &["--remove"]).output()?)?;
    assert!(stdout.contains("No entry to remove"));
    assert!(!f.0.join(".ssh").exists());
    success(config(&f, &[]).output()?)?;
    let managed = f.0.join(".ssh/sshpod");
    let entry = fs::read_to_string(&managed)?;
    let before = "# preface\r\n\r\n";
    let after = "\n# trailing comment\n\n";
    fs::write(&managed, format!("{before}{entry}\n{OTHER}{after}"))?;
    let args = ["--user", "developer", "--forward-agent", "--port", "2222"];
    success(config(&f, &args).output()?)?;
    let changed = fs::read_to_string(&managed)?;
    assert!(changed.starts_with(&format!("{before}# sshpod Start {ALIAS}\n")));
    assert!(changed.ends_with(&format!("# sshpod End {ALIAS}\n\n{OTHER}{after}")));
    assert!(changed.contains("  ForwardAgent yes\n  User developer\n"));
    assert_eq!(
        changed.matches(&format!("# sshpod Start {ALIAS}")).count(),
        1
    );
    success(config(&f, &args).output()?)?;
    assert_eq!(fs::read_to_string(&managed)?, changed);
    let (stdout, _) = success(config(&f, &["--remove"]).output()?)?;
    assert!(stdout.contains(&format!("Removed OpenSSH host {ALIAS:?}")));
    let expected = format!("{before}\n{OTHER}{after}");
    assert_eq!(fs::read_to_string(&managed)?, expected);
    let (stdout, _) = success(config(&f, &["--remove"]).output()?)?;
    assert!(stdout.contains("No entry to remove"));
    assert_eq!(fs::read_to_string(&managed)?, expected);
    Ok(())
}

#[test]
fn rejects_corrupt_markers_on_write_and_remove_without_mutation() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let managed = f.0.join(".ssh/sshpod");
    for (markers, diagnostic) in [
        ("# sshpod Start other\n# keep this\n", "unclosed Start"),
        ("# sshpod End other\n", "stray End"),
        (
            "# sshpod Start other\n# sshpod Start nested\n",
            "nested Start",
        ),
        (
            "# sshpod Start other\n# sshpod End other\n# sshpod Start other\n",
            "duplicate Start",
        ),
        (
            "# sshpod Start other\n# sshpod End different\n",
            "does not match",
        ),
        ("# sshpod Start\n", "invalid marker"),
    ] {
        let original = format!("# preserve this\n\n{markers}");
        fs::write(&managed, &original)?;
        for args in [&[][..], &["--remove"]] {
            let output = config(&f, args).output()?;
            assert!(!output.status.success());
            let error = String::from_utf8(output.stderr)?;
            assert!(
                error.contains(diagnostic) && error.contains("retry"),
                "{error}"
            );
            assert_eq!(fs::read_to_string(&managed)?, original);
            assert_eq!(fs::read_dir(f.0.join(".ssh"))?.count(), 1);
        }
    }
    Ok(())
}

#[test]
fn refuses_symlinks_at_the_file_and_protected_directories() -> Result<()> {
    let f = Fixture::new()?;
    let elsewhere = f.0.join("elsewhere");
    fs::create_dir(&elsewhere)?;
    let original = elsewhere.join("sshpod");
    fs::write(&original, "preserve me\n")?;
    symlink(&elsewhere, f.0.join(".ssh"))?;
    for args in [&[][..], &["--file", "~/.ssh/config.d/sshpod"]] {
        assert!(!config(&f, args).output()?.status.success());
    }
    assert!(!elsewhere.join("config.d").exists());
    fs::remove_file(f.0.join(".ssh"))?;
    fs::create_dir(f.0.join(".ssh"))?;
    symlink(&elsewhere, f.0.join(".ssh/config.d"))?;
    symlink(&original, f.0.join(".ssh/sshpod"))?;
    for args in [
        &[][..],
        &["--remove"],
        &["--file", "~/.ssh/config.d/sshpod"],
        &["--file", "~/.ssh/config.d/deeper/sshpod"],
    ] {
        let output = config(&f, args).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains("managed SSH config"));
        assert_eq!(fs::read_to_string(&original)?, "preserve me\n");
    }
    assert!(!elsewhere.join("deeper").exists());
    assert!(fs::symlink_metadata(f.0.join(".ssh/sshpod"))?.is_symlink());
    Ok(())
}

#[test]
fn rejects_invalid_paths_and_protects_the_users_main_config() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let main = f.0.join(".ssh/config");
    fs::write(&main, OTHER)?;
    for bad in [
        "",
        ".",
        "/",
        "trailing/",
        ".ssh",
        ".ssh/.",
        "bad\npath",
        "~/.ssh/config",
        ".ssh/../.ssh/config",
    ] {
        assert!(
            !config(&f, &["--file", bad]).output()?.status.success(),
            "{bad:?}"
        );
    }
    assert_eq!(fs::read_to_string(&main)?, OTHER);
    for home in ["relative", "/control\u{7}character"] {
        let output = config(&f, &[]).env("HOME", home).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains("set HOME to an absolute path"));
    }
    Ok(())
}

#[test]
fn rejects_oversized_non_utf8_and_nonregular_files() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let managed = f.0.join(".ssh/sshpod");
    for (original, detail) in [
        (vec![b'x'; 1024 * 1024 + 1], "1 MiB"),
        (vec![0xff], "UTF-8"),
    ] {
        fs::write(&managed, &original)?;
        let output = config(&f, &[]).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains(detail));
        assert_eq!(fs::read(&managed)?, original);
    }
    fs::remove_file(&managed)?;
    ensure!(
        f.command_with("local", Command::new("mkfifo"))
            .arg(&managed)
            .status()?
            .success(),
        "create FIFO fixture"
    );
    let output = config(&f, &[]).output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("regular file"));
    Ok(())
}

#[test]
fn inspects_include_directives_without_editing_the_main_config() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let main = f.0.join(".ssh/config");
    for line in [
        "# Include ~/.ssh/sshpod\n",
        "Host unrelated\n  Include sshpod\n",
    ] {
        fs::write(&main, line)?;
        let (_, stderr) = success(config(&f, &[]).output()?)?;
        assert!(stderr.contains("Include ~/.ssh/sshpod"), "{stderr}");
        assert_eq!(fs::read_to_string(&main)?, line);
    }
    for (line, args) in [
        ("Include ~/.ssh/sshpod\n", &[][..]),
        ("Include sshpod\n", &[]),
        (
            "Include ~/.ssh/config.d/*\n",
            &["--file", "~/.ssh/config.d/sshpod"],
        ),
        (
            "Include config.d/*\n",
            &["--file", "~/.ssh/config.d/sshpod"],
        ),
    ] {
        fs::write(&main, line)?;
        let (_, stderr) = success(config(&f, args).output()?)?;
        assert!(stderr.is_empty(), "{stderr}");
        assert_eq!(fs::read_to_string(&main)?, line);
    }
    Ok(())
}

#[test]
fn concurrent_writers_retain_every_workspace_entry() -> Result<()> {
    let f = Fixture::new()?;
    let settings = f.0.join("sshpod/config.yaml");
    let mut contents = fs::read_to_string(&settings)?;
    for n in 0..12 {
        writeln!(
            contents,
            "  test{n}:\n    targets:\n      local: {{source: /unused}}"
        )?;
    }
    fs::write(settings, contents)?;
    let mut children = Vec::new();
    for n in 0..12 {
        children.push(
            f.command("local")
                .args(["ssh-config", &format!("test{n}"), "--provider", "local"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
    }
    for child in children {
        success(child.wait_with_output()?)?;
    }
    let content = fs::read_to_string(f.0.join(".ssh/sshpod"))?;
    for n in 0..12 {
        assert_eq!(
            content
                .matches(&format!("# sshpod Start test{n}.local.sshpod\n"))
                .count(),
            1
        );
    }
    assert_eq!(fs::read_dir(f.0.join(".ssh"))?.count(), 1);
    Ok(())
}

#[test]
fn delete_and_purge_clean_up_managed_entries_without_touching_other_hosts() -> Result<()> {
    for purge in [false, true] {
        let f = Fixture::new()?;
        let file = if purge {
            set_global_path(&f, "'~/.ssh/custom'")?;
            f.0.join(".ssh/custom")
        } else {
            f.0.join(".ssh/sshpod")
        };
        fs::create_dir(f.0.join(".ssh"))?;
        fs::write(&file, OTHER)?;
        success(config(&f, &[]).output()?)?;
        let mut delete = f.command("local");
        delete
            .env("STATE", "missing")
            .args(["delete", "demo", "--provider", "local"]);
        if purge {
            delete.args(["--purge", "--force"]);
        }
        let (_, stderr) = success(delete.output()?)?;
        assert!(
            !stderr.contains("could not remove OpenSSH host"),
            "{stderr}"
        );
        assert_eq!(fs::read_to_string(file)?, format!("{OTHER}\n"));
    }
    Ok(())
}

#[test]
fn delete_succeeds_with_a_warning_when_the_managed_file_is_damaged() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let file = f.0.join(".ssh/sshpod");
    let corrupt = "# sshpod End oops\n";
    fs::write(&file, corrupt)?;
    for (level, warns) in [("info", true), ("err", false)] {
        let (_, stderr) = success(
            f.command("local")
                .env("SSHPOD_LOG_LEVEL", level)
                .env("STATE", "missing")
                .args(["delete", "demo", "--provider", "local"])
                .output()?,
        )?;
        assert_eq!(
            stderr.contains("warn could not remove OpenSSH host"),
            warns,
            "{stderr}"
        );
        assert_eq!(stderr.contains("stray End"), warns, "{stderr}");
    }
    assert_eq!(fs::read_to_string(file)?, corrupt);
    Ok(())
}

#[test]
fn openssh_reads_the_host_from_an_include() -> Result<()> {
    let f = Fixture::new()?;
    success(
        config(
            &f,
            &[
                "--user",
                "workspaceuser",
                "--forward-agent",
                "--port",
                "2222",
            ],
        )
        .output()?,
    )?;
    let client = f.0.join("client_config");
    fs::write(
        &client,
        format!("Include \"{}\"\n", f.0.join(".ssh/sshpod").display()),
    )?;
    let output = f
        .command_with(
            "local",
            Command::new(crate::provider_fixture::host_tool("ssh")?),
        )
        .arg("-G")
        .arg("-F")
        .arg(&client)
        .arg(ALIAS)
        .output()
        .context("run the system OpenSSH client to parse the managed Host block")?;
    let (stdout, _) = success(output)?;
    assert!(stdout.contains("\nuser workspaceuser\n"));
    assert!(stdout.contains("\nforwardagent yes\n"));
    assert!(stdout.contains(" ssh-proxy demo --provider local --port 2222\n"));
    assert!(!stdout.contains("\nstricthostkeychecking false\n"));
    assert!(!stdout.contains("\nuserknownhostsfile /dev/null\n"));
    Ok(())
}

#[test]
fn rerun_preserves_recorded_connection_options() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.0.join(".ssh/sshpod");
    success(
        config(
            &f,
            &["--user", "developer", "--forward-agent", "--port", "2222"],
        )
        .output()?,
    )?;
    let original = fs::read(&file)?;
    success(config(&f, &[]).output()?)?;
    assert_eq!(
        fs::read(file)?,
        original,
        "omitting flags changed the entry"
    );
    Ok(())
}

#[test]
fn path_invocation_keeps_the_version_manager_symlink() -> Result<()> {
    use std::os::unix::process::CommandExt;

    let f = Fixture::new()?;
    let version = f.0.join("0.8");
    fs::create_dir(&version)?;
    fs::copy(env!("CARGO_BIN_EXE_sshpod"), version.join("sshpod"))?;
    let latest = f.0.join("latest");
    symlink(&version, &latest)?;
    let invocation = |extra: &[&str]| {
        let mut cmd = f.command_with("local", Command::new(latest.join("sshpod")));
        cmd.arg0("sshpod")
            .env("PATH", &latest)
            .args(["ssh-config", "demo", "--provider", "local"])
            .args(extra);
        output_of_copied_binary(&mut cmd)
    };
    success(invocation(&[])?)?;
    let file = f.0.join(".ssh/sshpod");
    let written = fs::read_to_string(&file)?;
    assert!(
        written.contains(&format!("ProxyCommand '{}/sshpod'", latest.display())),
        "{written}"
    );
    let next = f.0.join("0.9");
    fs::create_dir(&next)?;
    fs::copy(env!("CARGO_BIN_EXE_sshpod"), next.join("sshpod"))?;
    fs::remove_file(&latest)?;
    symlink(&next, &latest)?;
    fs::remove_file(version.join("sshpod"))?;
    success(invocation(&[])?)?;
    assert_eq!(fs::read_to_string(&file)?, written);

    success(output_of_copied_binary(
        f.command_with("local", Command::new(next.join("sshpod")))
            .args(["ssh-config", "demo", "--provider", "local"]),
    )?)?;
    assert_eq!(fs::read_to_string(&file)?, written);
    Ok(())
}

/// Runs a binary this test has just copied. A parallel test that forks while
/// the copy is being written holds its write descriptor until it executes its
/// own program, and Linux refuses to execute a file that is open for writing.
fn output_of_copied_binary(command: &mut Command) -> std::io::Result<Output> {
    let mut attempts = 0;
    loop {
        match command.output() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 200 =>
            {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

#[test]
fn records_custom_file_and_preserves_transport_until_explicitly_changed() -> Result<()> {
    let f = Fixture::new()?;
    let custom = f.0.join("custom hosts");
    success(
        config(
            &f,
            &[
                "--file",
                "custom hosts",
                "--forward-agent",
                "--sshpod-agent",
                "--user",
                "developer",
            ],
        )
        .output()?,
    )?;
    let original = fs::read(&custom)?;
    success(f.command("local").args(["ssh-config", "demo"]).output()?)?;
    assert_eq!(fs::read(&custom)?, original);
    let (out, _) = success(config(&f, &["--no-forward-agent", "--stdio"]).output()?)?;
    assert!(
        out.contains("ForwardAgent yes → no") && out.contains("sshpod-agent → stdio"),
        "{out}"
    );
    let changed = fs::read_to_string(&custom)?;
    assert!(changed.contains("  ForwardAgent no\n  User developer\n"));
    assert!(changed.contains(" --stdio\n"));
    let (out, _) = success(config(&f, &["--forward-agent"]).output()?)?;
    assert!(out.contains("ForwardAgent no → yes"), "{out}");
    assert!(!f.0.join(".ssh/sshpod").exists());
    Ok(())
}

#[test]
fn refresh_replaces_only_executable_tokens_in_the_selected_file() -> Result<()> {
    let f = Fixture::new()?;
    let file = f.0.join("hosts");
    let before = "# free form config\r\nHost other\r\n  Port 2022\r\n";
    let first = format!(
        "# sshpod Start {ALIAS}\r\nHost {ALIAS}\r\n  User developer # keep\r\n  ForwardAgent yes\r\n  Port 8022\r\n  ProxyCommand '/retired/bin/sshpod'  ssh-proxy demo --provider local --stdio --sshd-config '/path with space/100%%' # keep\r\n# sshpod End {ALIAS}\r\n"
    );
    let second = "# sshpod Start other.remote.sshpod\nHost other.remote.sshpod\n  ProxyCommand sshpod ssh-proxy other --provider remote --port 2222\n# sshpod End other.remote.sshpod\n";
    fs::write(&file, format!("{before}{first}{second}"))?;
    let refresh = || {
        f.command("local")
            .args(["ssh-config", "--refresh", "--file"])
            .arg(&file)
            .output()
    };
    let (out, _) = success(refresh()?)?;
    assert!(
        out.contains(ALIAS) && out.contains("other.remote.sshpod"),
        "{out}"
    );
    let repaired = fs::read_to_string(&file)?;
    let binary = env!("CARGO_BIN_EXE_sshpod")
        .replace('%', "%%")
        .replace('\'', "'\\''");
    assert_eq!(
        repaired,
        format!(
            "{before}{}{}",
            first.patch("'/retired/bin/sshpod'", &format!("'{binary}'")),
            second.patch("ProxyCommand sshpod ", &format!("ProxyCommand '{binary}' "))
        )
    );
    let (out, _) = success(refresh()?)?;
    assert!(out.contains("No ProxyCommand executables"));
    assert_eq!(fs::read_to_string(&file)?, repaired);
    assert!(!f.0.join(".ssh").exists());
    Ok(())
}

#[test]
fn malformed_or_unmanaged_entries_are_left_intact() -> Result<()> {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join(".ssh"))?;
    let file = f.0.join(".ssh/sshpod");
    let proxy = "ProxyCommand sshpod ssh-proxy demo --provider local --stdio";
    for content in [
        format!("# sshpod Start {ALIAS}\nHost {ALIAS}\n  User developer\n# sshpod End {ALIAS}\n"),
        format!(
            "# sshpod Start {ALIAS}\nHost {ALIAS}\n  {proxy}\n  {proxy}\n# sshpod End {ALIAS}\n"
        ),
        format!("Host {ALIAS}\n  {proxy}\n"),
    ] {
        fs::write(&file, &content)?;
        let result = config(&f, &[]).output()?;
        assert!(!result.status.success());
        assert_eq!(fs::read_to_string(&file)?, content);
        let refreshed = f
            .command("local")
            .args(["ssh-config", "--refresh"])
            .output()?;
        assert_eq!(refreshed.status.success(), !content.starts_with('#'));
        assert_eq!(fs::read_to_string(&file)?, content);
    }
    Ok(())
}

#[test]
fn check_retains_recorded_port_and_verify_does_not_write_an_entry() -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let f = Fixture::new()?;
    let file = f.0.join(".ssh/sshpod");
    let missing = config(&f, &["--verify"]).output()?;
    assert!(!missing.status.success() && !f.0.join(".ssh").exists());
    super::script(
        &f.0.join("socat"),
        "#!/bin/sh\n[ \"$2\" = TCP:127.0.0.1:2222,connect-timeout=5 ] || exit 90\nprintf 'SSH-2.0-fixture\\r\\n'\n",
    )?;
    success(
        config(
            &f,
            &["--port", "2222", "--user", "developer", "--forward-agent"],
        )
        .output()?,
    )?;
    let original = fs::read_to_string(&file)?;
    let inode = fs::metadata(&file)?.ino();
    success(config(&f, &["--check"]).output()?)?;
    // The verification relay must run without the usual private environment file.
    let podman = f.0.join("custom podman");
    let fixture = fs::read_to_string(&podman)?.patch(
        " case \"$TARGET:$5\" in",
        " if [ \"$5\" = \"$CID\" ]; then shift 5; exec \"$@\"; fi\n case \"$TARGET:$5\" in",
    );
    super::script(&podman, &fixture)?;
    let yaml = fs::read(f.0.join("sshpod/config.yaml"))?;
    let (out, _) = success(config(&f, &["--verify"]).output()?)?;
    assert!(out.contains("received SSH banner"), "{out}");
    assert_eq!(fs::read_to_string(&file)?, original);
    assert_eq!(fs::metadata(&file)?.ino(), inode);
    assert_eq!(fs::read(f.0.join("sshpod/config.yaml"))?, yaml);
    let broken = original.patch(env!("CARGO_BIN_EXE_sshpod"), "/missing/sshpod");
    fs::write(&file, &broken)?;
    let missing_binary = config(&f, &["--verify"]).output()?;
    assert!(!missing_binary.status.success());
    assert!(String::from_utf8(missing_binary.stderr)?.contains("ssh-config --refresh"));
    assert_eq!(fs::read_to_string(&file)?, broken);
    Ok(())
}

#[test]
fn rejects_a_path_candidate_from_a_different_executable() -> Result<()> {
    use std::os::unix::process::CommandExt;

    let f = Fixture::new()?;
    super::script(&f.0.join("sshpod-other"), "#!/bin/sh\nexit 0\n")?;
    let (out, _) = success(
        f.command("local")
            .arg0("sshpod-other")
            .env("PATH", &f.0)
            .args(["ssh-config", "demo", "--provider", "local", "--stdout"])
            .output()?,
    )?;
    assert!(out.contains(env!("CARGO_BIN_EXE_sshpod")), "{out}");
    assert!(!out.contains("sshpod-other"), "{out}");
    Ok(())
}

#[test]
fn openssh_executes_an_absolute_proxy_path_with_special_characters() -> Result<()> {
    let f = Fixture::new()?;
    let symlink_path = f.0.join("sshpod with space ' # %h $${VAR} \\");
    symlink(env!("CARGO_BIN_EXE_sshpod"), &symlink_path)?;
    success(
        f.command_with("local", Command::new(&symlink_path))
            .args([
                "ssh-config",
                "demo",
                "--provider",
                "local",
                "--port",
                "2222",
            ])
            .output()?,
    )?;
    let file = f.0.join(".ssh/sshpod");
    let original = fs::read(&file)?;
    success(
        f.command_with("local", Command::new(&symlink_path))
            .args(["ssh-config", "--refresh"])
            .output()?,
    )?;
    assert_eq!(fs::read(&file)?, original);
    super::script(
        &f.0.join("socat"),
        "#!/bin/sh\n: > \"$HOME/proxy-invoked\"\n",
    )?;
    let output = f
        .command_with(
            "local",
            Command::new(crate::provider_fixture::host_tool("ssh")?),
        )
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "-F"])
        .arg(file)
        .arg(ALIAS)
        .output()?;
    assert!(
        f.0.join("proxy-invoked").is_file(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn removes_the_marked_entry_when_an_unmanaged_alias_also_exists() -> Result<()> {
    let f = Fixture::new()?;
    success(config(&f, &[]).output()?)?;
    let path = f.0.join(".ssh/sshpod");
    let unmanaged = format!("Host {ALIAS}\n  Port 8123\n# keep this block\n");
    fs::write(&path, format!("{}{unmanaged}", fs::read_to_string(&path)?))?;
    success(config(&f, &["--remove"]).output()?)?;
    assert_eq!(fs::read_to_string(path)?, unmanaged);
    Ok(())
}

#[test]
fn invalid_explicit_file_does_not_replace_the_remembered_destination() -> Result<()> {
    let f = Fixture::new()?;
    success(config(&f, &["--file", "saved hosts", "--forward-agent"]).output()?)?;
    fs::create_dir(f.0.join(".ssh"))?;
    let config_path = f.0.join("sshpod/config.yaml");
    let original = fs::read(&config_path)?;
    let rejected = config(&f, &["--file", "~/.ssh/config"]).output()?;
    assert!(!rejected.status.success());
    assert_eq!(fs::read(config_path)?, original);
    success(config(&f, &["--no-forward-agent"]).output()?)?;
    assert!(fs::read_to_string(f.0.join("saved hosts"))?.contains("ForwardAgent no"));
    assert_eq!(fs::read_dir(f.0.join(".ssh"))?.count(), 0);
    Ok(())
}

#[test]
fn copies_preserved_settings_to_an_explicit_file_and_refreshes_remembered_files() -> Result<()> {
    let f = Fixture::new()?;
    success(
        config(
            &f,
            &["--user", "developer", "--forward-agent", "--port", "2222"],
        )
        .output()?,
    )?;
    let default = f.0.join(".ssh/sshpod");
    let (out, _) = success(config(&f, &["--file", "alternate hosts"]).output()?)?;
    assert!(out.contains("Copied OpenSSH settings"), "{out}");
    let custom = f.0.join("alternate hosts");
    let original = fs::read_to_string(&default)?;
    assert_eq!(fs::read_to_string(&custom)?, original);
    let broken = original.patch(env!("CARGO_BIN_EXE_sshpod"), "/retired/sshpod");
    fs::write(&custom, &broken)?;
    fs::write(&default, &broken)?;
    success(
        f.command("local")
            .args(["ssh-config", "--refresh"])
            .output()?,
    )?;
    assert_eq!(fs::read_to_string(custom)?, original);
    assert_eq!(fs::read_to_string(default)?, original);
    Ok(())
}

#[test]
fn reports_an_explicit_custom_sshd_config_path_change() -> Result<()> {
    let f = Fixture::new()?;
    success(config(&f, &["--sshd-config", "/old sshd config"]).output()?)?;
    let (out, _) = success(config(&f, &["--sshd-config", "/new sshd config"]).output()?)?;
    assert!(
        out.contains("ProxyCommand sshd_config path updated"),
        "{out}"
    );
    assert!(
        fs::read_to_string(f.0.join(".ssh/sshpod"))?.contains(" --sshd-config '/new sshd config'")
    );
    Ok(())
}
