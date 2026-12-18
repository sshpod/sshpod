//! Verify how new SSH targets select and retain a Git ref.

use crate::Patch as _;
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

use anyhow::{Result, ensure};

use super::{Fixture, fixture_git};

pub(super) const URL: &str = "git@example.invalid:org/demo.git";
pub(super) const CLONE_SCRIPT: &str = concat!(
    include_str!("../../src/workspace/git_ssh_url.sh"),
    include_str!("../../src/workspace/source_clone.sh"),
);
const CLONE_KEY: &str = "0123abcd";
/// Every Git call in the clone script starts with these arguments.
const NO_HOOKS: &str = "[-c][core.hooksPath=/dev/null]";
const BOOTSTRAP_HINT: &str = "Git runs on the provider with that account's credentials. sshpod up --forward-agent does not forward the client agent for this step. Configure an SSH key for the Git host on the provider, or use HTTPS with a Git credential helper.";

#[test]
fn failed_provider_clone_explains_ssh_credentials_without_repeating_the_url() -> Result<()> {
    let f = git_fixture()?;
    // Supply Git's stderr without letting it contact any remote. Use the same
    // public-key line for HTTPS to exercise transport classification as well.
    super::script(
        &f.0.join("git"),
        r#"#!/bin/sh
if [ "$3" = clone ]; then
    printf '%s\n' "$CLONE_FAILURE" 'fatal: Could not read from remote repository.' >&2
    exit 128
fi
PATH=/usr/bin:/bin
export PATH
exec git "$@"
"#,
    )?;
    let ssh = "ssh://git@git.example.com/org/demo.git";
    let https = "https://git.example.com/org/demo.git";
    let public_key = "git@git.example.com: Permission denied (publickey).";
    for (url, rewrite, failure, forward, hint) in [
        (ssh, None, public_key, false, true),
        (ssh, None, public_key, true, true),
        (URL, None, public_key, false, true),
        (https, None, public_key, true, false),
        (https, Some(ssh), public_key, false, true),
        (ssh, Some(https), public_key, false, false),
        (
            ssh,
            None,
            "ssh: Could not resolve hostname git.example.com: Name or service not known",
            false,
            false,
        ),
        (ssh, None, "ERROR: Repository not found.", false, false),
    ] {
        let mut command = f.command("remote");
        command
            .args(["up", url, "--provider", "remote", "--name", "demo"])
            .env("CLONE_FAILURE", failure);
        if forward {
            command.arg("--forward-agent");
        }
        if let Some(rewrite) = rewrite {
            command
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", format!("url.{rewrite}.insteadOf"))
                .env("GIT_CONFIG_VALUE_0", url);
        }
        let output = command.output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{stderr}");
        let git_output = format!("{failure}\nfatal: Could not read from remote repository.\n");
        assert!(stderr.contains(&git_output), "{stderr}");
        assert_eq!(
            stderr.matches(BOOTSTRAP_HINT).count(),
            usize::from(hint),
            "{stderr}"
        );
        if hint {
            assert!(
                stderr.find(&git_output) < stderr.find(BOOTSTRAP_HINT),
                "{stderr}"
            );
        }
        assert!(!stderr.contains(url), "{stderr}");
        assert!(stderr.contains("exit status: 128"), "{stderr}");
    }
    Ok(())
}

#[test]
fn failed_provider_ref_fetch_explains_ssh_credentials() -> Result<()> {
    let f = git_fixture()?;
    super::script(
        &f.0.join("git"),
        r#"#!/bin/sh
case "$5" in
    fetch)
        printf '%s\n' 'git@git.example.com: Permission denied (publickey).' >&2
        exit 128 ;;
esac
PATH=/usr/bin:/bin
export PATH
if [ "$3" = clone ]; then
    git "$@" || exit
    for checkout; do :; done
    exec git -C "$checkout" remote set-url origin ssh://git@git.example.com/org/demo.git
fi
exec git "$@"
"#,
    )?;
    let output = up_at_ref(&f, Some("refs/pull/1/head"), None)?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(!output.status.success(), "{stderr}");
    assert_eq!(stderr.matches(BOOTSTRAP_HINT).count(), 1, "{stderr}");
    assert!(
        stderr
            .find("Permission denied (publickey).")
            .is_some_and(|git| { stderr.find(BOOTSTRAP_HINT).is_some_and(|hint| git < hint) }),
        "{stderr}"
    );
    assert!(
        !stderr.contains("ssh://git@git.example.com/org/demo.git"),
        "{stderr}"
    );
    Ok(())
}

pub(super) fn git_fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    let project = f.0.join("project");
    let config = project.join(".devcontainer.json");
    let valid_config = fs::read(&config)?;
    fs::remove_file(&config)?;
    fixture_git(&project, &["init", "-q", "-b", "main"])?;
    let commit = |message| {
        fixture_git(
            &project,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-qm",
                message,
            ],
        )
    };
    commit("Default branch has no configuration")?;
    fixture_git(&project, &["checkout", "-qb", "topic"])?;
    fs::write(&config, valid_config)?;
    fixture_git(&project, &["add", ".devcontainer.json"])?;
    commit("Add Dev Container on topic")?;
    fixture_git(&project, &["tag", "v1.0.0"])?;
    fixture_git(&project, &["checkout", "-q", "main"])?;

    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        contents.split("workspaces:").next().unwrap_or_default(),
    )?;
    Ok(f)
}

pub(super) fn up_at_ref(
    f: &Fixture,
    reference: Option<&str>,
    name: Option<&str>,
) -> Result<Output> {
    Ok(up_command(f, reference, name).output()?)
}

/// `sshpod up` of the fixture repository through its network URL.
pub(super) fn up_command(f: &Fixture, reference: Option<&str>, name: Option<&str>) -> Command {
    let mut command = f.command("remote");
    command
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("project").display()),
        )
        .env("GIT_CONFIG_VALUE_0", URL)
        .args(["up", URL, "--provider", "remote"]);
    if let Some(reference) = reference {
        command.args(["--ref", reference]);
    }
    if let Some(name) = name {
        command.args(["--name", name]);
    }
    command
}

/// Publish a commit that no branch or tag reaches, as a forge does for a
/// pull request, and return its ID.
fn publish_review_ref(project: &Path, reference: &str, message: &str) -> Result<String> {
    let tree = fixture_git(project, &["rev-parse", "topic^{tree}"])?;
    let commit = fixture_git(
        project,
        &["commit-tree", "-p", "topic", "-m", message, &tree],
    )?;
    fixture_git(project, &["update-ref", reference, &commit])?;
    Ok(commit)
}

/// A bare `file://` origin whose `refs/pull/1/head` is unreachable from its
/// branches and tags. Returns the URL and the pull request commit.
fn bare_origin_with_pull_ref(f: &Fixture) -> Result<(String, String)> {
    let work = f.0.join("work");
    fs::create_dir(&work)?;
    fixture_git(&f.0, &["init", "-q", "--bare", "-b", "main", "origin.git"])?;
    fixture_git(&work, &["init", "-q", "-b", "main"])?;
    fs::write(work.join("README"), "base\n")?;
    fixture_git(&work, &["add", "README"])?;
    fixture_git(&work, &["commit", "--no-gpg-sign", "-qm", "Base"])?;
    let url = format!("file://{}", f.0.join("origin.git").display());
    fixture_git(&work, &["push", "-q", &url, "main", "main:refs/tags/v1"])?;
    fixture_git(&work, &["checkout", "-qb", "proposal"])?;
    fs::write(work.join("README"), "proposal\n")?;
    fixture_git(&work, &["commit", "--no-gpg-sign", "-qam", "Proposal"])?;
    fixture_git(&work, &["push", "-q", &url, "proposal:refs/pull/1/head"])?;
    let pull = fixture_git(&work, &["rev-parse", "HEAD"])?;
    let reachable = fixture_git(
        &f.0.join("origin.git"),
        &[
            "for-each-ref",
            "--contains",
            &pull,
            "refs/heads",
            "refs/tags",
        ],
    )?;
    ensure!(reachable.is_empty(), "{reachable}");
    Ok((url, pull))
}

/// Run the production clone script as the provider would, without SSH, with
/// `global_config` as the provider's global Git configuration.
pub(super) fn run_clone_script(
    f: &Fixture,
    url: &str,
    reference: &str,
    global_config: &Path,
) -> Result<Output> {
    Ok(clone_script_command(f, url, reference, global_config)?.output()?)
}

/// The command that [`run_clone_script`] runs, for callers that change its
/// environment first.
pub(super) fn clone_script_command(
    f: &Fixture,
    url: &str,
    reference: &str,
    global_config: &Path,
) -> Result<Command> {
    let parent = f.0.join("checkouts");
    fs::create_dir_all(&parent)?;
    let mut command = Command::new("/bin/sh");
    command
        .current_dir(&parent)
        .env("HOME", &f.0)
        .env("XDG_CONFIG_HOME", &f.0)
        // Host LFS filters must not override the simulated provider's config.
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_config)
        .env("PATH", super::provider_fixture::path(f))
        .args(["-c", CLONE_SCRIPT, "sshpod-clone", CLONE_KEY, url])
        .arg(parent.join("checkout"))
        .arg(reference)
        .stdin(Stdio::null());
    Ok(command)
}

/// Shadow Git with a shim that records each call's arguments, bracketed, in
/// `$HOME/git-calls` before running the real Git.
fn record_git_calls(f: &Fixture) -> Result<()> {
    super::script(
        &f.0.join("git"),
        "#!/bin/sh\nfor arg in \"$@\"; do printf '[%s]' \"$arg\"; done >> \"$HOME/git-calls\"\necho >> \"$HOME/git-calls\"\nPATH=/usr/bin:/bin\nexport PATH\nexec git \"$@\"\n",
    )?;
    Ok(fs::write(f.0.join("git-calls"), "")?)
}

fn git_calls(f: &Fixture) -> Result<Vec<String>> {
    Ok(fs::read_to_string(f.0.join("git-calls"))?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Assert that a failed clone script left only its lock file behind.
pub(super) fn assert_only_the_clone_lock_remains(f: &Fixture, reference: &str) -> Result<()> {
    let mut entries = fs::read_dir(f.0.join("checkouts"))?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>>>()?;
    entries.sort();
    assert_eq!(
        entries,
        [format!(".sshpod-checkout-{CLONE_KEY}.lock")],
        "{reference:?}"
    );
    Ok(())
}

#[test]
fn clone_script_checks_out_a_pull_request_ref_detached() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    let (url, pull) = bare_origin_with_pull_ref(&f)?;
    let result = run_clone_script(&f, &url, "refs/pull/1/head", Path::new("/dev/null"))?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let checkout = f.0.join("checkouts/checkout");
    assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, pull);
    assert_eq!(fixture_git(&checkout, &["branch", "--show-current"])?, "");
    assert_eq!(fs::read_to_string(checkout.join("README"))?, "proposal\n");
    assert_eq!(fixture_git(&checkout, &["status", "--porcelain"])?, "");
    assert_eq!(
        fixture_git(&checkout, &["config", "--local", "--get", "sshpod.ref"])?,
        "refs/pull/1/head"
    );
    Ok(())
}

#[test]
fn clone_script_cleans_up_after_a_missing_or_non_commit_ref() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    let (url, _) = bare_origin_with_pull_ref(&f)?;
    let origin = f.0.join("origin.git");
    let tree = fixture_git(&origin, &["rev-parse", "main^{tree}"])?;
    fixture_git(&origin, &["update-ref", "refs/pull/2/head", &tree])?;
    for reference in ["refs/pull/2/head", "refs/pull/9/head"] {
        let result = run_clone_script(&f, &url, reference, Path::new("/dev/null"))?;
        assert!(!result.status.success(), "{reference}");
        assert_only_the_clone_lock_remains(&f, reference)?;
    }
    Ok(())
}

#[test]
fn clone_script_rejects_refspecs_and_traversal_before_fetching() -> Result<()> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    // The origin publishes refs/pull/1/head, so only the provider's own check
    // keeps a refspec from fetching into a local branch.
    let (url, _) = bare_origin_with_pull_ref(&f)?;
    for reference in [
        "refs/pull/1/head:refs/heads/main",
        "refs/pull/*/head",
        "refs/../x",
    ] {
        record_git_calls(&f)?;
        let result = run_clone_script(&f, &url, reference, Path::new("/dev/null"))?;
        assert!(!result.status.success(), "{reference}");
        assert_only_the_clone_lock_remains(&f, reference)?;
        assert_eq!(
            git_calls(&f)?,
            [format!("{NO_HOOKS}[check-ref-format][{reference}]")],
            "{reference}"
        );
    }
    Ok(())
}

#[test]
fn passes_a_ref_with_shell_syntax_to_git_fetch_as_one_argument() -> Result<()> {
    let reference = "refs/pull/a'b$c`d;e/head";
    let f = git_fixture()?;
    let commit = publish_review_ref(&f.0.join("project"), reference, "Review")?;
    record_git_calls(&f)?;
    let result = up_at_ref(&f, Some(reference), None)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let fetch = format!("[fetch][--no-tags][--][origin][{reference}]");
    let calls = git_calls(&f)?;
    assert!(
        calls
            .iter()
            .any(|call| call.starts_with(&format!("{NO_HOOKS}[-C][")) && call.ends_with(&fetch)),
        "{calls:?}"
    );
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, commit);
    assert_eq!(
        fixture_git(&checkout, &["config", "--local", "--get", "sshpod.ref"])?,
        reference
    );
    Ok(())
}

#[test]
fn a_failed_first_fetch_leaves_the_workspace_free_to_choose_another_ref() -> Result<()> {
    let f = git_fixture()?;
    let settings = f.0.join("sshpod/config.yaml");
    let unbound = fs::read_to_string(&settings)?;
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    assert!(
        !up_at_ref(&f, Some("refs/pull/9/head"), None)?
            .status
            .success()
    );
    assert!(!checkout.exists());
    assert_eq!(fs::read_to_string(&settings)?, unbound);
    let reference = "refs/pull/1/head";
    let commit = publish_review_ref(&f.0.join("project"), reference, "Review")?;
    let result = up_at_ref(&f, Some(reference), None)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, commit);
    assert_eq!(
        fixture_git(&checkout, &["config", "--local", "--get", "sshpod.ref"])?,
        reference
    );
    Ok(())
}

#[test]
fn checks_out_review_refs_through_the_cli() -> Result<()> {
    for reference in [
        "refs/pull/1/head",
        "refs/merge-requests/7/head",
        "refs/pull/+1/head",
    ] {
        let f = git_fixture()?;
        let checkout =
            f.0.join(".local/share/sshpod/workspaces")
                .join(super::DEMO_REMOTE_CHECKOUT);
        // A ref that is not published yet fails before any checkout or saved
        // binding exists, so any ref may follow; publishing it makes the
        // same request succeed.
        assert!(!up_at_ref(&f, Some(reference), None)?.status.success());
        assert!(!checkout.exists());
        let commit = publish_review_ref(&f.0.join("project"), reference, "Review")?;
        let result = up_at_ref(&f, Some(reference), None)?;
        ensure!(
            result.status.success(),
            "{reference}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, commit);
        assert_eq!(fixture_git(&checkout, &["branch", "--show-current"])?, "");
        assert_eq!(
            fixture_git(&checkout, &["config", "--local", "--get", "sshpod.ref"])?,
            reference
        );
    }
    Ok(())
}

#[test]
fn reopening_a_review_ref_keeps_the_checkout_after_upstream_moves() -> Result<()> {
    let reference = "refs/pull/1/head";
    let f = git_fixture()?;
    let project = f.0.join("project");
    let reviewed = publish_review_ref(&project, reference, "Review")?;
    let result = up_at_ref(&f, Some(reference), None)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    fs::write(checkout.join("work-in-progress"), "keep")?;
    fs::write(checkout.join("notes"), "committed\n")?;
    fixture_git(&checkout, &["add", "notes"])?;
    fixture_git(
        &checkout,
        &["commit", "--no-gpg-sign", "-qm", "Local review notes"],
    )?;
    let local = fixture_git(&checkout, &["rev-parse", "HEAD"])?;
    fs::write(checkout.join("notes"), "edited\n")?;
    let moved = publish_review_ref(&project, reference, "Force-pushed review")?;
    assert_ne!(moved, reviewed);
    for requested in [None, Some(reference)] {
        let mut command = f.command("remote");
        command.args(["up", "demo", "--provider", "remote"]);
        command.args(requested.map(|value| format!("--ref={value}")));
        let reopened = command.output()?;
        ensure!(
            reopened.status.success(),
            "{}",
            String::from_utf8_lossy(&reopened.stderr)
        );
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, local);
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD~"])?, reviewed);
        assert_eq!(fs::read_to_string(checkout.join("notes"))?, "edited\n");
        assert_eq!(
            fs::read_to_string(checkout.join("work-in-progress"))?,
            "keep"
        );
    }
    Ok(())
}

#[test]
fn rejects_invalid_refs_before_any_provider_command() -> Result<()> {
    let f = git_fixture()?;
    super::script(
        &f.0.join("ssh"),
        "#!/bin/sh\necho called >> \"$HOME/provider-calls\"\nexit 97\n",
    )?;
    for reference in [
        "refs/../x",
        "-bad",
        "a\u{1}b",
        "topic\nmain",
        "refs/pull/1/head:refs/heads/main",
        "refs/pull/*/head",
        "^refs/pull/1/head",
    ] {
        let output = f
            .command("remote")
            .args(["up", URL, "--provider", "remote"])
            .arg(format!("--ref={reference}"))
            .output()?;
        assert!(!output.status.success(), "{reference:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("invalid Git ref"),
            "{reference:?}: {stderr}"
        );
    }
    let settings = f.0.join("sshpod/config.yaml");
    let providers = fs::read_to_string(&settings)?;
    let target =
        format!("workspaces:\n  demo:\n    targets:\n      remote:\n        source: '{URL}'\n");
    for saved in [
        format!("{target}        gitRef: 'refs/../x'\n"),
        format!("{target}targetOptions:\n  demo:\n    remote:\n      gitRef: \"a\\x01b\"\n"),
        format!(
            "{target}targetOptions:\n  demo:\n    remote:\n      gitRef: 'refs/pull/1/head:refs/heads/main'\n"
        ),
    ] {
        fs::write(&settings, format!("{providers}{saved}"))?;
        // The configuration does not load, so even delete cannot remove the
        // target; the documented remedy is editing the file.
        for action in ["up", "delete"] {
            let output = f
                .command("remote")
                .args([action, "demo", "--provider", "remote"])
                .output()?;
            assert!(!output.status.success(), "{action}: {saved}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("invalid saved Git ref"),
                "{action}: {saved}: {stderr}"
            );
        }
    }
    assert!(!f.0.join("provider-calls").exists());
    Ok(())
}

#[test]
fn positional_git_url_selects_the_ref_before_reading_the_dev_container() -> Result<()> {
    let f = git_fixture()?;
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    for reference in ["../bad", "missing"] {
        let result = up_at_ref(&f, Some(reference), None)?;
        assert!(!result.status.success());
        assert!(!checkout.exists());
    }
    let result = up_at_ref(&f, Some("topic"), None)?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fixture_git(&checkout, &["branch", "--show-current"])?,
        "topic"
    );
    fs::write(checkout.join("work-in-progress"), "keep")?;
    let retry = f
        .command("remote")
        .args(["up", "demo", "--provider", "remote"])
        .output()?;
    ensure!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert!(!up_at_ref(&f, Some("main"), None)?.status.success());
    assert_eq!(
        fs::read_to_string(checkout.join("work-in-progress"))?,
        "keep"
    );
    Ok(())
}

#[test]
fn checks_out_tags_and_commit_ids_with_a_workspace_name_override() -> Result<()> {
    for select_tag in [true, false] {
        let f = git_fixture()?;
        let commit = fixture_git(&f.0.join("project"), &["rev-parse", "topic"])?;
        let reference = if select_tag { "v1.0.0" } else { &commit };
        let mock = f.0.join("custom podman");
        let fixture = fs::read_to_string(&mock)?.patch(
            r#""sshpod.workspace":"demo""#,
            r#""sshpod.workspace":"review""#,
        );
        super::script(&mock, &fixture)?;
        let result = up_at_ref(&f, Some(reference), Some("review"))?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let checkout =
            f.0.join(".local/share/sshpod/workspaces/review-remote.4285d77edf342e47a27a1841");
        assert_eq!(fixture_git(&checkout, &["rev-parse", "HEAD"])?, commit);
        assert_eq!(fixture_git(&checkout, &["branch", "--show-current"])?, "");
        assert!(
            !f.0.join(".local/share/sshpod/workspaces")
                .join(super::DEMO_REMOTE_CHECKOUT)
                .exists()
        );
    }
    Ok(())
}

#[test]
fn honors_git_branch_names_and_qualified_refs() -> Result<()> {
    for reference in ["feature/café", "refs/heads/topic"] {
        let f = git_fixture()?;
        fixture_git(&f.0.join("project"), &["branch", "feature/café", "topic"])?;
        let result = up_at_ref(&f, Some(reference), None)?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let checkout =
            f.0.join(".local/share/sshpod/workspaces")
                .join(super::DEMO_REMOTE_CHECKOUT);
        assert_eq!(
            fixture_git(&checkout, &["branch", "--show-current"])?,
            reference.trim_start_matches("refs/heads/")
        );
    }
    Ok(())
}

#[test]
fn refuses_to_reuse_a_ref_checkout_without_the_original_ref() -> Result<()> {
    let f = git_fixture()?;
    assert!(!up_at_ref(&f, Some("main"), None)?.status.success());
    let output = up_at_ref(&f, None, None)?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("repeat the original --ref"));
    Ok(())
}

#[test]
fn cleans_failed_or_abandoned_checkout_staging() -> Result<()> {
    let f = git_fixture()?;
    let path = f.0.join(".local/share/sshpod/workspaces");
    let result = up_at_ref(&f, Some("0000000000000000000000000000000000000000"), None)?;
    assert!(!result.status.success());
    assert!(!path.join(super::DEMO_REMOTE_CHECKOUT).exists());
    let mut files = fs::read_dir(&path)?;
    let lock = files
        .next()
        .transpose()?
        .ok_or_else(|| anyhow::anyhow!("clone lock missing"))?
        .file_name();
    assert!(files.next().is_none());
    let abandoned = path.join(lock).with_extension("stage.abandoned");
    fs::create_dir(&abandoned)?;
    super::script(&f.0.join("mv"), "#!/bin/sh\nexit 97\n")?;
    assert!(!up_at_ref(&f, Some("topic"), None)?.status.success());
    assert!(!abandoned.exists());
    assert_eq!(fs::read_dir(path)?.count(), 1);
    Ok(())
}

#[test]
fn starts_the_same_workspace_on_local_and_ssh_providers() -> Result<()> {
    let f = git_fixture()?;
    let project = f.0.join("project");
    fixture_git(&project, &["checkout", "-q", "topic"])?;
    fixture_git(&project, &["remote", "add", "origin", URL])?;
    let podman = include_str!("../fixtures/podman-lifecycle.sh").patch(
        "cd \"$HOME\"",
        "mkdir -p \"$HOME/$TARGET-runtime\"\ncd \"$HOME/$TARGET-runtime\"",
    );
    super::script(&f.0.join("custom podman"), &podman)?;
    let run = |target, args: &[&str]| {
        f.command(target)
            .current_dir(&project)
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", project.display()),
            )
            .env("GIT_CONFIG_VALUE_0", URL)
            .args(args)
            .output()
    };
    let success = |output: Output| -> Result<String> {
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };

    assert!(
        success(run("local", &["up", "demo", "--provider", "local"])?)?
            .contains("created and started on provider \"local\"")
    );
    assert!(success(run("local", &["up", "demo"])?)?.contains("reused on provider \"local\""));

    assert!(
        success(run(
            "remote",
            &["up", "demo", "--provider", "remote", "--ref", "topic"]
        )?)?
        .contains("created and started on provider \"remote\"")
    );
    let checkout =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    assert_eq!(
        fixture_git(&checkout, &["branch", "--show-current"])?,
        "topic"
    );
    assert!(checkout.join(".devcontainer.json").is_file());

    let ambiguous = run("local", &["up", "demo"])?;
    assert!(!ambiguous.status.success());
    assert!(String::from_utf8(ambiguous.stderr)?.contains("multiple providers; use --provider"));

    let config = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&config)?;
    fs::write(
        &config,
        contents.replacen("---\n", "---\ndefaultProvider: remote\n", 1),
    )?;
    assert!(success(run("remote", &["up", "demo"])?)?.contains("reused on provider \"remote\""));
    assert!(
        success(run("local", &["status", "demo", "--provider", "local"])?)?
            .contains("State: running")
    );
    assert!(
        success(run("remote", &["status", "demo", "--provider", "remote"])?)?
            .contains("State: running")
    );
    Ok(())
}
