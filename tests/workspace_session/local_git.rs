//! Exercise local Git targets with an isolated home, caller directories and Podman.

use crate::Patch as _;
use std::{
    ffi::OsString,
    fs,
    os::unix::{ffi::OsStringExt, fs::symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{Fixture, fixture_git, script, source::URL};

struct LocalGit {
    fixture: Fixture,
    home: PathBuf,
    project: PathBuf,
    origin: PathBuf,
    first: PathBuf,
    second: PathBuf,
}

impl LocalGit {
    fn new() -> Result<Self> {
        let fixture = Fixture::new()?;
        if cfg!(target_os = "macos") {
            fixture.configure_linux_ssh()?;
        }
        let home = fixture.0.join("physical home 'λ'");
        let first = fixture.0.join("first");
        let second = fixture.0.join("second");
        for dir in [&home, &first, &second, &fixture.0.join("runtime")] {
            fs::create_dir(dir)?;
        }
        symlink(&home, fixture.0.join("home-link"))?;
        // Up and session commands must never discover config through the cwd.
        fs::create_dir_all(second.join(".local/share/sshpod/workspaces"))?;
        fs::write(second.join(".devcontainer.json"), "invalid caller config")?;

        let project = fixture.0.join("project");
        let origin = fixture.0.join("origin.git");
        fixture_git(&fixture.0, &["init", "--bare", "-qb", "main", "origin.git"])?;
        fixture_git(&project, &["init", "-qb", "main"])?;
        fixture_git(&project, &["add", "."])?;
        fixture_git(&project, &["commit", "--no-gpg-sign", "-qm", "Root config"])?;
        fixture_git(&project, &["checkout", "-qb", "topic"])?;
        fs::create_dir_all(project.join("services/api"))?;
        fs::write(
            project.join("services/api/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/api","remoteUser":"developer","remoteEnv":{"MODE":"nested"},"initializeCommand":"pwd -P >> \"$HOME/init\"","postCreateCommand":"echo created >> \"$HOME/created\""}"#,
        )?;
        symlink("services/api", project.join("current"))?;
        fixture_git(&project, &["add", "."])?;
        fixture_git(
            &project,
            &["commit", "--no-gpg-sign", "-qm", "Nested config"],
        )?;
        fixture_git(&project, &["push", "-q", utf8(&origin)?, "main", "topic"])?;

        let config = fixture.0.join("sshpod/config.yaml");
        let original = fs::read_to_string(&config)?;
        let (providers, _) = original
            .split_once("workspaces:")
            .context("fixture providers")?;
        fs::write(config, providers)?;
        let podman = include_str!("../fixtures/podman-rebuild.sh")
            .patch(
                "lookup \"$5\" || exit 125",
                "lookup \"$5\" || exit 125\n                if [ \"$4\" = '{{json .Mounts}}' ]; then exec cat mounts; fi",
            )
            .patch(
                "--env) export",
                "--workdir) workdir=$2; shift ;;\n                --env) export",
            )
            .patch(
                "        exec \"$@\" ;;",
                "        if [ -d \"${workdir:-}\" ]; then cd \"$workdir\"; fi\n        exec \"$@\" ;;",
            );
        script(&fixture.0.join("custom podman"), &podman)?;
        Ok(Self {
            fixture,
            home,
            project,
            origin,
            first,
            second,
        })
    }

    fn command(&self, directory: &Path, args: &[&str]) -> Command {
        let mut cmd = self.fixture.command("local");
        cmd.current_dir(directory)
            .env("HOME", self.fixture.0.join("home-link"))
            .env("RUNTIME_HOME", self.fixture.0.join("runtime"))
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", self.origin.display()),
            )
            .env("GIT_CONFIG_VALUE_0", URL)
            .args(args)
            .args(["--provider", "local"]);
        cmd
    }

    fn run(&self, directory: &Path, args: &[&str]) -> Result<Output> {
        Ok(self.command(directory, args).output()?)
    }

    fn checkout_parent(&self) -> PathBuf {
        self.home.join(".local/share/sshpod/workspaces")
    }

    fn checkout(&self) -> Result<PathBuf> {
        for entry in fs::read_dir(self.checkout_parent())? {
            let path = entry?.path();
            if path.join(".git").is_dir() {
                return Ok(path);
            }
        }
        anyhow::bail!("managed checkout is missing")
    }
}

fn utf8(path: &Path) -> Result<&str> {
    path.to_str().context("fixture path is not UTF-8")
}

fn success(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn failure(output: Output, message: &str) -> Result<()> {
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(
        !output.status.success() && stderr.contains(message),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn positional_git_target_uses_saved_subdirectory_from_any_cwd() -> Result<()> {
    let f = LocalGit::new()?;
    let args = [
        "up", URL, "--name", "api", "--ref", "topic", "--subdir", "current",
    ];
    success(f.run(&f.first, &args)?)?;
    let checkout = f.checkout()?;
    assert!(
        checkout
            .file_name()
            .context("fixture checkout leaf")?
            .as_encoded_bytes()
            .starts_with(b"api-local.")
    );
    let api = checkout.join("services/api");
    assert_eq!(
        fs::read_to_string(f.home.join("init"))?.trim_end(),
        utf8(&api)?
    );
    assert_eq!(fs::read_to_string(f.home.join("created"))?, "created\n");
    fs::write(api.join("local-edits"), "preserve this work")?;
    assert!(success(f.run(&f.second, &args)?)?.contains("reused"));
    assert!(api.join("local-edits").is_file());
    failure(
        f.run(&f.second, &["up", "api", "--ref", "main"])?,
        "already has a different Git ref",
    )?;
    failure(
        f.run(&f.second, &["up", "api", "--subdir", "services"])?,
        "already uses subdirectory",
    )?;
    let status = success(f.run(&f.second, &["status", "api"])?)?;
    assert!(
        status.contains("Subdirectory: current") && status.contains(utf8(&checkout)?),
        "{status}"
    );

    let output = f
        .command(&f.second, &["exec", "api"])
        .args(["--", "/bin/sh", "-c", "printf '%s' \"$MODE\""])
        .output()?;
    assert_eq!(success(output)?, "nested");
    success(f.run(&f.second, &["ssh", "api"])?)?;
    success(f.run(&f.second, &["rebuild", "api"])?)?;

    fs::rename(&checkout, checkout.with_extension("held"))?;
    symlink(&f.project, &checkout)?;
    failure(f.run(&f.second, &args)?, "is a symbolic link")?;
    Ok(())
}

#[test]
fn named_git_target_pulls_into_the_home_checkout_from_another_cwd() -> Result<()> {
    let f = LocalGit::new()?;
    success(f.run(&f.first, &["up", "demo", "--repo", URL])?)?;
    let checkout = f.checkout()?;
    let output = f
        .command(&f.second, &["exec", "demo"])
        .args(["--", "/bin/sh", "-c", "printf '%s' \"$MODE\""])
        .output()?;
    assert_eq!(success(output)?, "hi there");

    fs::write(
        f.fixture.0.join("runtime/mounts"),
        json!([{
            "Type": "bind", "Source": checkout, "Destination": checkout, "RW": true
        }])
        .to_string(),
    )?;
    fixture_git(&f.project, &["checkout", "-q", "main"])?;
    fs::write(f.project.join("new file"), "upstream")?;
    fixture_git(&f.project, &["add", "."])?;
    fixture_git(
        &f.project,
        &["commit", "--no-gpg-sign", "-qm", "Publish update"],
    )?;
    fixture_git(&f.project, &["push", "-q", utf8(&f.origin)?, "main"])?;
    success(f.run(&f.second, &["pull", "demo"])?)?;
    assert_eq!(fs::read_to_string(checkout.join("new file"))?, "upstream");
    Ok(())
}

#[test]
fn up_adopts_the_checkout_ref_even_when_the_container_is_missing() -> Result<()> {
    for missing in [false, true] {
        let f = LocalGit::new()?;
        success(f.run(&f.first, &["up", "demo", "--repo", URL, "--ref", "topic"])?)?;
        let checkout = f.checkout()?;
        assert_eq!(
            fixture_git(&checkout, &["config", "sshpod.remoteRef"])?,
            "refs/heads/topic"
        );
        success(f.run(&f.first, &["down", "demo"])?)?;
        if missing {
            fs::remove_dir_all(
                f.fixture
                    .0
                    .join("runtime/containers")
                    .join(format!("{:064x}", 1)),
            )?;
        }
        fixture_git(&checkout, &["switch", "main"])?;
        fixture_git(&checkout, &["config", "sshpod.ref", "main"])?;
        fixture_git(
            &checkout,
            &["config", "sshpod.remoteRef", "refs/heads/main"],
        )?;
        fs::write(checkout.join("local-edits"), "preserved\n")?;
        let head = fixture_git(&checkout, &["rev-parse", "HEAD"])?;
        failure(
            f.run(&f.second, &["up", "demo"])?,
            "sshpod up demo --provider local --ref main",
        )?;
        let status: serde_json::Value = serde_json::from_str(&success(
            f.run(&f.second, &["status", "demo", "--output", "json"])?,
        )?)?;
        assert_eq!(status.get("git_ref"), Some(&json!("topic")));
        assert_eq!(status.get("git_checkout_ref"), Some(&json!("main")));
        success(f.run(&f.second, &["up", "demo", "--ref", "main"])?)?;
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, head);
        assert_eq!(
            fs::read_to_string(checkout.join("local-edits"))?,
            "preserved\n"
        );
        assert!(
            fs::read_to_string(f.fixture.0.join("sshpod/config.yaml"))?.contains("gitRef: main")
        );
    }
    Ok(())
}

#[test]
fn directory_target_uses_cwd_and_rejects_git_only_options() -> Result<()> {
    let f = LocalGit::new()?;
    failure(
        f.run(&f.project, &["up", "demo", "--ref", "topic"])?,
        "--ref requires a Git URL",
    )?;
    failure(
        f.run(&f.project, &["up", "demo", "--subdir", "current"])?,
        "--subdir requires a managed Git checkout",
    )?;
    success(f.run(&f.project, &["up", "demo"])?)?;
    let status = success(f.run(&f.second, &["status", "demo"])?)?;
    assert!(status.contains(utf8(&f.project)?), "{status}");
    failure(
        f.run(&f.second, &["pull", "demo"])?,
        "requires a workspace cloned from a Git URL",
    )?;
    let report = success(f.run(&f.second, &["delete", "demo", "--purge", "--force"])?)?;
    assert!(report.contains("checkout: kept (local source)"), "{report}");
    assert!(f.project.join(".devcontainer.json").is_file());
    assert!(!f.checkout_parent().exists());
    Ok(())
}

#[test]
fn rejects_invalid_sources_refs_and_home_before_cloning() -> Result<()> {
    let f = LocalGit::new()?;
    for (args, expected) in [
        (
            ["up", "file:///tmp/repo.git"].as_slice(),
            "requires a network Git URL",
        ),
        (
            &["up", "demo", "--repo", "file:///tmp/repo.git"],
            "requires a network Git URL",
        ),
        (
            &["up", "https://person:private@example.invalid/demo.git"],
            "must omit user information",
        ),
        (&["up", URL, "--ref", "bad..ref"], "invalid Git ref"),
    ] {
        failure(f.run(&f.first, args)?, expected)?;
    }
    let up = || f.command(&f.first, &["up", URL]);
    failure(up().env_remove("HOME").output()?, "require HOME to be set")?;
    failure(
        up().env("HOME", "first").output()?,
        "HOME must be an absolute directory",
    )?;
    failure(
        up().env("HOME", "/").output()?,
        "HOME must resolve to a directory below /",
    )?;
    failure(
        up().env("HOME", f.second.join(".devcontainer.json"))
            .output()?,
        "HOME must resolve to a directory",
    )?;
    failure(
        up().env("HOME", OsString::from_vec(vec![b'/', 255]))
            .output()?,
        "valid UTF-8",
    )?;
    fs::create_dir(f.home.join("other"))?;
    symlink(f.home.join("other"), f.home.join(".local"))?;
    failure(up().output()?, "is a symbolic link")?;
    assert!(!f.home.join("other/share").exists());
    Ok(())
}

#[cfg(target_os = "linux")]
mod purge {
    use super::{LocalGit, Result, URL, failure, fs, json, success, symlink};
    use crate::purge::linux::absent_podman;
    use std::process::{Command, Output};

    fn delete(f: &LocalGit, force: bool) -> Result<Output> {
        let mut command = Command::new("setsid");
        command.arg(env!("CARGO_BIN_EXE_sshpod"));
        let mut command = f.fixture.command_with("local", command);
        command
            .current_dir(&f.second)
            .env("HOME", f.fixture.0.join("home-link"))
            .args(["delete", "demo", "--provider", "local", "--purge"]);
        if force {
            command.arg("--force");
        }
        Ok(command.output()?)
    }

    #[test]
    fn purges_clean_checkouts_and_requires_force_for_dirty_work() -> Result<()> {
        for dirty in [false, true] {
            let f = LocalGit::new()?;
            success(f.run(&f.first, &["up", URL])?)?;
            let checkout = f.checkout()?;
            let receipts = f.fixture.0.join("sshpod/checkout-receipts.yaml");
            assert!(fs::read_to_string(receipts)?.contains("local:"));
            absent_podman(&f.fixture)?;
            if dirty {
                fs::write(checkout.join("unpublished"), "work")?;
                failure(delete(&f, false)?, "confirm interactively")?;
                assert!(checkout.join("unpublished").is_file());
            }
            let report = success(delete(&f, dirty)?)?;
            assert!(report.contains("checkout: removed"), "{report}");
            assert!(!checkout.exists());
            assert!(f.project.join(".git").is_dir());
        }
        Ok(())
    }

    #[test]
    fn keeps_a_checkout_used_by_a_directory_target_on_another_local_provider() -> Result<()> {
        let f = LocalGit::new()?;
        success(f.run(&f.first, &["up", URL])?)?;
        let checkout = f.checkout()?;
        let alias = f.second.join("alias");
        symlink(&checkout, &alias)?;
        let settings = f.fixture.0.join("sshpod/config.yaml");
        let config = fs::read_to_string(&settings)?
            .replacen("  remote:", "  other-local:\n    type: local\n  remote:", 1)
            .replacen(
                "workspaces:\n",
                &format!(
                    "workspaces:\n  shared:\n    targets:\n      other-local:\n        source: {}\n",
                    json!(alias)
                ),
                1,
            );
        fs::write(settings, config)?;
        absent_podman(&f.fixture)?;
        let report = success(delete(&f, true)?)?;
        assert!(
            report.contains("checkout: kept (another binding uses the checkout)"),
            "{report}"
        );
        assert!(checkout.join(".git").is_dir() && alias.is_dir());
        Ok(())
    }
}
