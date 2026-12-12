//! Deliver private file contents to a provider command without putting them in
//! process arguments or in the command's environment.

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use command_fds::CommandFdExt;

/// Upper bound for contents sent on an SSH provider's stdin.
const REMOTE_LIMIT: usize = 1024 * 1024;

/// Runs on an SSH provider as `sh -c WRAPPER sshpod SIZE OPTION AT PROGRAM
/// ARGS...`. It stores stdin in a private directory, checks its size, and runs
/// the program with `OPTION PATH` inserted before argument `AT`. The payload is
/// never sourced, evaluated, or exported, and every argument stays quoted by
/// the transport. It needs only sh, mktemp, cat, wc, kill, and rm.
///
/// `cat` and the program run asynchronously so that a signal sent only to the
/// wrapper is handled at once: a shell defers traps until a foreground child
/// exits, which would keep the file for as long as a stalled transfer or a
/// hung Podman runs. POSIX lets a shell replace an async list's stdin with
/// /dev/null before its own redirections (dash does), so descriptor 3 keeps
/// the original stdin for both stages. Every trap is installed before
/// `mktemp`, and `$d` stays empty until the directory exists. The signal traps
/// remove the directory first, so a stage that ignores the signal cannot keep
/// the file alive, then forward the signal to the running stage, wait for it,
/// and exit 128 + signal, so Podman never starts after a signal during
/// reception; the EXIT trap removes the directory and keeps the exit status.
/// `$!` is empty until `cat` starts and is set before any trap can run
/// afterwards. An async child of a non-interactive shell ignores INT, so INT
/// is forwarded as TERM.
const REMOTE_WRAPPER: &str = r#"set +x
umask 077
size=$1 option=$2 at=$3
shift 3
exec 3<&0
d=
trap 'status=$?; [ -n "$d" ] && rm -rf "$d"; exit "$status"' EXIT
stop() {
    [ -z "$d" ] || rm -rf "$d"
    if [ -n "$!" ]; then
        kill -"$1" "$!" 2>/dev/null
        wait "$!"
    fi
    exit "$2"
}
trap 'stop HUP 129' HUP
trap 'stop TERM 130' INT
trap 'stop TERM 143' TERM
# Reserve 124 for wrapper setup, distinct from Podman's refusal status 125.
d=$(mktemp -d) || exit 124
cat >"$d/env" <&3 3<&- &
wait "$!" || exit 124
if ! [ $(wc -c <"$d/env") -eq "$size" ] 2>/dev/null; then
    printf '%s\n' 'sshpod: the private environment did not arrive intact; Podman was not started' >&2
    exit 124
fi
i=0
for arg do
    shift
    if [ "$i" -eq "$at" ]; then set -- "$@" "$option" "$d/env"; fi
    set -- "$@" "$arg"
    i=$((i + 1))
done
if [ "$i" -eq "$at" ]; then set -- "$@" "$option" "$d/env"; fi
"$@" <&3 3<&- &
wait "$!"
"#;

/// A read-only, unlinked file that stays close-on-exec in the parent.
pub(super) struct Inherited(File);

impl Inherited {
    /// Transfer ownership to a command that will be spawned, never exec'd in
    /// the parent. Only that child's pre-exec setup clears close-on-exec.
    /// A spawn mutex cannot protect against unrelated library callers' forks.
    pub(super) fn attach(self, command: &mut Command) {
        command.preserved_fds(vec![self.0.into()]);
    }
}

/// Contents whose private path is inserted as `option PATH` before argument
/// `at`. Deliberately not `Debug`: the contents are secret.
#[derive(Clone, Copy)]
pub(crate) struct PrivateFile<'a> {
    pub(crate) option: &'static str,
    pub(crate) at: usize,
    pub(crate) contents: &'a [u8],
}

/// Whether contents of `len` bytes can travel on an SSH provider's stdin.
pub(super) const fn fits_remote(len: usize) -> bool {
    len <= REMOTE_LIMIT
}

impl PrivateFile<'_> {
    /// Arguments for a local command that reads the contents through an
    /// unlinked descriptor as `/dev/fd/N`. Attach the file only to its command.
    pub(super) fn inherited(&self, args: &[String]) -> Result<(Vec<String>, Inherited)> {
        let file = unlinked_file(self.contents)?;
        let args = self.arguments(args, &format!("/dev/fd/{}", file.as_raw_fd()))?;
        Ok((args, Inherited(file)))
    }

    fn arguments(&self, args: &[String], path: &str) -> Result<Vec<String>> {
        let (before, after) = args
            .split_at_checked(self.at)
            .context("internal error: private file position is outside the arguments")?;
        let mut result = Vec::with_capacity(args.len() + 2);
        result.extend_from_slice(before);
        result.extend([self.option.to_owned(), path.to_owned()]);
        result.extend_from_slice(after);
        Ok(result)
    }

    /// Arguments for `sh` on an SSH provider; the contents travel on stdin.
    pub(super) fn remote_arguments(&self, program: &str, args: &[String]) -> Result<Vec<String>> {
        ensure!(
            fits_remote(self.contents.len()),
            "the environment for this command exceeds 1 MiB; shorten remoteEnv, containerEnv, or session environment values"
        );
        ensure!(
            self.at <= args.len(),
            "internal error: private file position is outside the arguments"
        );
        let mut result = Vec::with_capacity(args.len() + 7);
        result.extend([
            "-c".to_owned(),
            REMOTE_WRAPPER.to_owned(),
            "sshpod".to_owned(),
            self.contents.len().to_string(),
            self.option.to_owned(),
            // The wrapper counts the program as argument zero.
            (self.at + 1).to_string(),
            program.to_owned(),
        ]);
        result.extend_from_slice(args);
        Ok(result)
    }
}

/// Write `contents` to a 0600 file created exclusively in a fresh 0700
/// directory with a random name, restrict it to 0400, reopen it read-only, then remove the
/// directory at once, so nothing named exists while Podman runs and nothing
/// is left if sshpod is killed. The returned descriptor reads from the start
/// and still has close-on-exec set.
fn unlinked_file(contents: &[u8]) -> Result<File> {
    let directory = PrivateDirectory::create()?;
    let path = directory.0.join("env");
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .context("cannot create a private environment file")?;
    writer
        .write_all(contents)
        .context("cannot write the private environment file")?;
    // Contents are complete; neither the backing inode nor the inherited
    // descriptor needs write permission while the command reads it.
    writer
        .set_permissions(fs::Permissions::from_mode(0o400))
        .context("cannot make the private environment file read-only")?;
    // The directory is private to this user, so the path cannot be replaced.
    let reader = File::open(&path).context("cannot reopen the private environment file")?;
    fs::remove_dir_all(&directory.0).context("cannot remove the private environment file")?;
    Ok(reader)
}

struct PrivateDirectory(PathBuf);

impl PrivateDirectory {
    fn create() -> Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let state = RandomState::new();
        let mut attempt = 0_u8;
        loop {
            let name = format!(
                "sshpod-{:016x}{:016x}",
                state.hash_one((std::process::id(), attempt, 0_u8)),
                state.hash_one((attempt, 1_u8))
            );
            let path = base.join(name);
            // mkdir is exclusive and never follows a planted symlink.
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot create a private directory in {}", base.display())
                    });
                }
            }
        }
    }
}

impl Drop for PrivateDirectory {
    fn drop(&mut self) {
        // Removes the file if writing it failed. Best effort: drop cannot
        // report failure, and an already removed directory is the normal case.
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::{
                fs::{MetadataExt, PermissionsExt},
                process::CommandExt,
            },
        },
        path::Path,
        process::{Child, Command, ExitStatus, Stdio},
        sync::mpsc,
        thread,
        time::Duration,
    };

    use anyhow::{Context, Result, ensure};
    use rustix::process::{Signal, kill_process, kill_process_group, test_kill_process};

    use super::{PrivateFile, REMOTE_WRAPPER};

    const SECRET: &str = "TOKEN=sentinel-value-7f3a\n";

    fn private(contents: &[u8], at: usize) -> PrivateFile<'_> {
        PrivateFile {
            option: "--env-file",
            at,
            contents,
        }
    }

    #[test]
    fn inherited_descriptor_is_private_and_leaves_nothing_on_disk() -> Result<()> {
        let args = ["run".to_owned(), "image".to_owned()];
        let (args, file) = private(SECRET.as_bytes(), 1).inherited(&args)?;
        let path = args.get(2).context("missing path")?;
        assert_eq!(args.get(1).map(String::as_str), Some("--env-file"));
        assert!(path.starts_with("/dev/fd/"));
        let metadata = fs::metadata(path)?;
        assert_eq!(metadata.nlink(), 0);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o400);
        // macOS /dev/fd metadata describes descriptor access, so also check
        // the backing inode directly on every platform.
        assert_eq!(file.0.metadata()?.permissions().mode() & 0o777, 0o400);
        assert!(rustix::io::fcntl_getfd(&file.0)?.contains(rustix::io::FdFlags::CLOEXEC));
        // The descriptor Podman inherits cannot modify the file.
        let mut copy = fs::File::from(file.0.as_fd().try_clone_to_owned()?);
        assert!(copy.write_all(b"x").is_err());
        let mut contents = String::new();
        fs::File::open(path)?.read_to_string(&mut contents)?;
        assert_eq!(contents, SECRET);
        Ok(())
    }

    #[test]
    fn only_the_selected_child_inherits_a_private_descriptor() -> Result<()> {
        let (args, file) = private(SECRET.as_bytes(), 0).inherited(&[])?;
        let path = args.get(1).context("missing path")?;
        let fd = file.0.as_raw_fd();
        let mut intended = Command::new("cat");
        intended.arg(path);
        file.attach(&mut intended);
        // This spawn deliberately bypasses the provider executor. Holding a
        // prepared command must never grant another child access to its file.
        let unrelated = Command::new("sh")
            .args(["-c", "test ! -e \"$1\"", "sh", path])
            .status()?;
        assert!(unrelated.success(), "unrelated child inherited fd {fd}");
        let output = intended.output()?;
        assert!(output.status.success());
        assert_eq!(output.stdout, SECRET.as_bytes());
        // Spawning must not have cleared the parent's descriptor flag either.
        assert!(
            Command::new("sh")
                .args(["-c", "test ! -e \"$1\"", "sh", path])
                .status()?
                .success()
        );
        Ok(())
    }

    #[test]
    fn inserts_the_option_at_the_marked_position() -> Result<()> {
        let args = ["exec".to_owned(), "--user".to_owned(), "cid".to_owned()];
        assert_eq!(
            private(b"", 2).arguments(&args, "/p")?,
            ["exec", "--user", "--env-file", "/p", "cid"]
        );
        assert_eq!(
            private(b"", 3).arguments(&args, "/p")?,
            ["exec", "--user", "cid", "--env-file", "/p"]
        );
        assert!(private(b"", 4).arguments(&args, "/p").is_err());
        Ok(())
    }

    #[test]
    fn remote_arguments_carry_only_the_size() -> Result<()> {
        let args = ["create".to_owned(), "image".to_owned()];
        let remote = private(SECRET.as_bytes(), 1).remote_arguments("podman", &args)?;
        assert!(!remote.iter().any(|arg| arg.contains("sentinel")));
        assert_eq!(
            remote.get(2..),
            Some(
                [
                    "sshpod",
                    &SECRET.len().to_string(),
                    "--env-file",
                    "2",
                    "podman",
                    "create",
                    "image"
                ]
                .map(str::to_owned)
                .as_slice()
            )
        );
        let oversized = vec![b'x'; super::REMOTE_LIMIT + 1];
        assert!(
            private(&oversized, 0)
                .remote_arguments("podman", &args)
                .is_err()
        );
        Ok(())
    }

    struct Wrapper {
        root: std::path::PathBuf,
    }

    impl Wrapper {
        fn new(script: &str) -> Result<Self> {
            let output = Command::new("mktemp").arg("-d").output()?;
            ensure!(output.status.success(), "mktemp failed");
            let root = std::path::PathBuf::from(String::from_utf8(output.stdout)?.trim());
            let podman = root.join("podman");
            fs::write(&podman, script)?;
            fs::set_permissions(&podman, fs::Permissions::from_mode(0o755))?;
            Ok(Self { root })
        }

        /// `size` is the byte count the wrapper is told to expect.
        fn command(&self, size: usize) -> Result<Command> {
            let podman = self.root.join("podman");
            let mut args = private(SECRET.as_bytes(), 1).remote_arguments(
                podman.to_str().context("fixture path is not UTF-8")?,
                &["exec".to_owned(), "cid".to_owned(), "true".to_owned()],
            )?;
            *args.get_mut(3).context("missing size argument")? = size.to_string();
            let mut command = Command::new("sh");
            command
                .args(args)
                .env("TMPDIR", &self.root)
                .current_dir(&self.root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            Ok(command)
        }

        fn leftovers(&self) -> Result<Vec<String>> {
            let mut names = Vec::new();
            for entry in fs::read_dir(&self.root)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if name.starts_with("tmp.") {
                    names.push(name);
                }
            }
            Ok(names)
        }
    }

    impl Drop for Wrapper {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn run(wrapper: &Wrapper, size: usize) -> Result<std::process::Output> {
        let mut child = wrapper.command(size)?.spawn()?;
        child
            .stdin
            .take()
            .context("missing stdin")?
            .write_all(SECRET.as_bytes())?;
        Ok(child.wait_with_output()?)
    }

    #[test]
    fn wrapper_passes_the_payload_and_preserves_the_exit_status() -> Result<()> {
        for status in [0, 7] {
            let wrapper = Wrapper::new(&format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > args\ncat \"$3\" > received\nls -ld \"$(dirname \"$3\")\" > mode\nexit {status}\n"
            ))?;
            let output = run(&wrapper, SECRET.len())?;
            assert_eq!(output.status.code(), Some(status));
            assert!(!String::from_utf8_lossy(&output.stderr).contains("sentinel"));
            assert_eq!(fs::read_to_string(wrapper.root.join("received"))?, SECRET);
            let args = fs::read_to_string(wrapper.root.join("args"))?;
            let lines = args.lines().collect::<Vec<_>>();
            assert_eq!(lines.first(), Some(&"exec"));
            assert_eq!(lines.get(1), Some(&"--env-file"));
            assert_eq!(lines.get(3..), Some(["cid", "true"].as_slice()));
            assert!(fs::read_to_string(wrapper.root.join("mode"))?.starts_with("drwx------"));
            assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn wrapper_refuses_a_short_payload_without_running_podman() -> Result<()> {
        let wrapper = Wrapper::new("#!/bin/sh\ntouch ran\n")?;
        let output = run(&wrapper, SECRET.len() + 1)?;
        assert!(!output.status.success());
        assert!(!wrapper.root.join("ran").exists());
        let stderr = String::from_utf8(output.stderr)?;
        assert_eq!(
            stderr,
            "sshpod: the private environment did not arrive intact; Podman was not started\n"
        );
        assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        Ok(())
    }

    fn line(stdout: &mut impl Read) -> Result<String> {
        let mut line = Vec::new();
        let mut byte = [0_u8];
        while stdout.read(&mut byte)? == 1 && byte != *b"\n" {
            line.extend_from_slice(&byte);
        }
        Ok(String::from_utf8(line)?)
    }

    fn pid(raw: i32) -> Result<rustix::process::Pid> {
        rustix::process::Pid::from_raw(raw).context("invalid process id")
    }

    /// Wait for a wrapper started in its own process group, killing the group
    /// if it does not exit within a bound.
    fn bounded_wait(mut child: Child, stage: &str) -> Result<ExitStatus> {
        let group = pid(i32::try_from(child.id())?)?;
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || sender.send(child.wait()));
        match receiver.recv_timeout(Duration::from_secs(10)) {
            Ok(status) => Ok(status?),
            Err(error) => {
                kill_process_group(group, Signal::KILL)?;
                Err(error).with_context(|| format!("the wrapper ignored a signal {stage}"))
            }
        }
    }

    /// The wrapper command with an executable `name` in the fixture directory
    /// placed first on PATH.
    fn shimmed(wrapper: &Wrapper, name: &str, script: &str) -> Result<Command> {
        let shim = wrapper.root.join(name);
        fs::write(&shim, script)?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
        let mut path = std::ffi::OsString::from(&wrapper.root);
        path.push(":");
        path.push(std::env::var_os("PATH").context("PATH is unset")?);
        let mut command = wrapper.command(SECRET.len())?;
        command.env("PATH", path);
        Ok(command)
    }

    /// Start the wrapper in its own process group around a fake Podman that
    /// prints its PID and the private path, then sleeps.
    fn sleeping(mut command: Command) -> Result<(Child, String, String)> {
        command.process_group(0);
        let mut child = command.spawn()?;
        child
            .stdin
            .take()
            .context("missing stdin")?
            .write_all(SECRET.as_bytes())?;
        let mut stdout = child.stdout.take().context("missing stdout")?;
        let program = line(&mut stdout)?;
        let path = line(&mut stdout)?;
        assert!(Path::new(&path).exists());
        Ok((child, program, path))
    }

    const SLEEPING: &str = "#!/bin/sh\nprintf '%s\\n' \"$$\" \"$3\"\nexec sleep 30\n";

    #[test]
    fn wrapper_forwards_a_signal_sent_only_to_it() -> Result<()> {
        // Podman runs as an async child, which ignores INT, so its exit after
        // INT shows that the wrapper forwarded TERM instead.
        for (signal, code) in [(Signal::TERM, 143), (Signal::HUP, 129), (Signal::INT, 130)] {
            let wrapper = Wrapper::new(SLEEPING)?;
            let (child, program, path) = sleeping(wrapper.command(SECRET.len())?)?;
            kill_process(pid(i32::try_from(child.id())?)?, signal)?;
            let status = bounded_wait(child, "while Podman ran")?;
            assert_eq!(status.code(), Some(code), "{signal:?}");
            assert!(test_kill_process(pid(program.parse()?)?).is_err());
            assert!(!Path::new(&path).exists());
            assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        }
        Ok(())
    }

    #[test]
    fn wrapper_stops_receiving_without_running_podman_when_signalled() -> Result<()> {
        let wrapper = Wrapper::new("#!/bin/sh\ntouch ran\n")?;
        // Announce reception so the signal arrives while `cat` waits for the
        // rest of a payload whose writer stays open.
        let mut command = shimmed(
            &wrapper,
            "cat",
            "#!/bin/sh\nprintf 'receiving %s\\n' \"$$\" >&2\nexec /bin/cat \"$@\"\n",
        )?;
        command.process_group(0);
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().context("missing stdin")?;
        stdin.write_all(SECRET.as_bytes().get(..5).context("short secret")?)?;
        let mut stderr = child.stderr.take().context("missing stderr")?;
        let receiving = line(&mut stderr)?;
        let reader = receiving
            .strip_prefix("receiving ")
            .context("cat did not start")?;
        kill_process(pid(i32::try_from(child.id())?)?, Signal::TERM)?;
        let status = bounded_wait(child, "while receiving")?;
        drop(stdin);
        assert_eq!(status.code(), Some(143));
        assert!(test_kill_process(pid(reader.parse()?)?).is_err());
        assert!(!wrapper.root.join("ran").exists());
        assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn wrapper_removes_the_directory_when_terminated() -> Result<()> {
        let wrapper = Wrapper::new(SLEEPING)?;
        let (mut child, _, path) = sleeping(wrapper.command(SECRET.len())?)?;
        let group = pid(i32::try_from(child.id())?)?;
        kill_process_group(group, Signal::TERM)?;
        let status = child.wait()?;
        assert_eq!(status.code(), Some(143));
        assert!(!Path::new(&path).exists());
        assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn wrapper_removes_the_directory_while_podman_ignores_the_signal() -> Result<()> {
        let wrapper =
            Wrapper::new("#!/bin/sh\ntrap '' TERM\nprintf '%s\\n' \"$$\" \"$3\"\nexec sleep 30\n")?;
        // Report each removal, so the test waits for the removal itself.
        let command = shimmed(
            &wrapper,
            "rm",
            "#!/bin/sh\n/bin/rm \"$@\"\nstatus=$?\nprintf 'removed\\n' >&2\nexit \"$status\"\n",
        )?;
        let (mut child, program, path) = sleeping(command)?;
        let mut stderr = child.stderr.take().context("missing stderr")?;
        kill_process(pid(i32::try_from(child.id())?)?, Signal::TERM)?;
        let (sender, receiver) = mpsc::channel();
        // Keep draining stderr: the shell reports the killed Podman there.
        thread::spawn(move || {
            drop(sender.send(line(&mut stderr)));
            std::io::copy(&mut stderr, &mut std::io::sink())
        });
        let removed = receiver.recv_timeout(Duration::from_secs(10));
        let gone = !Path::new(&path).exists();
        // Podman ignored TERM and still runs; stop it so the wrapper finishes.
        let podman = pid(program.parse()?)?;
        let running = test_kill_process(podman).is_ok();
        if running {
            kill_process(podman, Signal::KILL)?;
        }
        let status = bounded_wait(child, "after Podman was killed")?;
        assert_eq!(
            removed.context("the directory outlived the signal while Podman ran")??,
            "removed"
        );
        assert!(gone);
        assert!(running);
        assert_eq!(status.code(), Some(143), "{status}");
        assert_eq!(wrapper.leftovers()?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn wrapper_text_never_interprets_the_payload() {
        for forbidden in ["eval", ". ", "source", "export", "set -a", "set -x"] {
            assert!(!REMOTE_WRAPPER.contains(forbidden), "{forbidden}");
        }
    }
}
