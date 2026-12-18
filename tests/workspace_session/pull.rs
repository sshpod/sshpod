//! Exercise the pull command against real Git repositories and a Podman shim.

use std::{fs, path::PathBuf, process::Output};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use super::{Fixture, fixture_git, script};

#[path = "pull/policy.rs"]
mod policy;

const URL: &str = "git@example.invalid:org/demo.git";

struct PullFixture {
    fixture: Fixture,
    upstream: PathBuf,
    checkout: PathBuf,
}

impl PullFixture {
    fn new() -> Result<Self> {
        let fixture = Fixture::new()?;
        fixture.configure_linux_ssh()?;
        let upstream = fixture.0.join("project").canonicalize()?;
        fs::write(upstream.join(".gitignore"), "cache\n")?;
        fixture_git(&upstream, &["init", "-qb", "main"])?;
        fixture_git(&upstream, &["add", "."])?;
        fixture_git(&upstream, &["commit", "--no-gpg-sign", "-qm", "Initial"])?;

        let checkout = fixture.0.join(".local/share/sshpod/workspaces/demo-remote");
        fs::create_dir_all(checkout.parent().context("checkout parent")?)?;
        fixture_git(
            &upstream,
            &[
                "clone",
                "-q",
                ".",
                checkout.to_str().context("checkout path")?,
            ],
        )?;
        let checkout = checkout.canonicalize()?;
        fixture_git(&checkout, &["remote", "set-url", "origin", URL])?;
        fixture_git(
            &checkout,
            &[
                "config",
                &format!("url.{}.insteadOf", upstream.display()),
                URL,
            ],
        )?;
        let settings = fixture.0.join("sshpod/config.yaml");
        let original = fs::read_to_string(&settings)?;
        let (providers, _) = original
            .split_once("workspaces:")
            .context("missing workspace fixture")?;
        fs::write(
            &settings,
            format!(
                "{providers}workspaces:\n  demo:\n    targets:\n      remote:\n        source: '{URL}'\n        devcontainer: .devcontainer.json\n"
            ),
        )?;

        let podman = fixture.0.join("custom podman");
        let content = fs::read_to_string(&podman)?;
        let prefix = content
            .lines()
            .take_while(|line| *line != "'exec -i')")
            .collect::<Vec<_>>()
            .join("\n");
        script(
            &podman,
            &format!(r#"{prefix}
'exec --workdir')
 [ "$3" = "$CHECKOUT" ] && [ "$4" = --user ] && [ "$5" = developer ] && [ "$6" = --env-file ] && [ "$(cat "$7")" = 'MODE=hi there' ] && [ "$8" = "$CID" ] || exit 93
 cd "$3" || exit 94
 shift 8
 exec "$@";;
*) exit 99;;
esac
"#).replace("'container inspect') [", r#"'container inspect')
 if [ "$4" = '{{json .Mounts}}' ]; then cat "$HOME/mounts"; exit; fi
 ["#),
        )?;

        let result = Self {
            fixture,
            upstream,
            checkout,
        };
        result.mount("bind", true)?;
        Ok(result)
    }

    fn mount(&self, kind: &str, writable: bool) -> Result<()> {
        fs::write(
            self.fixture.0.join("mounts"),
            json!([{
                "Type": kind,
                "Source": self.checkout,
                "Destination": self.checkout,
                "RW": writable
            }])
            .to_string(),
        )?;
        Ok(())
    }

    fn update_upstream(&self, file: &str) -> Result<String> {
        fs::write(self.upstream.join(file), "upstream\n")?;
        fixture_git(&self.upstream, &["add", "--force", "--", file])?;
        fixture_git(
            &self.upstream,
            &["commit", "--no-gpg-sign", "-qm", "Update"],
        )?;
        fixture_git(&self.upstream, &["rev-parse", "HEAD"])
    }

    fn pull(&self) -> Result<Output> {
        Ok(self
            .fixture
            .command("remote")
            .env("CHECKOUT", &self.checkout)
            .args(["pull", "demo", "--provider", "remote"])
            .output()?)
    }

    fn rejects(&self, message: &str) -> Result<()> {
        let output = self.pull()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
        assert!(!stderr.contains(URL), "{stderr}");
        Ok(())
    }

    fn head(&self) -> Result<String> {
        fixture_git(&self.checkout, &["rev-parse", "HEAD"])
    }
}

#[test]
fn updates_the_verified_checkout_as_the_workspace_user() -> Result<()> {
    let f = PullFixture::new()?;
    let next = f.update_upstream("new file")?;
    fs::write(f.checkout.join("cache"), "keep ignored content")?;
    let updated = f.pull()?;
    ensure!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    assert_eq!(f.head()?, next);
    assert_eq!(
        fs::read_to_string(f.checkout.join("new file"))?,
        "upstream\n"
    );
    assert_eq!(
        fs::read_to_string(f.checkout.join("cache"))?,
        "keep ignored content"
    );
    assert!(f.pull()?.status.success());
    assert_eq!(
        fixture_git(&f.checkout, &["for-each-ref", "refs/sshpod"])?,
        ""
    );
    Ok(())
}

#[test]
fn status_reports_a_deleted_ref_and_pull_can_record_the_checked_out_branch() -> Result<()> {
    let f = PullFixture::new()?;
    let settings = f.fixture.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&settings)?;
    fs::write(&settings, format!("{saved}        gitRef: topic\n"))?;
    fixture_git(&f.checkout, &["config", "--local", "sshpod.ref", "topic"])?;
    fixture_git(&f.checkout, &["branch", "topic"])?;
    fixture_git(&f.upstream, &["branch", "topic"])?;
    fixture_git(&f.upstream, &["tag", "topic"])?;
    fixture_git(&f.upstream, &["branch", "-D", "topic"])?;
    let status = || -> Result<serde_json::Value> {
        let report = f
            .fixture
            .command("remote")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", f.upstream.display()),
            )
            .env("GIT_CONFIG_VALUE_0", URL)
            .args(["status", "demo", "--provider", "remote", "--output", "json"])
            .output()?;
        ensure!(
            report.status.success(),
            "{}",
            String::from_utf8_lossy(&report.stderr)
        );
        Ok(serde_json::from_slice(&report.stdout)?)
    };
    let stale = status()?;
    assert_eq!(stale.get("git_ref"), Some(&json!("topic")));
    assert_eq!(stale.get("git_branch"), Some(&json!("main")));
    assert_eq!(stale.get("git_remote_ref"), Some(&json!("missing")));
    assert_eq!(
        stale
            .get("git_warnings")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    fixture_git(&f.checkout, &["branch", "-D", "topic"])?;
    fixture_git(
        &f.checkout,
        &["config", "--local", "sshpod.remoteRef", "refs/heads/topic"],
    )?;
    let typed = status()?;
    assert_eq!(typed.get("git_remote_ref"), Some(&json!("missing")));
    fixture_git(&f.checkout, &["switch", "--detach"])?;
    let detached = status()?;
    assert_eq!(detached.get("git_branch"), Some(&json!("detached HEAD")));
    assert_eq!(
        detached
            .get("git_warnings")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    fixture_git(&f.checkout, &["switch", "main"])?;
    let pull = |branch| {
        f.fixture
            .command("remote")
            .env("CHECKOUT", &f.checkout)
            .args(["pull", "demo", "--provider", "remote", "--ref", branch])
            .output()
    };
    assert!(!pull("topic")?.status.success());
    assert_eq!(
        fixture_git(&f.checkout, &["config", "--get", "sshpod.ref"])?,
        "topic"
    );
    let next = f.update_upstream("new file")?;
    let updated = pull("main")?;
    ensure!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    assert_eq!(f.head()?, next);
    assert_eq!(
        fixture_git(&f.checkout, &["config", "--get", "sshpod.ref"])?,
        "main"
    );
    assert_eq!(
        fixture_git(&f.checkout, &["config", "--get", "sshpod.remoteRef"])?,
        "refs/heads/main"
    );
    assert!(fs::read_to_string(&settings)?.contains("gitRef: main"));
    let current = status()?;
    assert_eq!(current.get("git_ref"), Some(&json!("main")));
    assert_eq!(current.get("git_remote_ref"), Some(&json!("present")));
    assert_eq!(current.get("git_warnings"), Some(&json!([])));
    Ok(())
}

#[test]
fn pull_treats_index_flags_as_ascii_under_shell_locale_collation() -> Result<()> {
    let f = PullFixture::new()?;
    // Bash 3 on macOS uses locale ranges. Newer Bash defaults to ASCII
    // ranges, so disable that option when available to exercise the same bug.
    let script = format!(
        "shopt -u globasciiranges 2>/dev/null || :\n{}",
        include_str!("../../src/workspace/pull.sh")
    );
    for flag in [None, Some("--assume-unchanged"), Some("--skip-worktree")] {
        fixture_git(
            &f.checkout,
            &[
                "update-index",
                "--no-assume-unchanged",
                "--no-skip-worktree",
                ".gitignore",
            ],
        )?;
        if let Some(flag) = flag {
            fixture_git(&f.checkout, &["update-index", flag, ".gitignore"])?;
        }
        let output = std::process::Command::new("bash")
            .env("LC_ALL", "en_US.UTF-8")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&f.checkout)
            .args(["-c", &script, "sshpod-pull"])
            .arg(&f.checkout)
            .arg(URL)
            .output()?;
        assert_eq!(
            output.status.success(),
            flag.is_none(),
            "{flag:?}: {output:?}"
        );
        if flag.is_some() {
            assert!(String::from_utf8(output.stderr)?.contains("checkout is dirty"));
        }
    }
    Ok(())
}

#[test]
fn refuses_dirty_detached_and_divergent_checkouts() -> Result<()> {
    let f = PullFixture::new()?;
    let head = f.head()?;
    fs::write(f.checkout.join("local notes"), "keep")?;
    f.rejects("checkout is dirty")?;
    assert_eq!(f.head()?, head);
    fs::remove_file(f.checkout.join("local notes"))?;
    fs::write(f.checkout.join(".gitignore"), "local edit\n")?;
    fixture_git(&f.checkout, &["add", ".gitignore"])?;
    f.rejects("checkout is dirty")?;
    assert_eq!(f.head()?, head);
    fixture_git(
        &f.checkout,
        &["restore", "--staged", "--worktree", ".gitignore"],
    )?;
    fixture_git(&f.checkout, &["switch", "--detach"])?;
    f.rejects("checkout is detached")?;
    fixture_git(&f.checkout, &["switch", "main"])?;
    fixture_git(
        &f.checkout,
        &["commit", "--no-gpg-sign", "--allow-empty", "-qm", "Local"],
    )?;
    let local = f.head()?;
    assert!(f.pull()?.status.success());
    assert_eq!(f.head()?, local);
    f.update_upstream("upstream only")?;
    f.rejects("diverged from its upstream")?;
    assert_eq!(f.head()?, local);
    assert!(!f.checkout.join("upstream only").exists());
    Ok(())
}

#[test]
fn protects_ignored_files_and_refuses_unverified_checkouts() -> Result<()> {
    let f = PullFixture::new()?;
    let head = f.head()?;
    f.update_upstream("cache")?;
    fs::write(f.checkout.join("cache"), "local data")?;
    f.rejects("cache")?;
    assert_eq!(fs::read_to_string(f.checkout.join("cache"))?, "local data");
    assert_eq!(f.head()?, head);

    f.mount("volume", true)?;
    f.rejects("no writable bind mount")?;
    f.mount("bind", false)?;
    f.rejects("no writable bind mount")?;
    f.mount("bind", true)?;
    fixture_git(&f.checkout, &["config", "--add", "remote.origin.url", ""])?;
    f.rejects("origin does not match")?;
    fixture_git(
        &f.checkout,
        &["config", "--replace-all", "remote.origin.url", URL],
    )?;
    fixture_git(
        &f.checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "git@example.invalid:other/private.git",
        ],
    )?;
    f.rejects("origin does not match")?;
    assert_eq!(f.head()?, head);
    Ok(())
}

#[test]
fn refuses_changes_made_during_fetch() -> Result<()> {
    let f = PullFixture::new()?;
    let head = f.head()?;
    f.update_upstream("upstream only")?;
    let helper = f.fixture.0.join("upload-pack");
    script(
        &helper,
        "#!/bin/sh\nprintf 'keep me' > \"$CHECKOUT/new local work\"\nexec git-upload-pack \"$@\"\n",
    )?;
    fixture_git(
        &f.checkout,
        &[
            "config",
            "remote.origin.uploadpack",
            helper.to_str().context("helper path")?,
        ],
    )?;
    f.rejects("checkout changed during fetch")?;
    assert_eq!(f.head()?, head);
    assert_eq!(
        fs::read_to_string(f.checkout.join("new local work"))?,
        "keep me"
    );
    assert!(!f.checkout.join("upstream only").exists());
    Ok(())
}
