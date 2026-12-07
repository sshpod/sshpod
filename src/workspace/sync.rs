use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use super::{insert_target, preferred, selection};
use crate::{
    config::Store,
    provider::{Executor, Provider, validate_name},
};

const BRANCH: &str = "refs/heads/sshpod-sync";
const INCOMING: &str = "refs/sshpod/incoming";

pub(crate) fn sync(
    store: &Store,
    name: &str,
    requested: Option<&str>,
    source: &Path,
) -> Result<String> {
    validate_name(name, "workspace")?;
    ensure!(
        !store.path().starts_with(source),
        "sshpod configuration must be outside the synchronized project"
    );
    let _lock = store.lock()?;
    let mut config = store.load()?;
    let candidates: Vec<_> = config
        .providers
        .iter()
        .filter(|(_, p)| matches!(p, Provider::Ssh { .. }))
        .map(|(n, _)| n.clone())
        .collect();
    let provider = selection::choose_provider(
        name,
        &candidates,
        requested.or_else(|| preferred(&config, &candidates)),
    )?;
    super::rebuild::require_idle(&config, name, &provider)?;
    let settings = config.provider(&provider).context("SSH provider missing")?;
    let host = settings
        .host()
        .context("sync needs an SSH provider")?
        .to_owned();
    let executor = Executor::new(&provider, settings);
    let existing = config
        .workspaces
        .get(name)
        .and_then(|w| w.targets.get(&provider));
    let destination = if let Some(target) = existing {
        ensure!(
            target.sync_from.as_deref() == Some(source),
            "sync cannot replace an existing target or use a different local source"
        );
        target.source.clone()
    } else {
        let path = create_checkout(&executor, name, &provider)?;
        insert_target(&mut config, name, &provider, &path);
        config
            .workspaces
            .get_mut(name)
            .and_then(|w| w.targets.get_mut(&provider))
            .context("sync binding missing")?
            .sync_from = Some(source.to_owned());
        store.save(&config)?;
        path
    };
    ensure!(
        executor.run("realpath", &["--".into(), destination.clone()])? == destination,
        "sync destination moved"
    );
    ensure!(
        remote_git(&executor, &destination, &["rev-parse", "--show-toplevel"])? == destination
            && remote_git(&executor, &destination, &["symbolic-ref", "HEAD"])? == BRANCH
            && remote_git(
                &executor,
                &destination,
                &["config", "--local", "--get", "sshpod.workspace"]
            )? == name
            && remote_git(
                &executor,
                &destination,
                &["config", "--local", "--get", "sshpod.provider"]
            )? == provider,
        "remote sync checkout or branch changed; refusing to overwrite it"
    );
    let previous = remote_git(
        &executor,
        &destination,
        &["for-each-ref", "--format=%(objectname)", BRANCH],
    )?;
    let temporary = checked(
        Command::new("mktemp").arg("-d"),
        "create private snapshot directory",
    )?;
    let directory = PathBuf::from(temporary);
    let result = send(
        source,
        &directory,
        &format!("{host}:{destination}"),
        &executor.git_transport()?,
    );
    fs::remove_dir_all(&directory).context("remove temporary local Git snapshot")?;
    let commit = result?;
    executor.run_in(Some(&destination), "flock", &[
        ".git/sshpod-sync.lock".into(), "sh".into(), "-ec".into(), APPLY.into(),
        "sshpod-sync".into(), previous, commit,
    ]).context("could not sync; preserve conflicting remote files or commits and reconcile them before retrying")?;
    Ok(destination)
}

fn create_checkout(executor: &Executor, name: &str, provider: &str) -> Result<String> {
    let home = executor.run("pwd", &[])?;
    let parent = format!("{home}/.local/share/sshpod/synced");
    ensure!(
        executor.run("realpath", &["-m".into(), "--".into(), parent.clone()])? == parent,
        "sync destination traverses a symlink"
    );
    executor.run("mkdir", &["-p".into(), "--".into(), parent.clone()])?;
    let path = executor.run(
        "mktemp",
        &[
            "-d".into(),
            "--".into(),
            format!("{parent}/{name}-{provider}.XXXXXXXX"),
        ],
    )?;
    ensure!(
        Path::new(&path).parent() == Some(Path::new(&parent)),
        "unexpected sync destination"
    );
    executor.run(
        "git",
        &[
            "init".into(),
            "--template=".into(),
            "-b".into(),
            "sshpod-sync".into(),
            "--".into(),
            path.clone(),
        ],
    )?;
    remote_git(
        executor,
        &path,
        &["config", "--local", "sshpod.workspace", name],
    )?;
    remote_git(
        executor,
        &path,
        &["config", "--local", "sshpod.provider", provider],
    )?;
    Ok(path)
}

fn remote_git(executor: &Executor, destination: &str, args: &[&str]) -> Result<String> {
    let mut cmd = vec!["-C".into(), destination.into()];
    cmd.extend(args.iter().map(|s| (*s).to_owned()));
    executor.run("git", &cmd)
}

fn checked(cmd: &mut Command, action: &str) -> Result<String> {
    let result = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| action.to_owned())?;
    if !result.status.success() {
        bail!(
            "{action} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(String::from_utf8(result.stdout)?.trim_end().to_owned())
}

fn send(source: &Path, temp: &Path, destination: &str, ssh: &str) -> Result<String> {
    ensure!(
        !temp.starts_with(source),
        "temporary Git storage must be outside the project"
    );
    let git = || {
        let mut cmd = Command::new("git");
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"GIT_") {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(source)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_DIR", temp)
            .env("GIT_WORK_TREE", source)
            .env("GIT_SSH_COMMAND", ssh)
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_AUTHOR_NAME", "sshpod")
            .env("GIT_COMMITTER_NAME", "sshpod")
            .env("GIT_AUTHOR_EMAIL", "snapshot@sshpod.invalid")
            .env("GIT_COMMITTER_EMAIL", "snapshot@sshpod.invalid")
            .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z");
        cmd
    };
    checked(
        git().args(["init", "--quiet", "--template="]),
        "initialize temporary snapshot",
    )?;
    checked(
        git().args(["add", "--all", "--", ".", ":(exclude,glob)**/.ssh/**"]),
        "snapshot local project files",
    )?;
    let tree = checked(git().arg("write-tree"), "write snapshot tree")?;
    let commit = checked(
        git().args(["commit-tree", &tree, "-m", "Sync workspace snapshot"]),
        "create snapshot commit",
    )?;
    // Push only into a staging ref. A normal checkout can overwrite ignored
    // remote files; the guarded merge below explicitly preserves them.
    checked(
        git().args(["push", "--", destination, &format!("+{commit}:{INCOMING}")]),
        "transfer snapshot via OpenSSH",
    )?;
    Ok(commit)
}

// Worktree and branch updates use Git's fast-forward merge semantics. The ready
// ref records an in-flight update so a disconnected client can retry even when
// the merge succeeded just before its baseline ref was recorded.
const APPLY: &str = r#"
g() { git -c core.hooksPath=/dev/null "$@"; }
ref() { g for-each-ref --format='%(objectname)' "$1"; }
head=$(ref refs/heads/sshpod-sync)
base=$(ref refs/sshpod/base)
ready=$(ref refs/sshpod/ready)
test "$(g symbolic-ref HEAD)" = refs/heads/sshpod-sync || { echo 'remote branch changed' >&2; exit 1; }
test "$head" = "$1" || { echo 'another sync or commit changed the remote branch' >&2; exit 1; }
if test "$head" != "$base" && test "$head" != "$ready"; then
    echo 'remote checkout has independent commits' >&2
    exit 1
fi
g diff --quiet && g diff --cached --quiet || { echo 'remote checkout has staged or unstaged edits' >&2; exit 1; }
tree=$(g rev-parse --verify "$2^{tree}")
if test -n "$head"; then
    if test "$(g rev-parse "$head^{tree}")" = "$tree"; then exit 0; fi
    set -- -p "$head"
else
    set --
fi
export GIT_AUTHOR_NAME=sshpod GIT_COMMITTER_NAME=sshpod
export GIT_AUTHOR_EMAIL=snapshot@sshpod.invalid GIT_COMMITTER_EMAIL=snapshot@sshpod.invalid
next=$(g commit-tree --no-gpg-sign "$tree" "$@" -m 'Sync workspace snapshot')
g update-ref refs/sshpod/ready "$next"
g -c merge.autoStash=false merge --quiet --ff-only --no-overwrite-ignore "$next"
g update-ref refs/sshpod/base "$next"
"#;
