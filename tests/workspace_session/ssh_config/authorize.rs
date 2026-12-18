//! Exercise checked login detection and authorization through both providers.

use crate::Patch as _;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Command, Output},
};

use anyhow::{Result, ensure};

use super::{Fixture, script, stdio};

const FIRST: &str = "ssh-ed25519 AAAAAAAAAAAAAAAA";
const SECOND: &str = "ssh-rsa BBBBBBBBBBBBBBBB";
const THIRD: &str = "ssh-ed25519 CCCCCCCCCCCCCCCC";

fn fixture() -> Result<Fixture> {
    let f = stdio::fixture()?;
    script(
        &f.0.join("sshd"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    let podman = f.0.join("custom podman");
    let shim = fs::read_to_string(&podman)?.patch(
        "case \"$1 $2\" in",
        r#"
case "$*" in
    'exec --workdir / '*|'exec -i --workdir / '*)
        if [ "$2" = -i ]; then shift; fi
        shift 3
        if [ "$1" = --user ]; then
            [ "$2" = "${SESSION_SELECTOR:-developer}" ] || exit 93
            shift 2
        else
            [ "${SESSION_SELECTOR:-developer}" = image-default ] || exit 93
        fi
        [ "$1" = "$CID" ] || exit 93
        shift
        case "$1" in
            id)
                [ "$2" = -un ] || exit 93
                echo probe >> "$HOME/login-probes"
                if [ "${LOGIN_NAME-developer}" = nul ]; then
                    printf 'developer\000'
                else
                    printf '%s' "${LOGIN_NAME-developer}"
                fi
                exit "${LOGIN_STATUS:-0}" ;;
            /bin/sh)
                [ "$2" = -c ] && [ "$#" = 4 ] || exit 93
                if [ "$4" = sshpod-ssh-check-keys ]; then exec "$@"; fi
                [ "$4" = sshpod-ssh-authorize ] || exit 93
                printf '%s\n' "$@" > "$HOME/authorize-argv"
                if [ "${INSTALL_HOME+x}" = x ]; then export HOME=$INSTALL_HOME; fi
                if [ "${INSTALL_PATH+x}" = x ]; then export PATH=$INSTALL_PATH; fi
                exec "$@" ;;
        esac
        exit 93 ;;
esac
case "$1 $2" in"#,
    );
    script(
        &podman,
        &shim
            .patch(
                " [ \"$1\" = --workdir ]",
                r#" if [ "${SESSION_SELECTOR:-}" = image-default ] && [ "$3" != --user ]; then
     shift 2
     set -- --workdir "/work tree" --user image-default "$@"
 fi
 [ "$1" = --workdir ]"#,
            )
            .patch(
                "[ \"$3\" = --user ] && [ \"$4\" = developer ] || exit 93",
                "[ \"$3\" = --user ] && [ \"$4\" = \"${SESSION_SELECTOR:-developer}\" ] || exit 93",
            ),
    )?;
    Ok(f)
}

fn config(f: &Fixture, provider: &str) -> Command {
    let mut command = f.command(provider);
    command
        .args(["ssh-config", "--stdout", "demo", "--provider", provider])
        .env_remove("XDG_STATE_HOME");
    command
}

fn entry(output: Output, provider: &str, user: Option<&str>) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    let user_line = user.map_or_else(String::new, |user| format!("  User {user}\n"));
    assert!(text.starts_with(&format!(
        "Host demo.{provider}.sshpod\n  ForwardAgent no\n{user_line}  ServerAliveInterval 15\n  ServerAliveCountMax 3\n  ProxyCommand "
    )), "{text}");
    assert_eq!(
        text.lines().count(),
        5 + usize::from(user.is_some()),
        "{text}"
    );
    assert!(
        text.ends_with(&format!(" ssh-proxy demo --provider {provider} --stdio\n")),
        "{text}"
    );
    Ok(text)
}

#[test]
fn default_config_is_offline_and_omits_user() -> Result<()> {
    let f = Fixture::new()?;
    for program in ["ssh", "custom podman", "ssh-add"] {
        script(
            &f.0.join(program),
            "#!/bin/sh\ntouch \"$HOME/provider-called\"\nexit 99\n",
        )?;
    }
    for provider in ["local", "remote"] {
        entry(config(&f, provider).output()?, provider, None)?;
        entry(
            config(&f, provider).args(["--user", "custom"]).output()?,
            provider,
            Some("custom"),
        )?;
    }
    assert!(!f.0.join("provider-called").exists());
    Ok(())
}

#[test]
fn check_validates_the_session_login_name_and_keeps_an_explicit_user() -> Result<()> {
    let f = fixture()?;
    fs::create_dir(f.0.join(".ssh"))?;
    fs::write(f.0.join(".ssh/authorized_keys"), FIRST)?;
    for provider in ["local", "remote"] {
        let check = || {
            let mut command = config(&f, provider);
            command.arg("--check");
            command
        };
        let probes = f.0.join("login-probes");
        fs::write(&probes, "")?;
        entry(
            check().args(["--user", "explicit"]).output()?,
            provider,
            Some("explicit"),
        )?;
        assert_eq!(fs::read(&probes)?, b"probe\n");
        entry(
            check().env("LOGIN_NAME", "developer\n").output()?,
            provider,
            Some("developer"),
        )?;
        assert_eq!(fs::read(&probes)?, b"probe\nprobe\n");
        for (name, status) in [
            ("developer\n  ProxyCommand injected\n", "0"),
            ("nul", "0"),
            (" developer\n", "0"),
            ("", "0"),
            ("1001\n", "1"),
        ] {
            entry(
                check()
                    .env("LOGIN_NAME", name)
                    .env("LOGIN_STATUS", status)
                    .output()?,
                provider,
                None,
            )?;
        }
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"1001","remoteEnv":{"MODE":"hi there"}}"#,
        )?;
        entry(
            check()
                .env("SESSION_SELECTOR", "1001")
                .env("LOGIN_NAME", "numeric-user\n")
                .output()?,
            provider,
            Some("numeric-user"),
        )?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteEnv":{"MODE":"hi there"}}"#,
        )?;
        entry(
            check()
                .env("SESSION_SELECTOR", "image-default")
                .env("LOGIN_NAME", "image-user\n")
                .output()?,
            provider,
            Some("image-user"),
        )?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"MODE":"hi there"}}"#,
        )?;
    }
    Ok(())
}

#[test]
fn check_reports_absent_or_comment_only_authorized_keys_after_the_banner() -> Result<()> {
    let f = fixture()?;
    let run = || config(&f, "local").arg("--check").output();
    let missing = run()?;
    assert!(!missing.status.success());
    assert!(String::from_utf8(missing.stderr)?.contains("no authorized keys"));
    let explicit = config(&f, "local")
        .args(["--check", "--user", "developer"])
        .output()?;
    assert!(!explicit.status.success());
    assert!(String::from_utf8(explicit.stderr)?.contains("no authorized keys"));
    entry(
        config(&f, "local")
            .args(["--check", "--user", "another-account"])
            .output()?,
        "local",
        Some("another-account"),
    )?;
    fs::create_dir(f.0.join(".ssh"))?;
    fs::write(f.0.join(".ssh/authorized_keys"), "# no active keys\n  \n")?;
    let empty = run()?;
    assert!(!empty.status.success());
    assert!(String::from_utf8(empty.stderr)?.contains("--authorize-agent or --authorize-key"));
    fs::remove_file(f.0.join(".ssh/authorized_keys"))?;
    let keys = f.0.join(".ssh/persistent-keys");
    fs::write(&keys, FIRST)?;
    symlink(&keys, f.0.join(".ssh/authorized_keys"))?;
    entry(run()?, "local", Some("developer"))?;
    Ok(())
}

#[test]
fn authorizes_agent_and_files_with_clean_stdout_and_preserves_existing_restrictions() -> Result<()>
{
    for provider in ["local", "remote"] {
        let f = fixture()?;
        let ssh = f.0.join("ssh");
        script(
            &ssh,
            &fs::read_to_string(&ssh)?.patch(
                "#!/bin/sh\n",
                "#!/bin/sh\n[ \"$1\" = -o ] && [ \"$2\" = BatchMode=yes ] || exit 98\n",
            ),
        )?;
        let add = f.0.join("ssh-add");
        script(
            &add,
            &format!(
                "#!/bin/sh\n[ \"$1\" = -L ] && [ \"$SSH_ASKPASS_REQUIRE\" = never ] || exit 91\nread -r unused && exit 92\nprintf '%s\\n' '{FIRST} agent' '{THIRD} agent'\n"
            ),
        )?;
        let pubfile = f.0.join("a key's file.pub");
        let duplicate = f.0.join("duplicate.pub");
        fs::write(
            &pubfile,
            format!("# comment\n\n{FIRST} first\n{SECOND} file\n"),
        )?;
        fs::write(&duplicate, format!("{SECOND} duplicate\n"))?;
        let directory = f.0.join(".ssh");
        let keys = directory.join("authorized_keys");
        let agent_with_keys = f.0.join("ssh-add-with-keys");
        fs::rename(&add, &agent_with_keys)?;
        script(
            &add,
            "#!/bin/sh\necho 'The agent has no identities.'\nexit 1\n",
        )?;
        entry(
            config(&f, provider)
                .args(["--check", "--authorize-agent", "--authorize-key"])
                .arg(&pubfile)
                .output()?,
            provider,
            Some("developer"),
        )?;
        assert_eq!(mode(&directory)?, 0o700);
        assert_eq!(mode(&keys)?, 0o600);
        assert_eq!(
            fs::read_to_string(&keys)?,
            format!("{FIRST} first\n{SECOND} file\n")
        );
        fs::rename(&agent_with_keys, &add)?;
        let existing = format!(
            "# existing\nrestrict,command=\"echo \\\"with spaces\\\"\" {FIRST} restricted\n{SECOND} previous"
        );
        fs::write(&keys, &existing)?;
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o644))?;
        for _ in 0..2 {
            entry(
                config(&f, provider)
                    .args(["--check", "--authorize-agent", "--authorize-key"])
                    .arg(&pubfile)
                    .arg("--authorize-key")
                    .arg(&duplicate)
                    .output()?,
                provider,
                Some("developer"),
            )?;
            assert_eq!(
                fs::read_to_string(&keys)?,
                format!("{existing}\n{THIRD} agent\n")
            );
            assert_eq!(mode(&keys)?, 0o600);
            assert_eq!(fs::read_dir(&directory)?.count(), 1);
        }
        let argv = fs::read_to_string(f.0.join("authorize-argv"))?;
        for key in [FIRST, SECOND, THIRD] {
            assert!(!argv.contains(key));
        }
    }
    Ok(())
}

fn mode(path: &Path) -> Result<u32> {
    Ok(fs::metadata(path)?.permissions().mode() & 0o777)
}

fn fails(output: Output, message: &str) -> Result<()> {
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains(message), "{error}");
    Ok(())
}

#[test]
fn authorization_refuses_symlinks_and_nonregular_destinations_without_touching_targets()
-> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        let public = f.0.join("key.pub");
        fs::write(&public, FIRST)?;
        let target = f.0.join("unrelated");
        fs::create_dir(&target)?;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
        let outside = target.join("unrelated-file");
        fs::write(&outside, b"unchanged")?;
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644))?;
        let ssh = f.0.join(".ssh");
        let keys = ssh.join("authorized_keys");
        let authorize = || {
            let mut command = config(&f, provider);
            command.arg("--authorize-key").arg(&public);
            command
        };
        symlink(&target, &ssh)?;
        fails(authorize().output()?, "refuses a symlink at ~/.ssh")?;
        assert_eq!(mode(&target)?, 0o755);
        assert_eq!(fs::read_dir(&target)?.count(), 1);
        fs::remove_file(&ssh)?;
        fs::create_dir(&ssh)?;
        symlink(&outside, &keys)?;
        fails(
            authorize().output()?,
            "refuses a symlink at ~/.ssh/authorized_keys",
        )?;
        assert_eq!(fs::read_link(&keys)?, outside);
        assert_eq!(fs::read(&outside)?, b"unchanged");
        assert_eq!(mode(&outside)?, 0o644);
        fs::remove_file(&keys)?;
        fs::create_dir(&keys)?;
        fails(authorize().output()?, "must be a regular file")?;
        assert_eq!(fs::read_dir(&keys)?.count(), 0);
        for invalid in ["relative", "/control\n", "/control\u{85}"] {
            fails(
                authorize().env("INSTALL_HOME", invalid).output()?,
                "session HOME must be absolute",
            )?;
        }
    }
    Ok(())
}

#[test]
fn invalid_client_sources_fail_before_provider_access() -> Result<()> {
    let f = Fixture::new()?;
    for name in ["ssh", "custom podman"] {
        script(
            &f.0.join(name),
            "#!/bin/sh\ntouch \"$HOME/provider-called\"\nexit 99\n",
        )?;
    }
    let file = f.0.join("key.pub");
    let link = f.0.join("symlink.pub");
    fs::write(&file, FIRST)?;
    symlink(&file, &link)?;
    let authorize = |path: &Path| {
        config(&f, "remote")
            .args(["--check", "--authorize-key"])
            .arg(path)
            .output()
    };
    fails(authorize(&link)?, "without following symlinks")?;
    fails(authorize(&f.0)?, "regular public key file")?;
    fs::write(&file, "x".repeat(64 * 1024 + 1))?;
    fails(authorize(&file)?, "file exceeds 64 KiB")?;
    fs::write(&file, "-----BEGIN OPENSSH PRIVATE KEY-----")?;
    fails(authorize(&file)?, "private key material rejected")?;
    script(
        &f.0.join("ssh-add"),
        "#!/bin/sh\necho 'The agent has no identities.'\nexit 1\n",
    )?;
    fails(
        config(&f, "remote")
            .args(["--check", "--authorize-agent"])
            .output()?,
        "no public keys found",
    )?;
    assert!(!f.0.join("provider-called").exists());
    Ok(())
}

#[test]
fn authorizes_agent_and_detects_user_without_probing_the_banner() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        script(
            &f.0.join("ssh-add"),
            &format!("#!/bin/sh\nprintf '%s\\n' '{FIRST} agent'\n"),
        )?;
        entry(
            config(&f, provider).arg("--authorize-agent").output()?,
            provider,
            Some("developer"),
        )?;
        assert_eq!(
            fs::read_to_string(f.0.join(".ssh/authorized_keys"))?,
            format!("{FIRST} agent\n")
        );
        assert_eq!(fs::read(f.0.join("login-probes"))?, b"probe\n");
        assert!(!f.0.join("relay-executions").exists());
    }
    Ok(())
}

#[test]
fn authorization_fills_the_login_for_each_transport() -> Result<()> {
    for transport in [&["--sshpod-agent"][..], &["--stdio"], &["--port", "2222"]] {
        let f = fixture()?;
        let public = f.0.join("login.pub");
        fs::write(&public, format!("{FIRST}\n"))?;
        let run = |extra: &[&str], name: &str, status: &str| -> Result<_> {
            let output = f
                .command("remote")
                .env_remove("XDG_STATE_HOME")
                .env("LOGIN_NAME", name)
                .env("LOGIN_STATUS", status)
                .args(["ssh-config", "demo", "--provider", "remote"])
                .args(transport)
                .arg("--authorize-key")
                .arg(&public)
                .args(extra)
                .output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok((
                String::from_utf8(output.stdout)?,
                String::from_utf8(output.stderr)?,
            ))
        };
        let path = f.0.join(".ssh/sshpod");
        let probes = f.0.join("login-probes");
        let (raw, report) = run(&["--stdout"], "developer\n", "0")?;
        assert!(raw.contains("  User developer\n"), "{raw}");
        assert!(
            !raw.contains("User unset →") && !raw.contains("Authorized"),
            "{raw}"
        );
        assert!(report.contains("User unset → developer"), "{report}");
        assert!(!path.exists());

        let (failed, _) = run(&[], "developer", "1")?;
        assert!(!failed.contains("User unset →"), "{failed}");
        assert!(!fs::read_to_string(&path)?.contains("  User "));
        let (invalid, _) = run(&[], "developer\n  ProxyCommand injected", "0")?;
        assert!(!invalid.contains("User unset →"), "{invalid}");
        assert!(!fs::read_to_string(&path)?.contains("  User "));
        let (updated, _) = run(&[], "developer", "0")?;
        assert!(updated.contains("User unset → developer"), "{updated}");
        assert!(fs::read_to_string(&path)?.contains("  User developer\n"));
        assert_eq!(fs::read(&probes)?, b"probe\nprobe\nprobe\nprobe\n");

        let (kept, _) = run(&[], "other", "0")?;
        assert!(kept.contains("Kept OpenSSH host"), "{kept}");
        assert!(fs::read_to_string(&path)?.contains("  User developer\n"));
        run(&["--user", "explicit"], "other", "0")?;
        assert!(fs::read_to_string(&path)?.contains("  User explicit\n"));
        let (explicit, _) = run(&["--stdout", "--user", "explicit"], "other", "0")?;
        assert!(explicit.contains("  User explicit\n"), "{explicit}");
        assert_eq!(fs::read(probes)?, b"probe\nprobe\nprobe\nprobe\n");
        assert_eq!(
            fs::read_to_string(f.0.join(".ssh/authorized_keys"))?,
            format!("{FIRST}\n")
        );
        assert!(!f.0.join("relay-executions").exists());
    }
    Ok(())
}

#[test]
fn agent_read_rejects_oversized_output_and_times_out() -> Result<()> {
    let f = Fixture::new()?;
    let add = f.0.join("ssh-add");
    let command = || {
        let mut command = config(&f, "local");
        command.arg("--authorize-agent");
        command
    };
    script(&add, "#!/bin/sh\nhead -c 65537 /dev/zero\n")?;
    fails(command().output()?, "returned more than 64 KiB")?;
    script(&add, "#!/bin/sh\nexec sleep 20\n")?;
    let start = std::time::Instant::now();
    fails(command().output()?, "ssh-add -L timed out")?;
    assert!(start.elapsed() < std::time::Duration::from_secs(15));
    assert!(!f.0.join("authorize-argv").exists());
    Ok(())
}

#[test]
fn authorizes_and_merges_without_awk_and_reports_missing_utilities() -> Result<()> {
    let f = fixture()?;
    let minimal_bin = f.0.join("minimal-bin");
    fs::create_dir(&minimal_bin)?;
    let path_var = std::env::var_os("PATH").ok_or_else(|| anyhow::anyhow!("expected PATH"))?;
    for tool in ["mkdir", "chmod", "mktemp", "ln", "mv", "rm", "rmdir"] {
        let source = std::env::split_paths(&path_var)
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
            .ok_or_else(|| anyhow::anyhow!("expected {tool} on host PATH"))?;
        symlink(source, minimal_bin.join(tool))?;
    }
    let first = f.0.join("first.pub");
    let combined = f.0.join("combined.pub");
    fs::write(&first, format!("{FIRST} first\n"))?;
    fs::write(
        &combined,
        format!("{FIRST} dup\n{SECOND} dup\n{THIRD} added\n"),
    )?;
    let keys = f.0.join(".ssh/authorized_keys");
    let run = |file: &Path, path_env: &Path| {
        config(&f, "local")
            .env("INSTALL_PATH", path_env)
            .arg("--authorize-key")
            .arg(file)
            .output()
    };

    // Fresh install with no awk or sed on PATH.
    entry(run(&first, &minimal_bin)?, "local", Some("developer"))?;
    assert_eq!(fs::read_to_string(&keys)?, format!("{FIRST} first\n"));
    assert_eq!(mode(&keys)?, 0o600);

    // Merge against existing lines with quoted-space options, tabs, glob chars, and no trailing LF.
    let existing = format!(
        "# existing *[glob]?\nrestrict,command=\"echo \\\"with spaces\\\"\" {FIRST} restricted\nfrom=\"10.0.0.1\"\t{SECOND}\tprevious"
    );
    fs::write(&keys, &existing)?;
    for _ in 0..2 {
        entry(run(&combined, &minimal_bin)?, "local", Some("developer"))?;
        assert_eq!(
            fs::read_to_string(&keys)?,
            format!("{existing}\n{THIRD} added\n")
        );
        assert_eq!(mode(&keys)?, 0o600);
        assert_eq!(fs::read_dir(f.0.join(".ssh"))?.count(), 1);
    }

    // Missing core utilities produce an actionable exit-127 diagnostic.
    let empty_bin = f.0.join("empty-bin");
    fs::create_dir(&empty_bin)?;
    fails(
        run(&first, &empty_bin)?,
        "a required container utility was not found",
    )?;
    Ok(())
}

#[test]
fn check_adds_a_detected_login_when_the_recorded_user_is_unset() -> Result<()> {
    let f = fixture()?;
    fs::create_dir(f.0.join(".ssh"))?;
    fs::write(f.0.join(".ssh/authorized_keys"), format!("{FIRST}\n"))?;
    let run = |extra: &[&str]| {
        f.command("local")
            .env_remove("XDG_STATE_HOME")
            .args(["ssh-config", "demo", "--provider", "local"])
            .args(extra)
            .output()
    };
    let initial = run(&[])?;
    ensure!(
        initial.status.success(),
        "{}",
        String::from_utf8_lossy(&initial.stderr)
    );
    let path = f.0.join(".ssh/sshpod");
    assert!(!fs::read_to_string(&path)?.contains("  User "));
    let checked = run(&["--check"])?;
    ensure!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    assert!(String::from_utf8(checked.stdout)?.contains("User unset → developer"));
    assert!(fs::read_to_string(path)?.contains("  User developer\n"));
    Ok(())
}

#[test]
fn reports_authorized_keys_without_key_material_even_when_the_entry_is_kept() -> Result<()> {
    let f = fixture()?;
    script(
        &f.0.join("ssh-add"),
        &format!("#!/bin/sh\nprintf '%s\\n' '{FIRST} agent' '{THIRD} agent'\n"),
    )?;
    let pubfile = f.0.join("extra.pub");
    fs::write(&pubfile, format!("{SECOND} file\n{FIRST} again\n"))?;
    let keys = f.0.join(".ssh/authorized_keys");
    let managed = |extra: &[&std::ffi::OsStr]| -> Result<(String, String)> {
        let output = f
            .command("local")
            .args(["ssh-config", "demo", "--provider", "local"])
            .args(["--forward-agent", "--authorize-agent", "--check"])
            .args(extra)
            .env_remove("XDG_STATE_HOME")
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?,
        ))
    };
    let from_agent = "Authorized 2 public keys from the local SSH agent for workspace \"demo\" on provider \"local\"\n";
    let (stdout, _) = managed(&[])?;
    let file = f.0.join(".ssh/sshpod");
    assert_eq!(
        stdout,
        format!(
            "{from_agent}Wrote OpenSSH host \"demo.local.sshpod\" to {}\n  User unset → developer\n",
            file.display()
        )
    );

    // A rebuilt container has lost the keys while the entry is unchanged.
    fs::remove_file(&keys)?;
    let (stdout, stderr) = managed(&[])?;
    assert_eq!(
        stdout,
        format!(
            "{from_agent}Kept OpenSSH host \"demo.local.sshpod\" in {}\n",
            file.display()
        )
    );
    assert_eq!(
        fs::read_to_string(&keys)?,
        format!("{FIRST} agent\n{THIRD} agent\n")
    );

    let (both, both_errors) = managed(&["--authorize-key".as_ref(), pubfile.as_os_str()])?;
    assert!(
        both.starts_with(
            "Authorized 3 public keys (2 from --authorize-key, 1 from the local SSH agent) for workspace"
        ),
        "{both}"
    );
    for text in [&stdout, &stderr, &both, &both_errors] {
        for key in ["AAAAAAAAAAAAAAAA", "BBBBBBBBBBBBBBBB", "CCCCCCCCCCCCCCCC"] {
            assert!(!text.contains(key), "{text}");
        }
    }

    // A printed entry keeps standard output for the entry alone.
    let output = config(&f, "local")
        .args(["--check", "--authorize-agent"])
        .output()?;
    let report = String::from_utf8(output.stderr.clone())?;
    assert!(report.contains(from_agent.trim_end()), "{report}");
    assert!(!entry(output, "local", Some("developer"))?.contains("Authorized"));
    Ok(())
}
