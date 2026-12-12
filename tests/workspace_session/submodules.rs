//! Verify that new SSH checkouts initialize Git submodules without running
//! repository commands or reaching provider-local repositories.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use anyhow::{Context, Result, ensure};

use super::{
    Fixture, fixture_git, script,
    source::{assert_only_the_clone_lock_remains, clone_script_command, run_clone_script},
};

const PARENT_URL: &str = "forge.invalid:parent.git";
const ALLOWED: &str = "http:https:ssh:git";
const TOKEN: &str = "s3cr3t-token";
const PROGRESS: &str = "Initializing Git submodules";
const TOO_MANY: &str = "more than 256 submodules";
/// A hook committed to the child and grandchild repositories, which runs only
/// if the provider's `core.hooksPath` were honored.
const REPOSITORY_HOOK: &str = "#!/bin/sh\npwd >> \"$HOME/hook-ran\"\n";
/// Provider settings that let Git use local and `ext::` transports, so only
/// sshpod's protocol allowlist can block them.
const LOCAL_TRANSPORTS: &str =
    "[protocol \"file\"]\n\tallow = always\n[protocol \"ext\"]\n\tallow = always\n";

/// The SSH shim has two shapes. sshpod's provider transport starts the
/// provider shell without the client's Git settings, so only the clone script
/// sets them. Git's transport serves `forge.invalid` from `$HOME/forge` and
/// records each fetched path with the protocol allowlist it ran under.
const FORGE_SSH: &str = r#"#!/bin/sh
while [ "$1" = -o ]; do shift 2; done
if [ "$1" = -i ]; then
    shift 2
    while [ "${1#-o}" != "$1" ]; do shift; done
    set -- -i "identity file" "$@"
    unset GIT_ALLOW_PROTOCOL GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS GIT_CONFIG_GLOBAL
    [ "$2" = "identity file" ] && [ "$3" = -T ] && [ "$4" = -- ] && [ "$5" = my-alias ] || exit 98
    cd "$HOME" || exit 97
    exec /bin/sh -c "$6"
fi
[ "$#" -eq 2 ] && [ "${1#*@}" = forge.invalid ] || exit 98
path=${2#"git-upload-pack '"}
path=${path%"'"}
printf '%s %s\n' "$path" "${GIT_ALLOW_PROTOCOL:-unrestricted}" >> "$HOME/forge-fetches"
exec git upload-pack "$HOME/forge/$path"
"#;

/// Commits that the parent pins, each older than its branch tip.
struct Pins {
    child: String,
    grandchild: String,
}

fn forge_fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    f.configure_linux_ssh()?;
    script(&f.0.join("ssh"), FORGE_SSH)?;
    fs::create_dir(f.0.join("forge"))?;
    fs::create_dir(f.0.join("work"))?;
    Ok(f)
}

/// Commit `files` and `gitlinks` to a new repository and serve it as
/// `forge.invalid:<name>.git`. Files starting with `#!` are committed
/// executable. With `advance`, a later commit moves the branch past the
/// returned one.
fn publish(
    f: &Fixture,
    name: &str,
    files: &[(&str, &str)],
    gitlinks: &[(&str, &str)],
    advance: bool,
) -> Result<String> {
    let work = f.0.join("work").join(name);
    fs::create_dir(&work)?;
    fixture_git(&work, &["init", "-q", "-b", "main"])?;
    for (path, contents) in files {
        let path = work.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if contents.starts_with("#!") {
            script(&path, contents)?;
        } else {
            fs::write(&path, contents)?;
        }
    }
    fixture_git(&work, &["add", "-A"])?;
    let mut index = vec!["update-index".to_owned(), "--add".to_owned()];
    for (path, commit) in gitlinks {
        index.push("--cacheinfo".to_owned());
        index.push(format!("160000,{commit},{path}"));
    }
    fixture_git(&work, &index.iter().map(String::as_str).collect::<Vec<_>>())?;
    let commit = |message| {
        fixture_git(
            &work,
            &["commit", "--no-gpg-sign", "--allow-empty", "-qm", message],
        )
    };
    commit("Pinned")?;
    let pinned = fixture_git(&work, &["rev-parse", "HEAD"])?;
    if advance {
        fs::write(work.join("unpinned"), "later\n")?;
        fixture_git(&work, &["add", "unpinned"])?;
        commit("Unpinned")?;
    }
    let bare = f.0.join("forge").join(format!("{name}.git"));
    clone_bare(&work, &bare)?;
    Ok(pinned)
}

fn clone_bare(work: &Path, bare: &Path) -> Result<()> {
    let source = work.to_str().context("work path is not UTF-8")?;
    let target = bare.to_str().context("forge path is not UTF-8")?;
    fixture_git(work, &["clone", "-q", "--bare", "--", source, target])?;
    Ok(())
}

fn module(name: &str, path: &str, url: &str) -> String {
    format!("[submodule \"{name}\"]\n\tpath = {path}\n\turl = {url}\n")
}

/// The `.gitmodules` entry for the parent's Dev Container submodule.
fn dev_container_module(extra: &str) -> String {
    module("dc", ".devcontainer", "../child.git") + extra
}

/// The child's `.gitmodules` entry for the grandchild.
fn deep_module(extra: &str) -> String {
    module("deep", "deep", "../grandchild.git") + extra
}

fn nested_forge(f: &Fixture, gitmodules: &str) -> Result<(Pins, String)> {
    nested_forge_with(f, gitmodules, &deep_module(""))
}

/// Publish grandchild and child repositories, each with a `post-checkout`
/// hook at `hooks/`, then a parent whose `.devcontainer` submodule is the
/// child. The parent's `main`, `v1`, and `refs/pull/1/head` all name its only
/// commit, which is returned with the pins.
fn nested_forge_with(
    f: &Fixture,
    gitmodules: &str,
    child_gitmodules: &str,
) -> Result<(Pins, String)> {
    let config = fs::read_to_string(f.0.join("project/.devcontainer.json"))?;
    let grandchild = publish(
        f,
        "grandchild",
        &[
            ("g.txt", "pinned\n"),
            (".gitattributes", "*.bin filter=lfs\n"),
            (".lfsconfig", "[lfs]\n\turl = https://lfs.invalid/content\n"),
            ("asset.bin", "large-file pointer\n"),
            ("hooks/post-checkout", REPOSITORY_HOOK),
        ],
        &[],
        true,
    )?;
    let child = publish(
        f,
        "child",
        &[
            ("devcontainer.json", &config),
            (".gitmodules", child_gitmodules),
            ("hooks/post-checkout", REPOSITORY_HOOK),
        ],
        &[("deep", &grandchild)],
        true,
    )?;
    let parent = publish(
        f,
        "parent",
        &[(".gitmodules", gitmodules)],
        &[(".devcontainer", &child)],
        false,
    )?;
    let bare = f.0.join("forge/parent.git");
    fixture_git(&bare, &["tag", "v1", &parent])?;
    fixture_git(&bare, &["update-ref", "refs/pull/1/head", &parent])?;
    Ok((Pins { child, grandchild }, parent))
}

fn write_provider_config(f: &Fixture, contents: &str) -> Result<PathBuf> {
    let path = f.0.join("provider.gitconfig");
    fs::write(&path, contents)?;
    Ok(path)
}

fn clone(f: &Fixture, url: &str, reference: &str, provider_config: &str) -> Result<Output> {
    let config = write_provider_config(f, provider_config)?;
    run_clone_script(f, url, reference, &config)
}

fn checkout(f: &Fixture) -> PathBuf {
    f.0.join("checkouts/checkout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Assert that the clone failed, published nothing, and named each path on a
/// line of its own.
fn assert_names_uninitialized(f: &Fixture, result: &Output, paths: &[&str]) -> Result<()> {
    let message = stderr(result);
    assert_eq!(result.status.code(), Some(1), "{message}");
    for path in paths {
        assert!(
            message.contains(&format!("Submodule not initialized: {path}\n")),
            "{path:?}: {message}"
        );
    }
    assert_only_the_clone_lock_remains(f, "")
}

fn forge_fetches(f: &Fixture) -> Result<Vec<String>> {
    let path = f.0.join("forge-fetches");
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(fs::read_to_string(path)?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn assert_pinned(root: &Path, pins: &Pins) -> Result<()> {
    let child = root.join(".devcontainer");
    let grandchild = child.join("deep");
    assert_eq!(fixture_git(&child, &["rev-parse", "HEAD"])?, pins.child);
    assert_eq!(
        fixture_git(&grandchild, &["rev-parse", "HEAD"])?,
        pins.grandchild
    );
    assert!(child.join("devcontainer.json").is_file());
    assert_eq!(fs::read_to_string(grandchild.join("g.txt"))?, "pinned\n");
    assert!(!grandchild.join("unpinned").exists());
    assert!(!root.join(".git/sshpod-submodules").exists());
    Ok(())
}

/// The `update = !command` invariant: the command never runs, and either
/// nothing is published or every submodule is at its recorded commit.
fn assert_update_command_never_ran(f: &Fixture, result: &Output, pins: &Pins) -> Result<()> {
    assert!(!f.0.join("pwned").exists(), "{}", stderr(result));
    if result.status.success() {
        assert_pinned(&checkout(f), pins)
    } else {
        assert_only_the_clone_lock_remains(f, "!command")
    }
}

/// Assert that the parent was fetched only without the protocol allowlist and
/// every submodule only with it.
fn assert_children_fetched_with_the_allowlist(f: &Fixture) -> Result<()> {
    let fetches = forge_fetches(f)?;
    let (parent, children): (Vec<_>, Vec<_>) = fetches
        .iter()
        .partition(|fetch| fetch.split(' ').next() == Some("parent.git"));
    assert!(!parent.is_empty(), "{fetches:?}");
    assert!(
        parent
            .iter()
            .all(|fetch| *fetch == "parent.git unrestricted"),
        "{fetches:?}"
    );
    let restricted = format!(" {ALLOWED}");
    for repository in ["child.git", "grandchild.git"] {
        let expected = format!("{repository}{restricted}");
        assert!(children.contains(&&expected), "{fetches:?}");
    }
    assert!(
        children.iter().all(|fetch| fetch.ends_with(&restricted)),
        "{fetches:?}"
    );
    Ok(())
}

#[test]
fn initializes_nested_submodules_at_pinned_commits_for_every_ref_form() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, parent) = nested_forge(&f, &dev_container_module(""))?;
    // Provider settings that would run hooks, recurse during the clone, skip
    // inactive submodules, or fetch large-file content.
    let hooks = f.0.join("hooks");
    fs::create_dir(&hooks)?;
    script(
        &hooks.join("post-checkout"),
        "#!/bin/sh\npwd >> \"$HOME/hook-ran\"\n",
    )?;
    script(
        &f.0.join("git-lfs"),
        "#!/bin/sh\nprintf '%s\\n' \"${GIT_LFS_SKIP_SMUDGE:-fetch}\" >> \"$HOME/lfs-smudges\"\nexec cat\n",
    )?;
    let provider_config = format!(
        "[core]\n\thooksPath = {}\n[submodule]\n\trecurse = true\n\tactive = no-such-path\n[filter \"lfs\"]\n\tsmudge = git-lfs smudge -- %f\n\trequired = true\n",
        hooks.display()
    );
    for reference in [
        "",
        "main",
        "refs/heads/main",
        "v1",
        "refs/tags/v1",
        &parent,
        "refs/pull/1/head",
    ] {
        let result = clone(&f, PARENT_URL, reference, &provider_config)?;
        ensure!(result.status.success(), "{reference}: {}", stderr(&result));
        assert!(stderr(&result).contains(PROGRESS), "{reference}");
        let root = checkout(&f);
        assert_eq!(fixture_git(&root, &["rev-parse", "HEAD"])?, parent);
        assert_pinned(&root, &pins)?;
        assert!(!f.0.join("hook-ran").exists(), "{reference}");
        assert_children_fetched_with_the_allowlist(&f)?;
        let smudges = fs::read_to_string(f.0.join("lfs-smudges"))?;
        assert!(
            !smudges.is_empty() && smudges.lines().all(|skip| skip == "1"),
            "{reference}: {smudges:?}"
        );
        fs::remove_dir_all(&root)?;
        fs::remove_file(f.0.join("forge-fetches"))?;
        fs::remove_file(f.0.join("lfs-smudges"))?;
    }
    Ok(())
}

#[test]
fn simulated_provider_ignores_system_lfs_process_during_nested_checkout() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module(""))?;
    let system_config = f.0.join("system.gitconfig");
    fs::write(
        &system_config,
        "[filter \"lfs\"]\n\tprocess = git-lfs filter-process\n\trequired = true\n",
    )?;
    script(
        &f.0.join("git-lfs"),
        "#!/bin/sh\nif [ \"$1\" = filter-process ]; then touch \"$HOME/system-filter-ran\"; exit 97; fi\nprintf '%s\\n' \"${GIT_LFS_SKIP_SMUDGE:-fetch}\" >> \"$HOME/lfs-smudges\"\nexec cat\n",
    )?;
    let provider_config = write_provider_config(
        &f,
        "[filter \"lfs\"]\n\tsmudge = git-lfs smudge -- %f\n\trequired = true\n",
    )?;
    let clone_command = || -> Result<_> {
        let mut command = clone_script_command(&f, PARENT_URL, "", &provider_config)?;
        command.env("GIT_CONFIG_SYSTEM", &system_config);
        Ok(command)
    };

    // Prove that this system config takes precedence over the explicit smudge
    // filter and breaks the nested checkout when fixture isolation is disabled.
    let result = clone_command()?.env("GIT_CONFIG_NOSYSTEM", "0").output()?;
    assert_names_uninitialized(&f, &result, &[".devcontainer/deep"])?;
    let marker = f.0.join("system-filter-ran");
    assert!(marker.is_file());
    fs::remove_file(&marker)?;

    let result = clone_command()?.output()?;
    ensure!(result.status.success(), "{}", stderr(&result));
    assert_pinned(&checkout(&f), &pins)?;
    assert!(!marker.exists());
    assert_eq!(fs::read_to_string(f.0.join("lfs-smudges"))?, "1\n");
    Ok(())
}

#[test]
fn a_relative_provider_hooks_path_never_runs_repository_hooks() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module(""))?;
    let result = clone(&f, PARENT_URL, "", "[core]\n\thooksPath = hooks\n")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    let root = checkout(&f);
    assert_pinned(&root, &pins)?;
    for hook in [
        ".devcontainer/hooks/post-checkout",
        ".devcontainer/deep/hooks/post-checkout",
    ] {
        assert!(root.join(hook).is_file(), "{hook}");
    }
    assert!(!f.0.join("hook-ran").exists());
    Ok(())
}

/// Publish a great-grandchild below a grandchild that reaches it through
/// `url`, then child and parent repositories, and return the great-grandchild's
/// pinned commit.
fn three_level_forge(f: &Fixture, url: &str) -> Result<String> {
    let deepest = publish(f, "deepest", &[("d.txt", "pinned\n")], &[], true)?;
    let grandchild = publish(
        f,
        "grandchild",
        &[(".gitmodules", &module("deeper", "deeper", url))],
        &[("deeper", &deepest)],
        true,
    )?;
    let child = publish(
        f,
        "child",
        &[(".gitmodules", &deep_module(""))],
        &[("deep", &grandchild)],
        true,
    )?;
    publish(
        f,
        "parent",
        &[(".gitmodules", &dev_container_module(""))],
        &[(".devcontainer", &child)],
        false,
    )?;
    Ok(deepest)
}

#[test]
fn initializes_three_levels_and_names_the_deepest_failure() -> Result<()> {
    let f = forge_fixture()?;
    let deepest = three_level_forge(&f, "../deepest.git")?;
    let result = clone(&f, PARENT_URL, "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    let leaf = checkout(&f).join(".devcontainer/deep/deeper");
    assert_eq!(fixture_git(&leaf, &["rev-parse", "HEAD"])?, deepest);
    assert_eq!(fs::read_to_string(leaf.join("d.txt"))?, "pinned\n");
    assert!(!leaf.join("unpinned").exists());
    let fetches = forge_fetches(&f)?;
    assert!(
        fetches.contains(&format!("deepest.git {ALLOWED}")),
        "{fetches:?}"
    );

    let f = forge_fixture()?;
    three_level_forge(&f, "../missing.git")?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_names_uninitialized(&f, &result, &[".devcontainer/deep/deeper"])
}

#[test]
fn a_failing_submodule_leaves_no_checkout_and_names_only_its_path() -> Result<()> {
    let f = forge_fixture()?;
    let gitmodules = dev_container_module(&format!(
        "[submodule \"broken\"]\n\tpath = vendor/broken\n\turl = ssh://{TOKEN}@forge.invalid/missing.git\n"
    ));
    let (pins, _) = nested_forge(&f, &gitmodules)?;
    let parent = f.0.join("work/parent");
    fixture_git(
        &parent,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},vendor/broken", pins.child),
        ],
    )?;
    fixture_git(&parent, &["commit", "--no-gpg-sign", "-qm", "Add broken"])?;
    fixture_git(
        &f.0.join("forge/parent.git"),
        &["fetch", "-q", "--", "../../work/parent", "+main:main"],
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
    let message = stderr(&result);
    assert!(
        message.contains("Submodule not initialized: vendor/broken"),
        "{message}"
    );
    assert!(message.contains("known_hosts"), "{message}");
    assert!(!message.contains(TOKEN), "{message}");
    assert!(!message.contains("missing.git"), "{message}");
    assert_only_the_clone_lock_remains(&f, "")
}

#[test]
fn blocks_submodule_urls_that_reach_provider_local_repositories_or_commands() -> Result<()> {
    for case in [
        "file URL",
        "insteadOf",
        "absolute path",
        "relative path",
        "ext",
    ] {
        let f = forge_fixture()?;
        let forge = f.0.join("forge").display().to_string();
        let marker = f.0.join("ext-ran");
        let (url, mirror) = match case {
            "file URL" => (format!("file://{forge}/child.git"), String::new()),
            "insteadOf" => (
                "mirror.invalid:child.git".to_owned(),
                format!("[url \"{forge}/\"]\n\tinsteadOf = mirror.invalid:\n"),
            ),
            "absolute path" => (format!("{forge}/child.git"), String::new()),
            "relative path" => ("forge/child.git".to_owned(), String::new()),
            _ => (
                format!("ext::sh -c touch% {}", marker.display()),
                String::new(),
            ),
        };
        nested_forge(&f, &module("dc", ".devcontainer", &url))?;
        let result = clone(&f, PARENT_URL, "", &format!("{LOCAL_TRANSPORTS}{mirror}"))?;
        assert_names_uninitialized(&f, &result, &[".devcontainer"])?;
        assert_eq!(forge_fetches(&f)?, ["parent.git unrestricted"], "{case}");
        assert!(!marker.exists(), "{case}");
    }
    Ok(())
}

#[test]
fn nested_failures_name_the_nested_path_and_never_reach_provider_files() -> Result<()> {
    for case in ["unreachable", "file URL", "ext"] {
        let f = forge_fixture()?;
        let marker = f.0.join("ext-ran");
        let url = match case {
            "unreachable" => "../missing.git".to_owned(),
            "file URL" => format!("file://{}/grandchild.git", f.0.join("forge").display()),
            _ => format!("ext::sh -c touch% {}", marker.display()),
        };
        nested_forge_with(&f, &dev_container_module(""), &module("deep", "deep", &url))?;
        let result = clone(&f, PARENT_URL, "", LOCAL_TRANSPORTS)?;
        assert_names_uninitialized(&f, &result, &[".devcontainer/deep"])?;
        let fetches = forge_fetches(&f)?;
        assert!(
            !fetches
                .iter()
                .any(|fetch| fetch.starts_with("grandchild.git")),
            "{case}: {fetches:?}"
        );
        assert!(!marker.exists(), "{case}");
    }

    let f = forge_fixture()?;
    let (pins, _) = nested_forge_with(
        &f,
        &dev_container_module(""),
        &deep_module("\tupdate = !touch $HOME/pwned\n"),
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_update_command_never_ran(&f, &result, &pins)
}

#[test]
fn merge_and_rebase_update_settings_check_out_the_recorded_commit() -> Result<()> {
    for (top, nested) in [("merge", "rebase"), ("rebase", "merge")] {
        let f = forge_fixture()?;
        let (pins, _) = nested_forge_with(
            &f,
            &dev_container_module(&format!("\tupdate = {top}\n")),
            &deep_module(&format!("\tupdate = {nested}\n")),
        )?;
        let result = clone(&f, PARENT_URL, "", "")?;
        ensure!(result.status.success(), "{top}: {}", stderr(&result));
        assert_pinned(&checkout(&f), &pins)?;
    }
    Ok(())
}

#[test]
fn provider_activation_settings_cannot_skip_submodules_at_any_depth() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module(""))?;
    for provider_config in [
        "[submodule]\n\tactive = :(exclude).devcontainer\n",
        "[submodule]\n\tactive = :(exclude)deep\n",
        "[submodule \"dc\"]\n\tactive = false\n",
        "[submodule \"deep\"]\n\tactive = false\n",
    ] {
        let result = clone(&f, PARENT_URL, "", provider_config)?;
        ensure!(
            result.status.success(),
            "{provider_config}: {}",
            stderr(&result)
        );
        let root = checkout(&f);
        assert_pinned(&root, &pins)?;
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}

#[test]
fn an_incomplete_checkout_is_never_published() -> Result<()> {
    // Provider Git that reports success without initializing nested levels,
    // and Git that cannot list a repository's index for verification.
    for (case, intercept) in [
        ("skipped levels", "*\" foreach \"*) exit 0 ;;"),
        ("failed verification", "*\" ls-files -z \"*) exit 1 ;;"),
    ] {
        let f = forge_fixture()?;
        nested_forge(&f, &dev_container_module(""))?;
        script(
            &f.0.join("git"),
            &format!(
                "#!/bin/sh\nreal=$(PATH=/usr/bin:/bin command -v git) || exit 96\ncase \" $* \" in\n{intercept}\nesac\nexec \"$real\" \"$@\"\n"
            ),
        )?;
        let result = clone(&f, PARENT_URL, "", "")?;
        if case == "skipped levels" {
            assert_names_uninitialized(&f, &result, &[".devcontainer/deep"])?;
        } else {
            assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
            assert_only_the_clone_lock_remains(&f, case)?;
        }
    }
    Ok(())
}

#[test]
fn names_the_nested_repository_whose_gitmodules_is_invalid() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    // The child records a gitlink without any .gitmodules file.
    let gap = publish(
        &f,
        "gap",
        &[("README", "gap\n")],
        &[("inner", &leaf)],
        false,
    )?;
    let path = "dev\u{1b}\u{202e}container";
    publish(
        &f,
        "parent",
        &[(".gitmodules", &module("dc", path, "../gap.git"))],
        &[(path, &gap)],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    let message = stderr(&result);
    assert_eq!(result.status.code(), Some(1), "{message}");
    assert!(
        message.contains(
            "Could not initialize the submodules inside devcontainer; its .gitmodules file may be invalid\n"
        ),
        "{message}"
    );
    assert_eq!(
        forge_fetches(&f)?,
        [
            "parent.git unrestricted".to_owned(),
            format!("gap.git {ALLOWED}")
        ]
    );
    assert_only_the_clone_lock_remains(&f, "")
}

#[test]
fn names_an_unreached_top_level_submodule_when_a_nested_listing_fails() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    // The child records a gitlink that its .gitmodules does not describe, so
    // a recursive listing stops inside it.
    let gap = publish(
        &f,
        "gap",
        &[("README", "gap\n")],
        &[("inner", &leaf)],
        false,
    )?;
    // The forge never published the commit that vendor/broken records.
    let unpublished = "1".repeat(40);
    let gitmodules =
        module("dc", ".devcontainer", "../gap.git") + &module("b", "vendor/broken", "../leaf.git");
    publish(
        &f,
        "parent",
        &[(".gitmodules", &gitmodules)],
        &[(".devcontainer", &gap), ("vendor/broken", &unpublished)],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_names_uninitialized(&f, &result, &["vendor/broken"])
}

#[test]
fn reports_at_most_ten_sanitized_capped_paths() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    let long = format!("{}/{}", "b".repeat(200), "c".repeat(100));
    let mut paths = vec![
        "a\tb\u{1b}[31m\u{202e}c\u{8b}d\u{2069}e\u{2028}f\u{2029}g\u{200e}h\u{200f}i\u{61c}j"
            .to_owned(),
        long.clone(),
        "vendor (legacy)".to_owned(),
    ];
    paths.extend((0..8).map(|n| format!("w{n}")));
    let gitmodules = paths
        .iter()
        .enumerate()
        .map(|(n, path)| module(&format!("m{n}"), path, "../missing.git"))
        .collect::<String>();
    let gitlinks = paths
        .iter()
        .map(|path| (path.as_str(), leaf.as_str()))
        .collect::<Vec<_>>();
    publish(
        &f,
        "parent",
        &[(".gitmodules", &gitmodules)],
        &gitlinks,
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    let mut named = vec!["ab[31mcdefghij", &long[..256], "vendor (legacy)"];
    named.extend(["w0", "w1", "w2", "w3", "w4", "w5", "w6"]);
    assert_names_uninitialized(&f, &result, &named)?;
    let message = stderr(&result);
    let lines = message
        .lines()
        .filter(|line| line.starts_with("Submodule not initialized: "))
        .count();
    assert_eq!(lines, 10, "{message}");
    assert!(
        message.ends_with("More submodules were not initialized\n"),
        "{message}"
    );
    assert!(!message.contains("w7"), "{message}");
    for control in ['\u{2028}', '\u{2029}', '\u{200e}', '\u{200f}', '\u{61c}'] {
        assert!(!message.contains(control), "{control:?}: {message}");
    }
    Ok(())
}

#[test]
fn handles_submodule_paths_that_contain_newlines() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    // A quoted .gitmodules value spells the newline as \n.
    let gitmodules = "[submodule \"nl\"]\n\tpath = \"vendor\\n-child\"\n\turl = ../leaf.git\n";
    publish(
        &f,
        "parent",
        &[(".gitmodules", gitmodules)],
        &[("vendor\n-child", &leaf)],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    let child = checkout(&f).join("vendor\n-child");
    assert_eq!(fixture_git(&child, &["rev-parse", "HEAD"])?, leaf);
    assert_eq!(fs::read_to_string(child.join("README"))?, "leaf\n");

    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    let gitmodules = "[submodule \"nl\"]\n\tpath = \"vendor\\n-gone\"\n\turl = ../missing.git\n";
    publish(
        &f,
        "parent",
        &[(".gitmodules", gitmodules)],
        &[("vendor\n-gone", &leaf)],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_names_uninitialized(&f, &result, &["vendor-gone"])?;
    let message = stderr(&result);
    assert_eq!(message.matches("vendor").count(), 1, "{message}");
    assert!(
        !message.lines().any(|line| line.starts_with("-gone")),
        "{message}"
    );
    Ok(())
}

#[test]
fn a_provider_quotepath_setting_cannot_inflate_the_gitlink_count() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    let path = "vendor\n160000 forged";
    let gitmodules =
        "[submodule \"nl\"]\n\tpath = \"vendor\\n160000 forged\"\n\turl = ../leaf.git\n";
    publish(
        &f,
        "parent",
        &[(".gitmodules", gitmodules)],
        &[(path, &leaf)],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "[core]\n\tquotepath = false\n")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    let child = checkout(&f).join(path);
    assert_eq!(fixture_git(&child, &["rev-parse", "HEAD"])?, leaf);
    Ok(())
}

#[test]
fn names_submodules_left_at_other_commits_by_full_path_without_tag_text() -> Result<()> {
    const TAG: &str = "repository-controlled-tag";
    let f = forge_fixture()?;
    publish(&f, "plain", &[("README", "plain\n")], &[], false)?;
    publish(&f, "tagged", &[("README", "tagged\n")], &[], false)?;
    fixture_git(&f.0.join("forge/tagged.git"), &["tag", TAG, "main"])?;
    // Each submodule clones, but neither recorded commit was published.
    let gitmodules = module("legacy", "vendor (legacy)", "../plain.git")
        + &module("tagged", "vendor/tagged", "../tagged.git");
    publish(
        &f,
        "parent",
        &[(".gitmodules", &gitmodules)],
        &[
            ("vendor (legacy)", &"1".repeat(40)),
            ("vendor/tagged", &"2".repeat(40)),
        ],
        false,
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_names_uninitialized(&f, &result, &["vendor (legacy)", "vendor/tagged"])?;
    assert!(!stderr(&result).contains(TAG), "{}", stderr(&result));
    Ok(())
}

#[test]
fn refuses_provider_git_whose_protocol_restrictions_cannot_be_verified() -> Result<()> {
    for (case, intercept, message) in [
        (
            "failing ls-remote",
            "case \" $* \" in *\" ls-remote \"*) exit 1 ;; esac",
            "sshpod cannot verify protocol restrictions",
        ),
        (
            "ignored allowlist",
            "unset GIT_ALLOW_PROTOCOL",
            "Provider Git does not enforce protocol restrictions; update Git",
        ),
    ] {
        let f = forge_fixture()?;
        // A submodule that runs a command when Git lets ext:: through.
        let marker = f.0.join("ext-ran");
        let url = format!("ext::sh -c touch% {}", marker.display());
        nested_forge(&f, &module("dc", ".devcontainer", &url))?;
        script(
            &f.0.join("git"),
            &format!(
                "#!/bin/sh\nreal=$(PATH=/usr/bin:/bin command -v git) || exit 96\n{intercept}\nexec \"$real\" \"$@\"\n"
            ),
        )?;
        let result = clone(&f, PARENT_URL, "", LOCAL_TRANSPORTS)?;
        let stderr = stderr(&result);
        assert_eq!(result.status.code(), Some(1), "{case}: {stderr}");
        assert!(stderr.contains(message), "{case}: {stderr}");
        assert!(!stderr.contains(PROGRESS), "{case}");
        assert_eq!(forge_fetches(&f)?, ["parent.git unrestricted"], "{case}");
        assert!(!marker.exists(), "{case}");
        assert_only_the_clone_lock_remains(&f, case)?;
    }
    Ok(())
}

/// A `PATH` for the clone script without `timeout`: the fixture's shims, then
/// links to every other program in `/usr/bin` and `/bin`.
fn path_without_timeout(f: &Fixture) -> Result<String> {
    let bin = f.0.join("bin");
    fs::create_dir(&bin)?;
    for directory in ["/usr/bin", "/bin"] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let link = bin.join(entry.file_name());
            if entry.file_name() != "timeout" && fs::symlink_metadata(&link).is_err() {
                std::os::unix::fs::symlink(entry.path(), link)?;
            }
        }
    }
    Ok(format!("{}:{}", f.0.display(), bin.display()))
}

#[test]
fn bounds_the_submodule_stage_with_timeout_only_when_the_provider_has_it() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module(""))?;
    let shim = f.0.join("timeout");
    script(
        &shim,
        "#!/bin/sh\nprintf '%s %s %s\\n' \"$1\" \"$2\" \"$3\" >> \"$HOME/timeout-calls\"\nshift\nexec \"$@\"\n",
    )?;
    let result = clone(&f, PARENT_URL, "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    assert_pinned(&checkout(&f), &pins)?;
    let calls = f.0.join("timeout-calls");
    assert_eq!(fs::read_to_string(&calls)?, "1800 sh -c\n");

    fs::remove_dir_all(checkout(&f))?;
    fs::remove_file(&shim)?;
    fs::remove_file(&calls)?;
    let config = write_provider_config(&f, "")?;
    let result = clone_script_command(&f, PARENT_URL, "", &config)?
        .env("PATH", path_without_timeout(&f)?)
        .output()?;
    ensure!(result.status.success(), "{}", stderr(&result));
    assert_pinned(&checkout(&f), &pins)?;
    assert!(!calls.exists());
    Ok(())
}

#[test]
fn never_runs_update_commands_and_checks_out_update_none_submodules() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module("\tupdate = !touch $HOME/pwned\n"))?;
    let result = clone(&f, PARENT_URL, "", "")?;
    assert_update_command_never_ran(&f, &result, &pins)?;

    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module("\tupdate = none\n"))?;
    let result = clone(&f, PARENT_URL, "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    assert_pinned(&checkout(&f), &pins)
}

/// Publish `name` with `count` gitlinks to `leaf`, all described by its
/// `.gitmodules`, and return its commit and gitlink paths.
fn publish_wide(
    f: &Fixture,
    name: &str,
    leaf: &str,
    count: usize,
) -> Result<(String, Vec<String>)> {
    let paths = (0..count)
        .map(|n| format!("vendor/{n}"))
        .collect::<Vec<_>>();
    let gitmodules = paths
        .iter()
        .map(|path| module(path, path, "../leaf.git"))
        .collect::<String>();
    let gitlinks = paths
        .iter()
        .map(|path| (path.as_str(), leaf))
        .collect::<Vec<_>>();
    let commit = publish(f, name, &[(".gitmodules", &gitmodules)], &gitlinks, false)?;
    Ok((commit, paths))
}

/// Publish `name` with one submodule, `wide`, at `commit`.
fn publish_above(f: &Fixture, name: &str, wide: &str, commit: &str) -> Result<()> {
    let gitmodules = module("wide", "wide", &format!("../{wide}.git"));
    publish(
        f,
        name,
        &[(".gitmodules", &gitmodules)],
        &[("wide", commit)],
        false,
    )?;
    Ok(())
}

fn assert_refused_as_too_many(f: &Fixture, result: &Output, fetches: &[String]) -> Result<()> {
    let message = stderr(result);
    assert_eq!(result.status.code(), Some(1), "{message}");
    assert!(message.contains(TOO_MANY), "{message}");
    assert_eq!(forge_fetches(f)?, fetches);
    fs::remove_file(f.0.join("forge-fetches"))?;
    assert_only_the_clone_lock_remains(f, "")
}

#[test]
fn initializes_256_submodules_across_depths_and_refuses_more_before_fetching_them() -> Result<()> {
    let f = forge_fixture()?;
    let leaf = publish(&f, "leaf", &[("README", "leaf\n")], &[], false)?;
    // One top-level gitlink and 255 below it make 256 in all.
    let (wide, paths) = publish_wide(&f, "wide", &leaf, 255)?;
    publish_above(&f, "parent", "wide", &wide)?;
    let result = clone(&f, PARENT_URL, "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    let root = checkout(&f).join("wide");
    for path in &paths {
        assert_eq!(
            fs::read_to_string(root.join(path).join("README"))?,
            "leaf\n"
        );
    }
    fs::remove_dir_all(checkout(&f))?;
    fs::remove_file(f.0.join("forge-fetches"))?;

    // 256 gitlinks below one top-level gitlink make 257: the nested level is
    // refused before its fetch.
    let (wider, _) = publish_wide(&f, "wider", &leaf, 256)?;
    publish_above(&f, "over", "wider", &wider)?;
    let result = clone(&f, "forge.invalid:over.git", "", "")?;
    assert_refused_as_too_many(
        &f,
        &result,
        &[
            "over.git unrestricted".to_owned(),
            format!("wider.git {ALLOWED}"),
        ],
    )?;

    // 257 top-level gitlinks are refused before any submodule is fetched.
    publish_wide(&f, "widest", &leaf, 257)?;
    let result = clone(&f, "forge.invalid:widest.git", "", "")?;
    assert_refused_as_too_many(&f, &result, &["widest.git unrestricted".to_owned()])
}

#[test]
fn publishes_trees_without_submodules_and_rejects_undescribed_gitlinks() -> Result<()> {
    let f = forge_fixture()?;
    publish(&f, "plain", &[("README", "plain\n")], &[], false)?;
    let result = clone(&f, "forge.invalid:plain.git", "", "")?;
    ensure!(result.status.success(), "{}", stderr(&result));
    assert!(!stderr(&result).contains(PROGRESS));
    assert_eq!(fs::read_to_string(checkout(&f).join("README"))?, "plain\n");

    let f = forge_fixture()?;
    let child = publish(&f, "child", &[("README", "child\n")], &[], false)?;
    publish(&f, "orphan", &[], &[("vendor/child", &child)], false)?;
    let result = clone(&f, "forge.invalid:orphan.git", "", "")?;
    assert_eq!(result.status.code(), Some(1), "{}", stderr(&result));
    assert!(
        stderr(&result).contains("does not describe every recorded submodule"),
        "{}",
        stderr(&result)
    );
    assert_eq!(forge_fetches(&f)?, ["orphan.git unrestricted"]);
    assert_only_the_clone_lock_remains(&f, "")
}

#[test]
fn discovers_a_dev_container_in_a_submodule_and_keeps_nested_edits_on_reopen() -> Result<()> {
    let f = forge_fixture()?;
    let (pins, _) = nested_forge(&f, &dev_container_module(""))?;
    let settings = f.0.join("sshpod/config.yaml");
    let contents = fs::read_to_string(&settings)?;
    fs::write(
        &settings,
        contents.split("workspaces:").next().unwrap_or_default(),
    )?;
    // Client Git settings that would admit local transports never reach the
    // provider's submodule fetches.
    let up = |args: &[&str]| {
        f.command("remote")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "protocol.allow")
            .env("GIT_CONFIG_VALUE_0", "always")
            .env("GIT_CONFIG_PARAMETERS", "'protocol.file.allow'='always'")
            .args(args)
            .output()
    };
    let created = up(&["up", PARENT_URL, "--provider", "remote", "--name", "demo"])?;
    ensure!(created.status.success(), "{}", stderr(&created));
    let root =
        f.0.join(".local/share/sshpod/workspaces")
            .join(super::DEMO_REMOTE_CHECKOUT);
    assert_pinned(&root, &pins)?;
    assert_children_fetched_with_the_allowlist(&f)?;

    let nested = root.join(".devcontainer/deep/g.txt");
    fs::write(&nested, "edited\n")?;
    let fetches = forge_fetches(&f)?;
    let reopened = up(&["up", "demo", "--provider", "remote"])?;
    ensure!(reopened.status.success(), "{}", stderr(&reopened));
    assert!(!stderr(&reopened).contains(PROGRESS));
    assert_eq!(fs::read_to_string(&nested)?, "edited\n");
    assert_eq!(forge_fetches(&f)?, fetches);
    assert_eq!(
        fixture_git(&root.join(".devcontainer/deep"), &["rev-parse", "HEAD"])?,
        pins.grandchild
    );
    Ok(())
}
