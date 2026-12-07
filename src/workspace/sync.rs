use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use super::{insert_target, preferred, selection};
use crate::{
    config::{Config, Store},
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
    let parent = store.path().parent().context("config path has no parent")?;
    for path in [parent, store.path()] {
        if path.try_exists()? {
            ensure!(
                !path.canonicalize()?.starts_with(source),
                "sshpod configuration must be outside the synchronized project"
            );
        }
    }
    let temporary_parent = std::env::temp_dir()
        .canonicalize()
        .context("resolve temporary storage")?;
    ensure!(
        !temporary_parent.starts_with(source),
        "temporary Git storage must be outside the project"
    );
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
    let destination = checkout_destination(store, &mut config, &executor, name, &provider, source)?;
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
    let transport = executor.git_transport()?;
    let commit = snapshot_and_send(
        source,
        &temporary_parent,
        &format!("{host}:{destination}"),
        &transport,
    )?;
    executor.run_in(Some(&destination), "flock", &[
        ".git/sshpod-sync.lock".into(), "sh".into(), "-ec".into(), APPLY.into(),
        "sshpod-sync".into(), previous, commit,
    ]).context("could not sync; preserve conflicting remote files or commits and reconcile them before retrying")?;
    let target = config
        .workspaces
        .get_mut(name)
        .and_then(|w| w.targets.get_mut(&provider))
        .context("sync binding missing")?;
    if target.sync_pending.take().is_some() {
        store.save(&config)?;
    }
    Ok(destination)
}

fn snapshot_and_send(
    source: &Path,
    temporary_parent: &Path,
    destination: &str,
    transport: &str,
) -> Result<String> {
    let temporary = checked(
        Command::new("mktemp")
            .args(["-d", "--"])
            .arg(temporary_parent.join("sshpod-sync.XXXXXXXX")),
        "create private snapshot directory",
    )?;
    let directory = PathBuf::from(temporary);
    let result = send(source, &directory, destination, transport);
    if let Err(cleanup) = fs::remove_dir_all(&directory) {
        return match result {
            Ok(_) => Err(cleanup).context("remove temporary local Git snapshot"),
            Err(error) => Err(error).context(format!(
                "snapshot failed and temporary snapshot cleanup also failed: {cleanup}"
            )),
        };
    }
    result
}

fn checkout_destination(
    store: &Store,
    config: &mut Config,
    executor: &Executor,
    name: &str,
    provider: &str,
    source: &Path,
) -> Result<String> {
    let bound = config
        .workspaces
        .get(name)
        .and_then(|w| w.targets.get(provider));
    let (path, token) = if let Some(target) = bound {
        ensure!(
            target.sync_from.as_deref() == Some(source),
            "sync cannot replace an existing target or use a different local source"
        );
        let Some(token) = &target.sync_pending else {
            return Ok(target.source.clone());
        };
        (target.source.clone(), token.clone())
    } else {
        let token = super::new_token()?;
        let home = executor.run("pwd", &[])?;
        let path = format!("{home}/.local/share/sshpod/synced/{name}-{provider}.{token}");
        insert_target(config, name, provider, &path);
        let target = config
            .workspaces
            .get_mut(name)
            .and_then(|w| w.targets.get_mut(provider))
            .context("sync binding missing")?;
        target.sync_from = Some(source.to_owned());
        target.sync_pending = Some(token.clone());
        // Persist the private destination before the first remote mutation so
        // even a disconnect after mkdir reuses the same allocation on retry.
        store.save(config)?;
        (path, token)
    };
    executor.run(
        "sh",
        &[
            "-ec".into(),
            INITIALIZE.into(),
            "sshpod-init".into(),
            name.into(),
            provider.into(),
            token,
            path.clone(),
        ],
    )?;
    Ok(path)
}

// Only initialize the private reserved location. A marker allows retries
// after git init started, without adopting repositories found at that path.
const INITIALIZE: &str = r#"
umask 077
parent="$(pwd)/.local/share/sshpod/synced"
path="$parent/$1-$2.$3"
test "$path" = "$4" && test "$(realpath -m -- "$path")" = "$path" || { echo 'sync destination moved' >&2; exit 1; }
command -v git >/dev/null || { echo 'install Git on the SSH provider before syncing' >&2; exit 1; }
mkdir -p -- "$path"
cd "$path"
marker=".sshpod-initializing-$3"
if test ! -e "$marker"; then
    contents=$(find . -mindepth 1 -maxdepth 1 -printf x -quit)
    if test -n "$contents"; then
        test -d .git && test ! -L .git && test "$(git config --local --get sshpod.syncid)" = "$3" || { echo 'reserved sync directory already contains unrelated data' >&2; exit 1; }
        exit 0
    fi
    mkdir -- "$marker"
fi
test -d "$marker" && test ! -L "$marker" && test ! -L .git || { echo 'sync initialization marker changed' >&2; exit 1; }
git init --quiet --template= -b sshpod-sync -- .
git config --local sshpod.workspace "$1"
git config --local sshpod.provider "$2"
git config --local sshpod.syncid "$3"
rmdir -- "$marker"
"#;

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
    // A nested repository can replace a previously tracked remote directory
    // with a gitlink. Include only ordinary files and symbolic links.
    let nested = checked(
        git().args(["submodule", "status", "--cached"]),
        "inspect snapshot gitlinks; exclude nested repositories using the project's .gitignore",
    )?;
    ensure!(
        nested.is_empty(),
        "sync does not support gitlinks; exclude nested repositories using the project's .gitignore"
    );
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
if test "$head" != "$base"; then
    test -n "$head" && test "$head" = "$ready" || { echo 'remote checkout has independent commits' >&2; exit 1; }
    g update-ref refs/sshpod/base "$head" "$base"
fi
# Older sshpod snapshots could contain gitlinks. Refuse to replace such a
# directory when applying a new snapshot, even if its index is clean.
nested=$(g submodule status --cached) || { echo 'cannot inspect remote gitlinks; preserve the checkout and sync into a new workspace' >&2; exit 1; }
test -z "$nested" || { echo 'remote checkout contains gitlinks; preserve it and sync into a new workspace' >&2; exit 1; }
g diff --quiet && g diff --cached --quiet || { echo 'remote checkout has staged or unstaged edits' >&2; exit 1; }
export GIT_AUTHOR_NAME=sshpod GIT_COMMITTER_NAME=sshpod
export GIT_AUTHOR_EMAIL=snapshot@sshpod.invalid GIT_COMMITTER_EMAIL=snapshot@sshpod.invalid
if test -z "$head"; then
    # On an unborn branch Git's merge can overwrite ignored files even with
    # --no-overwrite-ignore. Create the empty baseline without a checkout.
    empty=$(g mktree </dev/null)
    head=$(g commit-tree --no-gpg-sign "$empty" -m 'Initialize sync checkout')
    g update-ref --stdin <<EOF
create refs/heads/sshpod-sync $head
create refs/sshpod/base $head
EOF
fi
tree=$(g rev-parse --verify "$2^{tree}")
if test "$(g rev-parse "$head^{tree}")" = "$tree"; then exit 0; fi
next=$(g commit-tree --no-gpg-sign "$tree" -p "$head" -m 'Sync workspace snapshot')
g update-ref refs/sshpod/ready "$next"
g -c merge.autoStash=false merge --quiet --ff-only --no-overwrite-ignore "$next"
g update-ref refs/sshpod/base "$next"
"#;
