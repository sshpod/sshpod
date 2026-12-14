//! One provider shell owns the private inputs from creation through build.
use super::{BuildConfig, FeaturePlan, MetadataPolicy, installation_account, metadata};
use crate::provider::Executor;
use anyhow::{Context, Result, ensure};
use std::time::Duration;

// Paths and checksums are positional data. The working directory pins each
// Feature after resolution; physical containment is checked again after cd.
// Copying '.' with -P prevents intermediate-path substitution and never follows
// links within the tree; hard links are preserved because the checksum records
// them. Only the staged tree is hashed and used by the builder.
//
// This shell is the only process that touches its private directory, which it
// creates mode 0700 in sticky /tmp, so no other process reopens a path that a
// replacement tree could occupy after the owner exits. Its stdin stays open
// through the build: EOF, the only cancellation that crosses SSH, makes the
// watcher signal the owner. The builder runs as a background job because a
// shell defers traps while a foreground child runs.
//
// The builder leads its own session, so the owner can escalate from TERM to
// KILL for the builder's whole group without killing itself before its EXIT
// cleanup. A guardian in that group holds the read end of a FIFO whose only
// writer is the owner: if the owner dies without cleanup, even by SIGKILL, the
// guardian reads EOF and kills the group. The guardian ignores the signals that
// cancellation sends to the group, so it still protects the escalation window
// and keeps the group ID allocated until the owner's final KILL, so the ID
// cannot be reused in the meantime.
// The owner's grace period must stay shorter than the client's in
// `Conversation`, which otherwise kills a local owner before its cleanup.
// Frozen mode fails rather than update the staged lockfile, and the copy is
// verified again afterwards.
const STAGE_AND_BUILD: &str = r#"set -euC
umask 077
dir=$(mktemp -d /tmp/sshpod-feature.XXXXXXXXXX)
watcher=
builder=
trap 'if [ -n "$watcher" ]; then kill "$watcher" 2>/dev/null || :; fi; if [ -n "$builder" ]; then kill -s KILL -- "-$builder" 2>/dev/null || :; fi; rm -rf -- "$dir"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
podman=$1; root=$2; source=$3; lock=$4; lock_hash=$5; hash_script=$6; shift 6
# Physical paths are compared with a physical root, as in the tree checksum.
root=$(realpath -e -- "$root")
config_dir=$dir/project/.devcontainer
mkdir -p -- "$config_dir"
IFS= read -r config
printf '%s' "$config" > "$config_dir/devcontainer.json"
while [ "$#" -gt 0 ]; do
    reference=$1; expected=$2; manifest=$3; shift 3
    target=$config_dir/$reference
    mkdir -p -- "$target"
    (
        resolved=$(realpath -e -- "$source/$reference")
        cd -- "$resolved"
        physical=$(pwd -P)
        case "$physical/" in "$root/"?*/) ;; *) exit 1 ;; esac
        cp --preserve=mode,links -RP -- . "$target/"
    )
    actual=$(bash -c "$hash_script" bash "$config_dir" "$target")
    test "${actual%% *}" = "$expected"
    actual=$(sha256sum < "$target/devcontainer-feature.json")
    test "${actual%% *}" = "$manifest"
done
test -n "$lock_hash"
cp -P -- "$lock" "$config_dir/devcontainer-lock.json"
test ! -L "$config_dir/devcontainer-lock.json"
actual=$(sha256sum < "$config_dir/devcontainer-lock.json")
test "${actual%% *}" = "$lock_hash"

tag=localhost/sshpod-feature-$(printf '%s' "${dir##*.}" | tr '[:upper:]' '[:lower:]'):build
if "$podman" image exists "$tag" >/dev/null 2>&1; then exit 1; else test "$?" = 1; fi
printf '%s\n' "$dir"
# EOF (including client interruption) exits under the cleanup trap.
IFS= read -r decision
test "$decision" = build
export TMPDIR="$dir"
exec 3<&0
(IFS= read -r _ <&3 || :; kill -TERM "$$") </dev/null >/dev/null 2>&1 &
watcher=$!
mkfifo -m 600 -- "$dir/owner"
exec 4<>"$dir/owner"
# Each poll of a running builder lets the shell reap it once it exits.
cancel() {
    trap '' HUP INT TERM
    if [ -n "$builder" ]; then
        kill -s TERM -- "-$builder" 2>/dev/null || :
        polls=0
        while [ "$polls" -lt 50 ] && kill -0 "$builder" 2>/dev/null; do
            sleep 0.1
            polls=$((polls + 1))
        done
    fi
    exit "$1"
}
trap 'cancel 129' HUP
trap 'cancel 130' INT
trap 'cancel 143' TERM
# Both launchers exec in place so $! is the builder's process-group ID.
if command -v setsid >/dev/null; then
    set -- setsid
else
    set -- perl -MPOSIX -e 'my $sid = POSIX::setsid(); defined($sid) && $sid >= 0 or die "setsid: $!"; exec { $ARGV[0] } @ARGV or die "exec: $!"' --
fi
"$@" sh -c '(trap "" HUP INT TERM; IFS= read -r _ || :; kill -s KILL 0) <&4 >/dev/null 2>&1 & exec 4<&-; exec "$@"' sh \
    devcontainer build --docker-path "$podman" --workspace-folder "$dir/project" --image-name "$tag" --oci-auth-hardening --frozen-lockfile \
    3<&- 4<"$dir/owner" </dev/null >/dev/null 2>&1 &
builder=$!
wait "$builder"
actual=$(sha256sum < "$config_dir/devcontainer-lock.json")
test "${actual%% *}" = "$lock_hash"
"#;

const STAGING_TIMEOUT: Duration = Duration::from_secs(60);
/// The whole build, including base layers and Feature downloads. When it
/// expires the owner stops the builder and removes its private state.
const BUILD_TIMEOUT: Duration = Duration::from_secs(900);

impl FeaturePlan<'_> {
    /// Build and verify the image, then name it `private_tag` before the
    /// temporary build tag is removed, so the image is never left unnamed.
    pub(super) fn build_with_policy(
        &self,
        executor: &Executor,
        image: &str,
        policy: MetadataPolicy<'_>,
        inputs: &super::inputs::Verified,
        private_tag: &str,
    ) -> Result<(String, String)> {
        let config = BuildConfig {
            image,
            features: &self.declarations,
            override_feature_install_order: self.order,
            remote_user: Some(installation_account(policy.remote_user)),
            container_user: Some(installation_account(policy.container_user)),
            customizations: None,
        };
        let mut args = vec![
            "-c".into(),
            STAGE_AND_BUILD.into(),
            "sh".into(),
            executor.provider().podman().into_owned(),
            self.feature_root.clone(),
            self.directory.clone(),
            self.lock_path.clone(),
            self.lock_digest.clone().unwrap_or_default(),
            super::HASH_TREE.into(),
        ];
        for (reference, hash) in &self.local_inputs {
            args.extend([
                reference.clone(),
                hash.clone(),
                inputs
                    .manifests
                    .get(reference)
                    .context("missing local Feature manifest")?
                    .clone(),
            ]);
        }
        let mut process = executor.private_conversation("sh", &args)?;
        let mut bytes = serde_json::to_vec(&config)?;
        bytes.push(b'\n');
        let dir = process.ready(&bytes, STAGING_TIMEOUT)?;
        let token = dir
            .strip_prefix("/tmp/sshpod-feature.")
            .filter(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .context("invalid provider temporary directory")?;
        let tag = format!(
            "localhost/sshpod-feature-{}:build",
            token.to_ascii_lowercase()
        );
        let result = (|| {
            ensure!(
                process
                    .finish(crate::podman::time_limit(BUILD_TIMEOUT))?
                    .success(),
                "Dev Container Feature build failed; output withheld; check registry access, Feature options, lockfile and install script"
            );
            let built = inspect_built(executor, &tag, policy, &inputs.installed)?;
            crate::podman::tag_feature_image(executor, &built.0, private_tag)?;
            Ok(built)
        })();
        // Closing the handshake first lets the owner remove all private input.
        drop(process);
        let cleanup = crate::podman::remove_feature_tag(executor, &tag);
        match (result, cleanup) {
            (Err(build), Err(cleanup)) => Err(build.context(format!(
                "removing temporary Feature tag also failed: {cleanup:#}"
            ))),
            (Ok(image), Ok(_)) => Ok(image),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }
}

fn inspect_built(
    executor: &Executor,
    tag: &str,
    policy: MetadataPolicy<'_>,
    inputs: &super::inputs::InstalledInputs,
) -> Result<(String, String)> {
    let (id, label, user) = crate::podman::inspect_compose_image(executor, tag)
        .context(crate::podman::ComposeFeatureError::BuiltInspection)?;
    let default_user = |user: &str| {
        if user.is_empty() {
            "root".to_owned()
        } else {
            user.to_owned()
        }
    };
    ensure!(
        default_user(&user) == default_user(policy.image_user),
        "Feature build changed the image process user"
    );
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid Feature image ID"
    );
    let label = label.context("missing devcontainer.metadata in Feature image")?;
    metadata::check(
        &label,
        policy.inherited,
        inputs,
        (
            installation_account(policy.container_user),
            installation_account(policy.remote_user),
        ),
    )?;
    Ok((id, user))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::join_path;
    use std::{
        fs,
        io::Write,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
    };
    // The process-group and FIFO tests below run only on Linux, so their
    // helpers and imports exist only there.
    #[cfg(target_os = "linux")]
    use crate::provider::{Conversation, probe::ProcessGroup};
    #[cfg(target_os = "linux")]
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        fd::OwnedFd,
        fs::{Mode, OFlags},
        io::Errno,
    };
    use sha2::{Digest, Sha256};
    #[cfg(target_os = "linux")]
    use std::{os::unix::fs::PermissionsExt, path::Path, time::Instant};

    #[cfg(target_os = "linux")]
    fn temporary_directory() -> Result<String> {
        let output = Command::new("mktemp").arg("-d").output()?;
        ensure!(output.status.success(), "test directory");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn sha256(bytes: &[u8]) -> Result<String> {
        crate::workspace::plan::hex_digest("", &Sha256::digest(bytes))
    }

    #[cfg(target_os = "linux")]
    fn executable(path: &str, contents: &str) -> Result<()> {
        fs::write(path, contents)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Give the build owner exactly one session launcher on its PATH.
    #[cfg(target_os = "linux")]
    fn builder_bin(root: &str, launcher: &str) -> Result<String> {
        let bin = join_path(root, "bin");
        fs::create_dir(&bin)?;
        let path = std::env::var_os("PATH").context("test PATH")?;
        for name in [
            launcher,
            "sh",
            "mktemp",
            "mkdir",
            "realpath",
            "cp",
            "sha256sum",
            "tr",
            "mkfifo",
            "sleep",
            "touch",
            "rm",
            "false",
        ] {
            let program = std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|program| program.is_file())
                .with_context(|| format!("test needs {name}"))?;
            std::os::unix::fs::symlink(program, join_path(&bin, name))?;
        }
        Ok(bin)
    }

    #[cfg(target_os = "linux")]
    /// The provider owner for `root`, with an empty lockfile and `features`
    /// given as reference, tree checksum and manifest checksum triples.
    fn owner(
        script: &str,
        root: &str,
        path: &str,
        features: &[String],
        group: ProcessGroup,
    ) -> Result<Conversation> {
        let lock = join_path(root, "devcontainer-lock.json");
        fs::write(&lock, "{}")?;
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                script,
                "sh",
                "false",
                root,
                root,
                &lock,
                &sha256(b"{}")?,
                super::super::HASH_TREE,
            ])
            .args(features)
            .env("PATH", path)
            .env("RECORD", join_path(root, "owner"));
        Conversation::start(command, group)
    }

    /// A FIFO named `name` that a fake builder or owner writes to; it reads EOF
    /// once every writer has exited.
    #[cfg(target_os = "linux")]
    fn liveness(root: &str, name: &str) -> Result<(String, OwnedFd)> {
        let fifo = join_path(root, name);
        ensure!(
            Command::new("mkfifo").arg(&fifo).status()?.success(),
            "fifo"
        );
        let alive = rustix::fs::open(
            fifo.as_str(),
            OFlags::RDONLY | OFlags::NONBLOCK,
            Mode::empty(),
        )?;
        Ok((fifo, alive))
    }

    /// Read from a FIFO until `expected` bytes arrive, or until EOF when every
    /// writer has closed it.
    #[cfg(target_os = "linux")]
    fn drain(fifo: &OwnedFd, expected: Option<usize>) -> Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut received = Vec::new();
        while expected.is_none_or(|expected| received.len() < expected) {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("FIFO deadline")?;
            let mut fds = [PollFd::new(fifo, PollFlags::IN)];
            poll(&mut fds, Some(&Timespec::try_from(remaining)?))?;
            let mut buffer = [0; 64];
            match rustix::io::read(fifo, &mut buffer) {
                Ok(0) if expected.is_none() => break,
                Ok(read) => received.extend(buffer.get(..read).unwrap_or_default()),
                Err(Errno::AGAIN | Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(received)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_during_an_active_build_stops_the_builder_tree_and_removes_private_state()
    -> Result<()> {
        check_active_build_cancellation("setsid")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn perl_launcher_stops_the_builder_tree_and_removes_private_state() -> Result<()> {
        check_active_build_cancellation("perl")
    }

    #[cfg(target_os = "linux")]
    fn check_active_build_cancellation(launcher: &str) -> Result<()> {
        // The Inherited case shares the test's process group, as an SSH owner
        // shares no group with the client: only EOF reaches it.
        for (group, ignores_term) in [
            (ProcessGroup::Isolated, false),
            (ProcessGroup::Isolated, true),
            (ProcessGroup::Inherited, true),
        ] {
            let root = temporary_directory()?;
            let bin = builder_bin(&root, launcher)?;
            let (fifo, alive) = liveness(&root, "alive")?;
            let late = join_path(&root, "late-tag");
            let ignore = if ignores_term { "trap '' TERM\n" } else { "" };
            // The builder and its child keep the FIFO open for as long as they live.
            executable(
                &join_path(&bin, "devcontainer"),
                &format!(
                    "#!/bin/sh\n{ignore}exec 9>'{fifo}'\nprintf started >&9\nsleep 30\ntouch '{late}'\n"
                ),
            )?;
            let mut owner = owner(STAGE_AND_BUILD, &root, &bin, &[], group)?;
            let dir = owner.ready(b"{}\n", Duration::from_secs(30))?;
            assert!(owner.finish(Duration::from_secs(1)).is_err());
            assert_eq!(drain(&alive, Some(7))?, b"started");
            let start = Instant::now();
            drop(owner);
            // The owner escalated to KILL and cleaned up before the client's grace.
            assert!(start.elapsed() < Duration::from_secs(9), "{ignores_term}");
            assert!(!Path::new(&dir).exists(), "{dir}");
            drain(&alive, None)?;
            assert!(!Path::new(&late).exists());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_owner_killed_mid_build_leaves_no_running_builder() -> Result<()> {
        check_killed_owner("setsid")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn perl_launcher_leaves_no_running_builder_when_owner_is_killed() -> Result<()> {
        check_killed_owner("perl")
    }

    #[cfg(target_os = "linux")]
    fn check_killed_owner(launcher: &str) -> Result<()> {
        // With `cancelling`, the owner dies after it has sent TERM to the
        // builder's group and while it waits to escalate.
        for (group, cancelling) in [
            (ProcessGroup::Isolated, false),
            (ProcessGroup::Inherited, false),
            (ProcessGroup::Isolated, true),
            (ProcessGroup::Inherited, true),
        ] {
            let root = temporary_directory()?;
            let bin = builder_bin(&root, launcher)?;
            let (fifo, alive) = liveness(&root, "alive")?;
            let (marker, cancelled) = liveness(&root, "cancelling")?;
            let late = join_path(&root, "late-tag");
            executable(
                &join_path(&bin, "devcontainer"),
                &format!(
                    "#!/bin/sh\ntrap '' TERM\nexec 9>'{fifo}'\nprintf started >&9\nsleep 30\ntouch '{late}'\n"
                ),
            )?;
            let term = "kill -s TERM -- \"-$builder\" 2>/dev/null || :";
            ensure!(STAGE_AND_BUILD.contains(term), "cancel sends TERM");
            let script = STAGE_AND_BUILD
                .replace("umask 077", "umask 077\nprintf '%s' \"$$\" > \"$RECORD\"")
                .replace(term, &format!("{term}\nprintf cancelling > '{marker}'"));
            let mut owner = owner(&script, &root, &bin, &[], group)?;
            let dir = owner.ready(b"{}\n", Duration::from_secs(30))?;
            assert!(owner.finish(Duration::from_secs(1)).is_err());
            assert_eq!(drain(&alive, Some(7))?, b"started");
            // Closing the input starts the owner's cancellation; the drop
            // returns once the owner has exited.
            let (closer, owner) = if cancelling {
                let closer = std::thread::spawn(move || drop(owner));
                assert_eq!(drain(&cancelled, Some(10))?, b"cancelling");
                (Some(closer), None)
            } else {
                (None, Some(owner))
            };
            let pid = fs::read_to_string(join_path(&root, "owner"))?.parse()?;
            rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid).context("owner pid")?,
                rustix::process::Signal::KILL,
            )?;
            // The guardian stops the builder without help from the client.
            drain(&alive, None)?;
            assert!(!Path::new(&late).exists());
            if let Some(closer) = closer {
                closer
                    .join()
                    .map_err(|_| anyhow::anyhow!("closing the owner panicked"))?;
            }
            drop(owner);
            // SIGKILL leaves no chance for the owner's own cleanup.
            fs::remove_dir_all(dir)?;
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_workspace_behind_a_symlinked_parent_stages_its_local_features() -> Result<()> {
        let base = temporary_directory()?;
        let real = join_path(&base, "real");
        let workspace = join_path(&real, "workspace");
        let feature = join_path(&workspace, "local");
        fs::create_dir_all(&feature)?;
        let manifest = br#"{"id":"local"}"#;
        fs::write(join_path(&feature, "devcontainer-feature.json"), manifest)?;
        fs::write(join_path(&feature, "install.sh"), "exit 0\n")?;
        std::os::unix::fs::symlink(&real, join_path(&base, "link"))?;
        let root = join_path(&base, "link/workspace");
        let hash = Command::new("bash")
            .args(["-c", super::super::HASH_TREE, "bash", &root, &feature])
            .output()?;
        ensure!(hash.status.success(), "hash the source Feature");
        let tree = String::from_utf8(hash.stdout)?
            .split_whitespace()
            .next()
            .context("tree checksum")?
            .to_owned();
        let features = ["./local".to_owned(), tree, sha256(manifest)?];
        let mut owner = owner(
            STAGE_AND_BUILD,
            &root,
            &std::env::var("PATH")?,
            &features,
            ProcessGroup::Isolated,
        )?;
        let dir = owner.ready(b"{}\n", Duration::from_secs(30))?;
        assert!(Path::new(&join_path(&dir, "project/.devcontainer/local/install.sh")).exists());
        drop(owner);
        assert!(!Path::new(&dir).exists());
        fs::remove_dir_all(base)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replacement_directory_after_owner_loss_is_never_used() -> Result<()> {
        check_replacement_directory("setsid")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn perl_launcher_never_uses_a_replacement_directory_after_owner_loss() -> Result<()> {
        check_replacement_directory("perl")
    }

    #[cfg(target_os = "linux")]
    fn check_replacement_directory(launcher: &str) -> Result<()> {
        let root = temporary_directory()?;
        let bin = builder_bin(&root, launcher)?;
        let ran = join_path(&root, "builder-ran");
        executable(
            &join_path(&bin, "devcontainer"),
            &format!("#!/bin/sh\ntouch '{ran}'\n"),
        )?;
        let script =
            STAGE_AND_BUILD.replace("umask 077", "umask 077\nprintf '%s' \"$$\" > \"$RECORD\"");
        let mut owner = owner(&script, &root, &bin, &[], ProcessGroup::Isolated)?;
        let dir = owner.ready(b"{}\n", Duration::from_secs(30))?;
        let pid = fs::read_to_string(join_path(&root, "owner"))?.parse()?;
        // The owner dies without cleanup and another user claims its path.
        rustix::process::kill_process_group(
            rustix::process::Pid::from_raw(pid).context("owner pid")?,
            rustix::process::Signal::KILL,
        )?;
        fs::remove_dir_all(&dir)?;
        let replacement = join_path(&dir, "project/.devcontainer");
        fs::create_dir_all(&replacement)?;
        for name in ["devcontainer.json", "devcontainer-lock.json"] {
            fs::write(join_path(&replacement, name), "sentinel")?;
        }
        let result = owner.finish(Duration::from_secs(5));
        assert!(!matches!(result, Ok(status) if status.success()));
        drop(owner);
        for name in ["devcontainer.json", "devcontainer-lock.json"] {
            assert_eq!(
                fs::read_to_string(join_path(&replacement, name))?,
                "sentinel"
            );
        }
        assert!(!Path::new(&ran).exists());
        fs::remove_dir_all(dir)?;
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hard_linked_local_feature_files_pass_the_staged_checksum() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let root = temporary_directory()?;
        let feature = join_path(&root, "local");
        fs::create_dir(&feature)?;
        let manifest = br#"{"id":"local"}"#;
        fs::write(join_path(&feature, "devcontainer-feature.json"), manifest)?;
        fs::write(join_path(&feature, "install.sh"), "exit 0\n")?;
        fs::hard_link(
            join_path(&feature, "install.sh"),
            join_path(&feature, "linked.sh"),
        )?;
        let hash = Command::new("bash")
            .args(["-c", super::super::HASH_TREE, "bash", &root, &feature])
            .output()?;
        ensure!(hash.status.success(), "hash the source Feature");
        let tree = String::from_utf8(hash.stdout)?
            .split_whitespace()
            .next()
            .context("tree checksum")?
            .to_owned();
        let features = ["./local".to_owned(), tree, sha256(manifest)?];
        let mut owner = owner(
            STAGE_AND_BUILD,
            &root,
            &std::env::var("PATH")?,
            &features,
            ProcessGroup::Isolated,
        )?;
        let dir = owner.ready(b"{}\n", Duration::from_secs(30))?;
        let staged = join_path(&dir, "project/.devcontainer/local");
        assert_eq!(
            fs::metadata(join_path(&staged, "install.sh"))?.ino(),
            fs::metadata(join_path(&staged, "linked.sh"))?.ino()
        );
        drop(owner);
        assert!(!Path::new(&dir).exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn interruption_after_copy_removes_the_owned_directory() -> Result<()> {
        let output = Command::new("mktemp").arg("-d").output()?;
        ensure!(output.status.success(), "test directory");
        let root = String::from_utf8(output.stdout)?.trim().to_owned();
        let feature = join_path(&root, "local");
        fs::create_dir(&feature)?;
        fs::write(join_path(&feature, "install.sh"), "exit 0\n")?;
        fs::write(join_path(&feature, "devcontainer-feature.json"), "{}")?;
        let signals = [("HUP", 129), ("INT", 130), ("TERM", 143)];
        for (signal, code) in signals {
            let script = STAGE_AND_BUILD
                .replace(
                    "trap 'exit 143' TERM",
                    "trap 'exit 143' TERM\nprintf '%s' \"$dir\" > \"$RECORD\"",
                )
                .replace(
                    "cp --preserve=mode,links -RP -- . \"$target/\"",
                    &format!("cp --preserve=mode,links -RP -- . \"$target/\"\nkill -{signal} $$"),
                );
            let record = join_path(&root, "record");
            let mut child = Command::new("sh")
                .args([
                    "-c",
                    &script,
                    "sh",
                    "false",
                    &root,
                    &root,
                    "",
                    "",
                    super::super::HASH_TREE,
                    "./local",
                    "unused",
                    "unused",
                ])
                .env("RECORD", &record)
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            child
                .stdin
                .take()
                .context("test stdin")?
                .write_all(b"{}\n")?;
            let status = child.wait()?;
            assert_eq!(status.code(), Some(code), "{signal}");
            let dir = fs::read_to_string(&record)?;
            assert!(!std::path::Path::new(&dir).exists(), "{signal}: {dir}");
            fs::remove_file(record)?;
        }
        let lock = join_path(&root, "devcontainer-lock.json");
        fs::write(&lock, "{}")?;
        let hash = sha256(b"{}")?;
        for (signal, code) in signals {
            for checkpoint in ["IFS= read -r config", r#""$@" sh -c"#] {
                let script = STAGE_AND_BUILD.replace(
                    checkpoint,
                    &format!("printf '%s' \"$dir\" > \"$RECORD\"\nkill -{signal} $$\n{checkpoint}"),
                );
                let record = join_path(&root, "record");
                let mut child = Command::new("sh")
                    .args([
                        "-c",
                        &script,
                        "sh",
                        "false",
                        &root,
                        &root,
                        &lock,
                        &hash,
                        super::super::HASH_TREE,
                    ])
                    .env("RECORD", &record)
                    .process_group(0)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                // A signal before reading may close the pipe before this write.
                let mut input = child.stdin.take().context("test stdin")?;
                let sent = input.write_all(b"{}\nbuild\n");
                let status = child.wait()?;
                if checkpoint != "IFS= read -r config" {
                    sent?;
                }
                assert_eq!(status.code(), Some(code), "{signal} at {checkpoint}");
                assert!(!std::path::Path::new(&fs::read_to_string(&record)?).exists());
                fs::remove_file(record)?;
            }
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
