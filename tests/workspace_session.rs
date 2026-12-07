use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const GIT: &str = "[user]\n\tsigningkey = ssh-ed25519 fixture-public\n[gpg \"ssh\"]\n\tprogram = /usr/bin/ssh-keygen\n\tallowedSignersFile = ~/.config/git/signers\n";

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn script(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
impl Fixture {
    fn new() -> Result<Self> {
        let out = Command::new("mktemp").args(["-d"]).output()?;
        ensure!(out.status.success(), "mktemp failed");
        let f = Self(PathBuf::from(String::from_utf8(out.stdout)?.trim()));
        let dir = &f.0;
        fs::create_dir_all(dir.join("sshpod"))?;
        fs::create_dir(dir.join("project"))?;
        fs::write(dir.join(".gitconfig"), GIT)?;
        fs::write(
            dir.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"MODE":"hi there"}}"#,
        )?;
        script(
            &dir.join("ssh"),
            r#"#!/bin/sh
[ "$1" = "-i" ] && [ "$2" = "identity file" ] && [ "$3" = "-T" ] && [ "$4" = "--" ] && [ "$5" = "my-alias" ] || exit 98
exec /bin/sh -c "$6"
"#,
        )?;
        script(
            &dir.join("custom podman"),
            r#"#!/bin/sh
case "$1 $2" in
'--version ') echo 'podman version fixture';;
'container exists') [ "$STATE" != missing ];;
'container inspect') [ "$STATE" != missing ] || exit 125
 printf '[{"Id":"%s","State":{"Status":"%s"},"Config":{"Labels":{"sshpod.managed":"%s","sshpod.workspace":"demo","sshpod.provider":"%s"}}}]' "$CID" "$STATE" "$MANAGED" "$TARGET";;
'exec -i')
 shift 2
 [ "$1" = --workdir ] && [ "$2" = "/work tree" ] && [ "$3" = --user ] && [ "$4" = developer ] && [ "$5" = --env ] && [ "$6" = 'MODE=hi there' ] && [ "$7" = "$CID" ] || exit 93
 shift 7
 exec "$@";;
*) exit 99;;
esac
"#,
        )?;
        let root = dir.display();
        fs::write(
            dir.join("sshpod/config.yaml"),
            format!(
                "providers:\n  local:\n    type: local\n    podman: '{root}/custom podman'\n  remote:\n    type: ssh\n    host: my-alias\n    sshArgs: ['-i', 'identity file']\n    podman: '{root}/custom podman'\nworkspaces:\n  demo:\n    targets:\n      local:\n        source: '{root}/project'\n      remote:\n        source: '{root}/project'\n"
            ),
        )?;
        Ok(f)
    }
    fn command(&self, target: &str) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sshpod"));
        c.env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", &self.0)
            .env("PATH", format!("{}:/usr/bin:/bin", self.0.display()))
            .env("CID", ID)
            .env("STATE", "running")
            .env("MANAGED", "true")
            .env("TARGET", target);
        c
    }
}

#[test]
fn streams_binary_io_and_preserves_status_and_arguments_on_both_transports() -> Result<()> {
    let f = Fixture::new()?;
    let arg = "two words ' quote \" $HOME ; * a{b,c} \nλ";
    for target in ["local", "remote"] {
        let mut child = f
            .command(target)
            .args([
                "exec",
                "demo",
                "--provider",
                target,
                "--",
                "sh",
                "-c",
                r#"test "$#" = 2 && test -z "$2" || exit 94; printf '%s' "$1" >&2; cat; exit 37"#,
                "sh",
                arg,
                "",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("missing pipe")?
            .write_all(b"\0\xff\n")?;
        let Output {
            status,
            stdout,
            stderr,
        } = child.wait_with_output()?;
        assert_eq!(
            status.code(),
            Some(37),
            "{}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(stdout, b"\0\xff\n");
        assert_eq!(stderr, arg.as_bytes());
    }
    assert_eq!(fs::read(f.0.join(".gitconfig"))?, GIT.as_bytes());
    Ok(())
}

#[test]
fn refuses_missing_stopped_and_foreign_containers() -> Result<()> {
    let f = Fixture::new()?;
    for (state, managed, diagnostic) in [
        ("exited", "true", "sshpod up"),
        ("missing", "true", "sshpod up"),
        ("running", "false", "unmanaged"),
    ] {
        for args in [
            ["exec", "demo", "--provider", "local", "--", "true"].as_slice(),
            &["forward", "demo", "--provider", "local", "8080"],
        ] {
            let out = f
                .command("local")
                .env("STATE", state)
                .env("MANAGED", managed)
                .args(args)
                .output()?;
            assert!(!out.status.success());
            assert!(String::from_utf8(out.stderr)?.contains(diagnostic));
        }
    }
    Ok(())
}

#[test]
fn down_checks_ownership_and_status_distinguishes_absence() -> Result<()> {
    let f = Fixture::new()?;
    let out = f
        .command("local")
        .env("MANAGED", "false")
        .args(["down", "demo", "--provider", "local"])
        .output()?;
    // The availability probe precedes inspection.
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("unmanaged"));
    for state in ["missing", "exited", "running"] {
        let out = f
            .command("local")
            .env("STATE", state)
            .args(["status", "demo", "--provider", "local"])
            .output()?;
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout)?.contains(&format!("State: {state}")));
    }
    Ok(())
}

#[test]
fn uses_the_default_bound_provider_and_reports_preflight_failures() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let config = fs::read_to_string(&path)?;
    fs::write(&path, format!("defaultProvider: remote\n{config}"))?;
    let ok = f
        .command("remote")
        .args(["exec", "demo", "--", "true"])
        .output()?;
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let explicit = f
        .command("local")
        .args(["exec", "demo", "--provider", "local", "--", "true"])
        .output()?;
    assert!(explicit.status.success());
    for (code, expected) in [(255, "unreachable"), (127, "not installed")] {
        script(&f.0.join("ssh"), &format!("#!/bin/sh\nexit {code}\n"))?;
        let out = f
            .command("remote")
            .args(["exec", "demo", "--", "true"])
            .output()?;
        assert!(!out.status.success());
        assert!(String::from_utf8(out.stderr)?.contains(expected));
    }
    Ok(())
}

#[test]
fn rejects_ssh_arguments_that_replace_the_destination() -> Result<()> {
    let f = Fixture::new()?;
    for arg in ["other-host", "--", "-n", "-oRemoteCommand=other"] {
        let out = f
            .command("local")
            .args([
                "provider",
                "add",
                "other",
                "--type",
                "ssh",
                "--host",
                "alias",
                "--ssh-arg",
                arg,
            ])
            .output()?;
        assert!(!out.status.success());
    }
    Ok(())
}

#[test]
fn resumes_failed_hooks_and_detects_creation_drift_before_restart() -> Result<()> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("fixtures/podman-lifecycle.sh"),
    )?;
    let path = f.0.join("project/.devcontainer.json");
    let spec = serde_json::json!({"image":"alpine","onCreateCommand":"echo once >> hooks",
        "postCreateCommand":"test -f ready", "postStartCommand":"echo start >> hooks"});
    fs::write(&path, serde_json::to_vec(&spec)?)?;
    let up = || {
        f.command("local")
            .args(["up", "demo", "--provider", "local"])
            .output()
    };
    let down = || {
        f.command("local")
            .args(["down", "demo", "--provider", "local"])
            .output()
    };
    assert!(String::from_utf8(up()?.stderr)?.contains("postCreateCommand"));
    fs::write(f.0.join("ready"), "")?;
    assert!(up()?.status.success());
    assert!(up()?.status.success());
    assert!(down()?.status.success());
    assert!(down()?.status.success());
    let mut changed = spec.clone();
    changed.as_object_mut().context("expected object")?.insert(
        "containerEnv".into(),
        serde_json::json!({"FOO":"different"}),
    );
    fs::write(&path, serde_json::to_vec(&changed)?)?;
    let out = up()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("configuration drift"));
    assert_eq!(fs::read_to_string(f.0.join("state"))?, "exited\n");
    fs::write(&path, serde_json::to_vec_pretty(&spec)?)?;
    assert!(up()?.status.success());
    assert_eq!(
        fs::read_to_string(f.0.join("hooks"))?,
        "once\nstart\nstart\n"
    );
    assert_eq!(fs::read(f.0.join(".gitconfig"))?, GIT.as_bytes());
    Ok(())
}

#[test]
fn delete_preserves_bindings_on_foreign_container_or_runtime_failure() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let before = fs::read(&path)?;
    for managed in ["false", "true"] {
        let result = f
            .command("local")
            .env("MANAGED", managed)
            .args(["delete", "demo", "--provider", "local"])
            .output()?;
        assert!(!result.status.success());
        if managed == "false" {
            assert!(String::from_utf8(result.stderr)?.contains("unmanaged"));
        }
        assert_eq!(fs::read(&path)?, before);
    }
    let result = f
        .command("local")
        .env("STATE", "missing")
        .args(["delete", "demo", "--provider", "local"])
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let result = f
        .command("remote")
        .args(["status", "demo", "--provider", "remote"])
        .output()?;
    assert!(result.status.success());
    Ok(())
}

#[test]
fn sync_rejects_an_existing_target_before_transferring_files() -> Result<()> {
    let f = Fixture::new()?;
    let yaml = f.0.join("sshpod/config.yaml");
    let before = fs::read(&yaml)?;
    let out = f
        .command("remote")
        .args(["sync", "demo", "--provider", "remote"])
        .current_dir(f.0.join("project"))
        .output()?;
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)?.contains("cannot replace an existing target"));
    assert_eq!(fs::read(yaml)?, before);
    assert_eq!(fs::read(f.0.join(".gitconfig"))?, GIT.as_bytes());
    Ok(())
}

#[test]
fn refuses_to_rebuild_a_foreign_container() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("sshpod/config.yaml");
    let before = fs::read(&path)?;
    let result = f
        .command("local")
        .env("MANAGED", "false")
        .args(["rebuild", "demo", "--provider", "local"])
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("unmanaged"));
    assert_eq!(fs::read(path)?, before);
    Ok(())
}

#[test]
fn sync_resolves_configuration_and_temporary_storage_before_snapshotting() -> Result<()> {
    let f = Fixture::new()?;
    let project = f.0.join("project");
    let sync = || {
        let mut command = f.command("remote");
        command
            .current_dir(&project)
            .args(["sync", "new", "--provider", "remote"]);
        command
    };
    let settings = f.0.join("sshpod");
    let moved = project.join("settings");
    fs::rename(&settings, &moved)?;
    std::os::unix::fs::symlink(&moved, &settings)?;
    let result = sync().output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("configuration must be outside"));
    fs::remove_file(&settings)?;
    fs::rename(&moved, &settings)?;

    let config = settings.join("config.yaml");
    let private_file = project.join("private-fixture-config");
    fs::rename(&config, &private_file)?;
    std::os::unix::fs::symlink(&private_file, &config)?;
    let result = sync().output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("configuration must be outside"));
    fs::remove_file(&config)?;
    fs::rename(&private_file, &config)?;

    let temp_link = f.0.join("temporary");
    std::os::unix::fs::symlink(&project, &temp_link)?;
    let result = sync().env("TMPDIR", &temp_link).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("temporary Git storage must be outside"));
    Ok(())
}

struct SyncProject {
    fixture: Fixture,
    project: PathBuf,
    remote: PathBuf,
}

impl SyncProject {
    fn new() -> Result<Self> {
        let f = Fixture::new()?;
        let project = f.0.join("project");
        let remote = f.0.join("provider");
        fs::create_dir_all(remote.join("bin"))?;
        script(
            &f.0.join("ssh"),
            r#"#!/bin/sh
for command do :; done
cd "$TEST_PROVIDER" || exit 1
unset GIT_WORK_TREE GIT_DIR
export HOME="$TEST_PROVIDER" PATH="$TEST_PROVIDER/bin:/usr/bin:/bin"
export GIT_CONFIG_GLOBAL="$TEST_PROVIDER/.gitconfig"
exec /bin/sh -c "$command"
"#,
        )?;
        script(
            &remote.join("bin/git"),
            r#"#!/bin/sh
if test "$1" = init && test -f "$HOME/fail-init"; then exit 69; fi
exec /usr/bin/git "$@"
"#,
        )?;
        fs::write(
            remote.join(".gitconfig"),
            "[core]\n    excludesFile = ~/excludes\n",
        )?;
        fs::write(remote.join("excludes"), "collision\n")?;
        Ok(Self {
            fixture: f,
            project,
            remote,
        })
    }

    fn sync(&self) -> Result<Output> {
        Ok(self
            .fixture
            .command("remote")
            .current_dir(&self.project)
            .env("TEST_PROVIDER", &self.remote)
            .args(["sync", "new", "--provider", "remote"])
            .output()?)
    }

    fn checkout(&self) -> Result<PathBuf> {
        let locations = fs::read_dir(self.remote.join(".local/share/sshpod/synced"))?
            .collect::<std::io::Result<Vec<_>>>()?;
        ensure!(locations.len() == 1, "expected one reserved checkout");
        Ok(locations
            .first()
            .context("missing reserved checkout")?
            .path())
    }
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "executes Linux provider utilities (including flock) locally"
)]
fn sync_resumes_one_private_checkout_and_preserves_first_merge_conflicts() -> Result<()> {
    let f = SyncProject::new()?;
    fs::write(f.project.join("collision"), "client contents")?;
    let fail = f.remote.join("fail-init");
    fs::write(&fail, "")?;
    for _ in 0..2 {
        let result = f.sync()?;
        assert!(!result.status.success(), "{result:?}");
    }
    let checkout = f.checkout()?;
    let pending = f
        .fixture
        .command("remote")
        .current_dir(&f.project)
        .args(["up", "new", "--provider", "remote"])
        .output()?;
    assert!(!pending.status.success());
    assert!(String::from_utf8(pending.stderr)?.contains("initial sync incomplete"));

    // An unrelated directory occupying the reserved path must be left alone.
    let original = f.remote.join("private-original");
    fs::rename(&checkout, &original)?;
    fs::create_dir(&checkout)?;
    fs::write(checkout.join("fixture"), "unrelated")?;
    let result = f.sync()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("unrelated data"));
    assert_eq!(fs::read_to_string(checkout.join("fixture"))?, "unrelated");
    fs::remove_dir_all(&checkout)?;
    fs::rename(original, &checkout)?;
    let conflict = checkout.join("collision");
    fs::write(&conflict, "remote-only contents")?;
    fs::remove_file(fail)?;
    let result = f.sync()?;
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(&conflict)?, "remote-only contents");
    fs::remove_file(&conflict)?;
    let result = f.sync()?;
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(&conflict)?, "client contents");
    Ok(())
}

fn fixture_git(directory: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .arg("-C")
        .arg(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()?;
    ensure!(result.status.success(), "{result:?}");
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "executes Linux provider utilities (including flock) locally"
)]
fn sync_refuses_to_replace_tracked_files_with_a_gitlink() -> Result<()> {
    let f = SyncProject::new()?;
    let nested = f.project.join("library");
    fs::create_dir(&nested)?;
    fs::write(nested.join("module"), "ordinary tracked contents")?;
    fs::create_dir_all(f.fixture.0.join("git"))?;
    fs::write(f.fixture.0.join("git/ignore"), "global-ignore-fixture\n")?;
    fs::write(f.project.join("global-ignore-fixture"), "excluded")?;
    let result = f.sync()?;
    assert!(result.status.success(), "{result:?}");
    let checkout = f.checkout()?;
    assert!(!checkout.join("global-ignore-fixture").exists());

    fixture_git(&nested, &["init", "--template="])?;
    fixture_git(&nested, &["add", "."])?;
    fixture_git(
        &nested,
        &["commit", "--no-gpg-sign", "-qm", "Create fixture"],
    )?;
    let result = f.sync()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("gitlinks"));
    assert_eq!(
        fs::read_to_string(checkout.join("library/module"))?,
        "ordinary tracked contents"
    );
    Ok(())
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "executes Linux provider utilities (including flock) locally"
)]
fn sync_heals_the_completed_merge_and_refuses_a_legacy_gitlink() -> Result<()> {
    let f = SyncProject::new()?;
    let result = f.sync()?;
    assert!(result.status.success(), "{result:?}");
    let checkout = f.checkout()?;
    let git = |args: &[&str]| fixture_git(&checkout, args);

    // A disconnect after the merge but before recording the baseline.
    git(&["update-ref", "refs/sshpod/base", "HEAD^"])?;
    let result = f.sync()?;
    assert!(result.status.success(), "{result:?}");
    let head = git(&["rev-parse", "HEAD"])?;
    assert_eq!(git(&["rev-parse", "refs/sshpod/base"])?, head);

    // Older clients could create an apparently clean baseline with a gitlink.
    git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        &head,
        "legacy",
    ])?;
    git(&[
        "commit",
        "--no-gpg-sign",
        "-qm",
        "Legacy sync with a gitlink",
    ])?;
    git(&["update-ref", "refs/sshpod/base", "HEAD"])?;
    let legacy = git(&["rev-parse", "HEAD"])?;
    let result = f.sync()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("gitlinks"));
    assert_eq!(git(&["rev-parse", "HEAD"])?, legacy);
    Ok(())
}
