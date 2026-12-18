//! Purge regressions through the CLI: provider prerequisites, receipts,
//! repository layouts, provider scoping, reuse and refusal.

use crate::Patch as _;
use std::{
    fmt::Write,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{
    linux::{absent_podman, checkout, delete, delete_command, on_terminal, receipts, setup, token},
    success,
};
use crate::{DEMO_REMOTE_CHECKOUT, Fixture, fixture_git, provider_fixture, script, source};

/// A provider whose workspace container exists. Every runtime call is logged.
fn existing_podman(f: &Fixture) -> Result<()> {
    script(
        &f.0.join("custom podman"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/podman-calls"
case "$1 $2" in
'container inspect')
    [ ! -f "$HOME/removed" ] || exit 125
    printf '[{"Id":"%s","State":{"Status":"running"},"Config":{"Labels":{"sshpod.managed":"true","sshpod.workspace":"demo","sshpod.provider":"remote"}}}]' "$CID";;
'container exists') [ ! -f "$HOME/removed" ];;
'ps --all')
    if [ ! -f "$HOME/removed" ]; then echo "$CID"; fi
    if [ -f "$HOME/duplicate-id" ]; then echo "$CID"; fi;;
'volume inspect') echo '[]';;
'rm --force') [ "$3" = -- ] && [ "$4" = "$CID" ] && touch "$HOME/removed";;
*) exit 99;;
esac
"#,
    )
}

fn removal_commands(f: &Fixture) -> Result<Vec<String>> {
    Ok(fs::read_to_string(f.0.join("podman-calls"))?
        .lines()
        .filter(|call| call.starts_with("rm ") || call.starts_with("stop "))
        .map(str::to_owned)
        .collect())
}

/// Log the client's SSH argument vector and everything sent on stdin.
fn record_transport(f: &Fixture) -> Result<()> {
    let ssh = f.0.join("ssh");
    let logged = fs::read_to_string(&ssh)?
        .replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/ssh-argv\"\n",
            1,
        )
        .patch(
            "exec /bin/sh -c \"$6\"",
            "tee -a \"$HOME/ssh-stdin\" | /bin/sh -c \"$6\"",
        );
    ensure!(logged.contains("ssh-stdin"), "fixture SSH layout changed");
    script(&ssh, &logged)
}

/// Add a binding of workspace `other` to `provider`, creating an SSH
/// provider for `host` when one is given.
fn add_binding(f: &Fixture, provider: &str, host: Option<&str>, source: &str) -> Result<()> {
    fn child<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Map<String, Value>> {
        map.entry(key)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("expected a mapping")
    }
    let settings = f.0.join("sshpod/config.yaml");
    let mut config: Map<String, Value> = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    if let Some(host) = host {
        child(&mut config, "providers")?
            .insert(provider.to_owned(), json!({"type": "ssh", "host": host}));
    }
    child(
        child(child(&mut config, "workspaces")?, "other")?,
        "targets",
    )?
    .insert(provider.to_owned(), json!({"source": source}));
    fs::write(&settings, serde_saphyr::to_string(&config)?)?;
    Ok(())
}

fn checkout_path(f: &Fixture) -> Result<String> {
    Ok(checkout(f)
        .to_str()
        .context("non-UTF-8 checkout path")?
        .to_owned())
}

#[test]
fn staged_gitlink_deletion_cannot_hide_untracked_work() -> Result<()> {
    // Initial clone rejects incomplete submodule metadata. Advance the
    // established checkout to a later publication without .gitmodules.
    let f = setup()?;
    let project = f.0.join("project");
    fixture_git(&project, &["checkout", "-q", "topic"])?;
    let head = fixture_git(&project, &["rev-parse", "HEAD"])?;
    fixture_git(
        &project,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &head,
            "sub",
        ],
    )?;
    fixture_git(
        &project,
        &["commit", "--no-gpg-sign", "-qm", "Publish gitlink"],
    )?;
    let path = checkout(&f);
    fixture_git(
        &path,
        &[
            "fetch",
            project.to_str().context("project path")?,
            "topic:refs/remotes/origin/topic",
        ],
    )?;
    fixture_git(&path, &["merge", "--ff-only", "origin/topic"])?;
    fixture_git(&path, &["rm", "--cached", "sub"])?;
    fs::create_dir_all(path.join("sub"))?;
    let sentinel = path.join("sub/work");
    fs::write(&sentinel, "unsaved")?;
    let refused = delete(&f, false)?;
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        !refused.status.success() && error.contains("confirm interactively"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(sentinel)?, "unsaved");
    Ok(())
}

#[test]
fn a_managed_subdir_needs_consent_for_work_outside_it() -> Result<()> {
    let f = source::git_fixture()?;
    let project = f.0.join("project");
    fixture_git(&project, &["checkout", "-q", "topic"])?;
    fs::create_dir(project.join("app"))?;
    fixture_git(&project, &["mv", ".devcontainer.json", "app/"])?;
    fixture_git(
        &project,
        &["commit", "--no-gpg-sign", "-qm", "Move into app"],
    )?;
    fs::create_dir(f.0.join("runtime"))?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    success(
        source::up_command(&f, Some("topic"), None)
            .env("RUNTIME_HOME", f.0.join("runtime"))
            .args(["--subdir", "app"])
            .output()?,
    )?;
    absent_podman(&f)?;
    let root = checkout(&f);
    assert!(root.join("app/.devcontainer.json").is_file());
    fs::write(root.join("work"), "unsaved")?;
    let refused = delete(&f, false)?;
    let error = String::from_utf8(refused.stderr)?;
    assert!(
        !refused.status.success() && error.contains("confirm interactively"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(root.join("work"))?, "unsaved");
    assert!(success(on_terminal(&f, "yes")?)?.contains("checkout: removed"));
    assert!(!root.exists());
    Ok(())
}

#[test]
fn an_explicit_remote_source_keeps_even_a_receipted_managed_path() -> Result<()> {
    let f = setup()?;
    let settings = f.0.join("sshpod/config.yaml");
    let mut config: Value = serde_saphyr::from_str(&fs::read_to_string(&settings)?)?;
    *config
        .pointer_mut("/workspaces/demo/targets/remote")
        .context("missing target")? = json!({"source": checkout_path(&f)?});
    fs::write(settings, serde_saphyr::to_string(&config)?)?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (explicit provider path)"),
        "{report}"
    );
    assert!(checkout(&f).join(".git").is_dir());
    Ok(())
}

#[test]
fn post_clone_configuration_keeps_receipts_private() -> Result<()> {
    let f = setup()?;
    // The previous release reads the configuration with strict bindings.
    let saved = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    for field in ["checkoutToken", "purgePending", &token(&f)?] {
        assert!(!saved.contains(field), "{field}: {saved}");
    }
    assert_eq!(
        fs::metadata(receipts(&f))?.permissions().mode() & 0o777,
        0o600
    );
    Ok(())
}

#[test]
fn missing_provider_tools_fail_before_any_teardown() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    let receipt = fs::read(receipts(&f))?;
    for program in ["python3", "timeout"] {
        let path = provider_fixture::path_without(&f, program)?;
        let output = delete_command(&f, true).env("PATH", path).output()?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{program}");
        assert!(
            stderr.contains(program)
                && stderr.contains("retry sshpod delete demo --provider remote --purge"),
            "{stderr}"
        );
    }
    assert_eq!(removal_commands(&f)?, Vec::<String>::new());
    assert!(checkout(&f).join(".git").is_dir());
    assert_eq!(fs::read(receipts(&f))?, receipt);
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("container: removed") && report.contains("checkout: removed"),
        "{report}"
    );
    Ok(())
}

#[test]
fn a_pending_purge_finishes_with_the_checkout_kept_after_independent_reuse() -> Result<()> {
    let f = setup()?;
    let settings = f.0.join("sshpod/config.yaml");
    let owner = fs::read_to_string(&settings)?;
    let receipt = fs::read(receipts(&f))?;
    // A second client without the receipt reuses the checkout.
    fs::remove_file(receipts(&f))?;
    let _reused = f.command("remote").args(["up", "demo"]).output()?;
    // The owner was interrupted right after journaling its purge.
    let pending = owner.replacen(
        "      remote:\n",
        "      remote:\n        purgePending: true\n",
        1,
    );
    ensure!(pending != owner, "fixture binding layout changed");
    fs::write(&settings, pending)?;
    fs::write(receipts(&f), receipt)?;
    let report = success(delete(&f, false)?)?;
    assert!(
        report.contains("checkout: kept (another binding uses the checkout)"),
        "{report}"
    );
    assert!(report.contains("binding: removed"));
    assert!(checkout(&f).join(".git").is_dir());
    Ok(())
}

#[test]
fn forced_purge_keeps_a_nested_repository_with_an_external_worktree() -> Result<()> {
    let f = setup()?;
    let nested = checkout(&f).join("tools");
    let nested_path = nested.to_str().context("nested path")?;
    fixture_git(&f.0, &["init", "-q", "-b", "main", nested_path])?;
    fixture_git(
        &nested,
        &["commit", "--allow-empty", "--no-gpg-sign", "-qm", "Nested"],
    )?;
    let external = f.0.join("external");
    let external_path = external.to_str().context("external path")?;
    fixture_git(&nested, &["worktree", "add", "-q", external_path])?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (nested, bare or separated Git repository)"),
        "{report}"
    );
    fixture_git(&external, &["status", "--porcelain"])?;
    Ok(())
}

#[test]
fn unavailable_or_malformed_checkout_identity_stops_before_teardown() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    let config = f.0.join("sshpod/config.yaml");
    let binding = fs::read(&config)?;
    let receipt = fs::read(receipts(&f))?;
    for identity in [
        "1 2\n-\n",
        "",
        "1 2\n2026-invalid\n",
        "1 2\n2026-99-99 99:99:99 +0000\n",
        "bad inode\n2026-01-01 00:00:00.000000000 +0000\n",
    ] {
        script(
            &f.0.join("stat"),
            &format!("#!/bin/sh\nprintf '%s' '{identity}'\n"),
        )?;
        let output = delete(&f, true)?;
        let error = String::from_utf8(output.stderr)?;
        assert!(
            !output.status.success()
                && error.contains("stat could not report the checkout's identity"),
            "{identity:?}: {error}"
        );
        assert_eq!(removal_commands(&f)?, Vec::<String>::new());
        assert_eq!(fs::read(&config)?, binding);
        assert_eq!(fs::read(receipts(&f))?, receipt);
        assert!(checkout(&f).join(".git").is_dir());
    }
    Ok(())
}

#[test]
fn malformed_inventory_stops_before_teardown_even_with_force() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    fs::write(f.0.join("duplicate-id"), "")?;
    let config = f.0.join("sshpod/config.yaml");
    let binding = fs::read(&config)?;
    let receipt = fs::read(receipts(&f))?;
    let output = delete(&f, true)?;
    let error = String::from_utf8(output.stderr)?;
    assert!(
        !output.status.success() && error.contains("unexpected container data"),
        "{error}"
    );
    assert_eq!(removal_commands(&f)?, Vec::<String>::new());
    assert!(checkout(&f).join(".git").is_dir());
    assert_eq!(fs::read(config)?, binding);
    assert_eq!(fs::read(receipts(&f))?, receipt);
    Ok(())
}

#[test]
fn unverified_checkouts_fail_before_any_teardown() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    let settings = f.0.join("sshpod/config.yaml");
    let saved = fs::read_to_string(&settings)?;
    let receipt = fs::read(receipts(&f))?;
    // A symlink at the checkout path cannot be verified at all.
    let path = checkout(&f);
    let moved = f.0.join("moved");
    fs::rename(&path, &moved)?;
    std::os::unix::fs::symlink(&moved, &path)?;
    let output = delete(&f, true)?;
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        !output.status.success()
            && stderr.contains("retry sshpod delete demo --provider remote --purge"),
        "{stderr}"
    );
    assert_eq!(removal_commands(&f)?, Vec::<String>::new());
    assert_eq!(fs::read_to_string(&settings)?, saved);
    assert_eq!(fs::read(receipts(&f))?, receipt);
    fs::remove_file(&path)?;
    fs::rename(&moved, &path)?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("container: removed") && report.contains("checkout: removed"),
        "{report}"
    );
    Ok(())
}

#[test]
fn a_repository_in_git_hooks_keeps_the_checkout_without_prompting() -> Result<()> {
    let f = setup()?;
    let tool = checkout(&f).join(".git/hooks/tool");
    fixture_git(
        &f.0,
        &[
            "init",
            "-q",
            "-b",
            "main",
            tool.to_str().context("tool path")?,
        ],
    )?;
    fixture_git(
        &tool,
        &[
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "Unpublished",
        ],
    )?;
    let report = success(delete(&f, false)?)?;
    assert!(
        report.contains("checkout: kept (nested, bare or separated Git repository)"),
        "{report}"
    );
    fixture_git(&tool, &["log", "-1", "--format=%s"])?;
    Ok(())
}

#[test]
fn forced_purge_reports_special_files_and_still_removes_the_container() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    let fifo = checkout(&f).join("fifo");
    success(Command::new("mkfifo").arg(&fifo).output()?)?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (special file in checkout)")
            && report.contains("container: removed")
            && report.contains("binding: removed"),
        "{report}"
    );
    assert!(fifo.exists());
    Ok(())
}

#[test]
fn only_bindings_on_the_same_destination_are_compared_or_sent() -> Result<()> {
    // Another host and the local provider may spell the same path.
    let f = setup()?;
    let spelled = checkout_path(&f)?;
    add_binding(&f, "elsewhere", Some("other-alias"), &spelled)?;
    add_binding(&f, "local", None, &spelled)?;
    record_transport(&f)?;
    let report = success(delete(&f, false)?)?;
    assert!(report.contains("checkout: removed"), "{report}");
    for log in ["ssh-argv", "ssh-stdin"] {
        assert!(
            !fs::read_to_string(f.0.join(log))?.contains(&spelled),
            "{log}"
        );
    }
    // Another provider name for the same host shares its filesystem.
    let f = setup()?;
    add_binding(&f, "alias", Some("my-alias"), &checkout_path(&f)?)?;
    let report = success(delete(&f, false)?)?;
    assert!(
        report.contains("checkout: kept (another binding uses the checkout)"),
        "{report}"
    );
    Ok(())
}

#[test]
fn receipts_never_appear_in_process_arguments() -> Result<()> {
    let f = source::git_fixture()?;
    record_transport(&f)?;
    script(
        &f.0.join("ln"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/ln-argv\"\nexec /bin/ln \"$@\"\n",
    )?;
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    // The owner reuses its own checkout, presenting the receipt.
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    let token = token(&f)?;
    absent_podman(&f)?;
    assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
    let argv = fs::read_to_string(f.0.join("ssh-argv"))?;
    assert!(argv.contains("sshpod-checkout-reuse") && argv.contains("sshpod-checkout-purge"));
    assert!(!argv.contains(&token));
    let links = fs::read_to_string(f.0.join("ln-argv"))?;
    assert!(!links.is_empty() && !links.contains(&token));
    assert!(fs::read_to_string(f.0.join("ssh-stdin"))?.contains(&token));
    Ok(())
}

#[test]
fn a_rejected_second_client_leaves_the_owner_able_to_purge() -> Result<()> {
    let f = setup()?;
    let settings = f.0.join("sshpod/config.yaml");
    let owner = fs::read_to_string(&settings)?;
    let receipt = fs::read(receipts(&f))?;
    fs::remove_file(receipts(&f))?;
    fs::write(
        &settings,
        owner.patch(source::URL, "git@example.invalid:org/other.git"),
    )?;
    let rejected = f.command("remote").args(["up", "demo"]).output()?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8(rejected.stderr)?.contains("different Git origin"));
    fs::write(&settings, owner)?;
    fs::write(receipts(&f), receipt)?;
    assert!(success(delete(&f, false)?)?.contains("checkout: removed"));
    Ok(())
}

#[test]
fn oversized_clone_output_fails_without_saving_a_receipt() -> Result<()> {
    let f = source::git_fixture()?;
    let ssh = f.0.join("ssh");
    let flooding = fs::read_to_string(&ssh)?.patch(
        "exec /bin/sh -c \"$6\"",
        "case \"$6\" in *sshpod-clone*) /bin/sh -c \"$6\"; status=$?; yes flood | head -c 1048576; exit \"$status\";; esac\nexec /bin/sh -c \"$6\"",
    );
    script(&ssh, &flooding)?;
    let output = source::up_at_ref(&f, Some("topic"), None)?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("too much output"), "{stderr}");
    assert!(!receipts(&f).exists());
    Ok(())
}

#[test]
fn refusal_leaves_an_existing_container_untouched() -> Result<()> {
    let f = setup()?;
    existing_podman(&f)?;
    fs::write(checkout(&f).join("work"), "unsaved")?;
    let refused = delete(&f, false)?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("confirm interactively"));
    assert!(!on_terminal(&f, "eof")?.status.success());
    assert_eq!(removal_commands(&f)?, Vec::<String>::new());
    assert!(!f.0.join("removed").exists());
    assert!(checkout(&f).join("work").exists());
    Ok(())
}

#[test]
fn plain_delete_keeps_an_owned_checkout_and_forfeits_its_receipt() -> Result<()> {
    check_plain_delete(false)?;
    check_plain_delete(true)
}

fn check_plain_delete(interrupted: bool) -> Result<()> {
    let f = source::git_fixture()?;
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    let value = token(&f)?;
    if interrupted {
        // An interrupted promotion left the creation in both maps. A
        // directory makes the document unreadable even under root-run CI.
        fs::remove_file(receipts(&f))?;
        fs::create_dir(receipts(&f))?;
    }
    let deleted = f
        .command("remote")
        .env("STATE", "missing")
        .args(["delete", "demo", "--provider", "remote"])
        .output()?;
    success(deleted)?;
    assert!(checkout(&f).join(".git").is_dir());
    if interrupted {
        let entry = format!("\n  demo:\n    remote: {value}\n");
        fs::remove_dir(receipts(&f))?;
        fs::write(
            receipts(&f),
            format!("bindings:{entry}unsavedBindings:{entry}"),
        )?;
    } else {
        assert!(!receipts(&f).exists());
    }
    success(source::up_at_ref(&f, Some("topic"), None)?)?;
    assert!(!receipts(&f).exists());
    absent_podman(&f)?;
    let report = success(delete(&f, true)?)?;
    assert!(
        report.contains("checkout: kept (no matching creation receipt)"),
        "{report}"
    );
    assert!(checkout(&f).join(".git").is_dir());
    Ok(())
}

/// Bind the fixture target to a checkout under a provider login directory
/// `home`, and return that checkout.
fn bound_checkout(f: &Fixture, home: &Path) -> Result<PathBuf> {
    fs::create_dir(home)?;
    success(
        source::up_command(f, Some("topic"), None)
            .env("HOME", home)
            .output()?,
    )?;
    Ok(home
        .join(".local/share/sshpod/workspaces")
        .join(DEMO_REMOTE_CHECKOUT))
}

#[test]
fn provider_paths_with_spaces_quotes_and_newlines_cross_the_transport() -> Result<()> {
    let f = source::git_fixture()?;
    let home = f.0.join("provider home 'single'");
    let tree = bound_checkout(&f, &home)?;
    absent_podman(&f)?;
    let report = success(delete_command(&f, false).env("HOME", &home).output()?)?;
    assert!(report.contains("checkout: removed"), "{report}");
    assert!(!tree.exists());

    // Startup refuses control characters and double quotes in mount paths,
    // but a provider login directory may contain them. Publish the same
    // checkout there with its own receipt.
    let f = source::git_fixture()?;
    bound_checkout(&f, &f.0.join("bound home"))?;
    let home = f.0.join("provider\nhome 'single' \"double\"");
    let parent = home.join(".local/share/sshpod/workspaces");
    fs::create_dir_all(&parent)?;
    // Only a parent no other account can write lets a clone earn a receipt.
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700))?;
    let tree = parent.join(DEMO_REMOTE_CHECKOUT);
    let key = Sha256::digest(tree.as_os_str().as_encoded_bytes())
        .iter()
        .try_fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").map(|()| hex)
        })?;
    let clone = f
        .command_with(
            "remote",
            Command::new(crate::provider_fixture::host_tool("dash")?),
        )
        .current_dir(&parent)
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", f.0.join("project").display()),
        )
        .env("GIT_CONFIG_VALUE_0", source::URL)
        .arg("-c")
        .arg(include_str!("../../src/workspace/source_clone.sh"))
        .args(["sshpod-clone", &key, source::URL])
        .arg(&tree)
        .args(["topic", "record"])
        .output()?;
    let published = success(clone)?;
    let receipt = fs::read_to_string(receipts(&f))?.patch(&token(&f)?, published.trim());
    fs::write(receipts(&f), receipt)?;
    absent_podman(&f)?;
    let report = success(delete_command(&f, false).env("HOME", &home).output()?)?;
    assert!(report.contains("checkout: removed"), "{report}");
    assert!(!tree.exists());
    Ok(())
}
