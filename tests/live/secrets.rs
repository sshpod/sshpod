//! Rootless native Podman, with private engine storage and client input outside it.
use std::{
    env,
    fs::{self, File, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::process::{Pid, Signal, kill_process};

const OLD: &[u8] = b"complete old payload\0\n";
const TARGET: &str = "/run/secrets/app";
const BINARY: &str = env!("CARGO_BIN_EXE_sshpod");
const SCAN_ROOT: &str = "SSHPOD_TEST_SCAN_ROOT";
const SCAN_COMPLETE: &str = "provider storage scan complete";
const ALPHABET: &[u8; 64] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-_";
const DIRS: [(&str, &str); 6] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_STATE_HOME", "state"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_RUNTIME_DIR", "runtime"),
    ("TMPDIR", "tmp"),
];

// Hold only the file pipe. A partial prefix reaches the real container before
// scanning. The gate contains no payload and is outside the engine directories.
const WRAPPER: &str = r#"#!/bin/sh
if [ "$1" = exec ] && [ "$2" = -i ] && [ "$3" = --detach-keys= ] &&
   [ "$4" = --user ] && [ "${11}" = file ] && [ -n "$GATE" ]; then
    {
        head -c 16384
        n=0
        while [ ! -f "$GATE" ] && [ "$n" -lt 500 ]; do
            sleep 0.1
            n=$((n+1))
        done
        cat
    } | podman "$@"
    exit $?
fi
exec podman "$@"
"#;

struct Live {
    root: PathBuf,
    name: String,
}

impl Live {
    fn new() -> Result<Self> {
        let tmp = Command::new("mktemp")
            .args(["-d", "/tmp/autopilot-XXXXXXXXXX"])
            .stdin(Stdio::null())
            .output()
            .context("create temporary test root with mktemp")?;
        ensure!(tmp.status.success(), "mktemp failed");
        let path = String::from_utf8(tmp.stdout).context("decode mktemp path")?;
        let root = Path::new(path.trim())
            .canonicalize()
            .context("resolve temporary test root")?;
        let name = root
            .file_name()
            .context("workspace name")?
            .to_string_lossy()
            .to_ascii_lowercase();
        let test = Self { root, name };
        for (_, dir) in DIRS {
            let path = test.root.join(dir);
            fs::create_dir(&path).with_context(|| format!("create {}", path.display()))?;
            fs::set_permissions(&path, Permissions::from_mode(0o700))
                .with_context(|| format!("set permissions on {}", path.display()))?;
        }
        fs::create_dir(test.root.join("project")).context("create project directory")?;
        Ok(test)
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(self.root.join("project"))
            .stdin(Stdio::null())
            .env_remove("CONTAINER_HOST")
            .env_remove("CONTAINER_CONNECTION")
            .env_remove("CONTAINERS_STORAGE_CONF")
            .env_remove("GATE");
        for (name, dir) in DIRS {
            cmd.env(name, self.root.join(dir));
        }
        cmd
    }

    fn configure(&self, mapped: bool) -> Result<String> {
        let info = self
            .command("podman")
            .args([
                "info",
                "--format",
                "{{.Host.Security.Rootless}} {{.Host.ServiceIsRemote}} {{.Store.GraphRoot}} {{.Store.RunRoot}}",
            ])
            .output()
            .context("check Podman storage isolation")?;
        ensure!(
            info.status.success(),
            "rootless Podman required: {}",
            String::from_utf8_lossy(&info.stderr)
        );
        let text = String::from_utf8(info.stdout).context("decode podman info")?;
        let fields = text.split_whitespace().collect::<Vec<_>>();
        let ["true", "false", graph, run] = fields.as_slice() else {
            anyhow::bail!("requires rootless native Podman")
        };
        ensure!(
            Path::new(graph).starts_with(self.root.join("data"))
                && Path::new(run).starts_with(self.root.join("runtime")),
            "engine storage not isolated"
        );
        fs::write(
            self.root.join("project/.devcontainer.json"),
            r#"{
            "image":"docker.io/library/busybox:1.37",
            "containerUser":"1000:1000","remoteUser":"1000:1000",
            "updateRemoteUserUID":false,
            "mounts":["type=tmpfs,destination=/run/secrets,tmpfs-mode=0700,U=true"]
        }"#,
        )
        .context("write project/.devcontainer.json")?;
        let wrapper = self.root.join("autopilot-podman");
        fs::write(&wrapper, WRAPPER).context("write Podman wrapper")?;
        fs::set_permissions(&wrapper, Permissions::from_mode(0o700))
            .context("make Podman wrapper executable")?;
        let added = self
            .command(BINARY)
            .args(["provider", "add", "local", "--type", "local", "--podman"])
            .arg(wrapper)
            .output()
            .context("register test provider")?;
        ensure!(added.status.success(), "register test provider");
        if mapped {
            self.map_before_creation()?;
        }
        let up = self
            .command(BINARY)
            .args(["up", &self.name, "--provider", "local"])
            .output()
            .context("start test workspace")?;
        ensure!(
            up.status.success(),
            "up failed: {}",
            String::from_utf8_lossy(&up.stderr)
        );
        let id = self
            .command("podman")
            .args([
                "ps",
                "--no-trunc",
                "--format",
                "{{.ID}}",
                "--filter",
                &format!("label=sshpod.workspace={}", self.name),
                "--filter",
                "label=sshpod.managed=true",
            ])
            .output()
            .context("find workspace container")?;
        let value = String::from_utf8(id.stdout)
            .context("decode container ID")?
            .trim()
            .to_owned();
        ensure!(
            id.status.success()
                && value.len() == 64
                && value.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected a single owned container"
        );
        Ok(value)
    }

    fn map_before_creation(&self) -> Result<()> {
        let config = self.root.join("config/sshpod/config.yaml");
        let mut settings: serde_json::Value =
            serde_saphyr::from_str(&fs::read_to_string(&config)?)?;
        settings.as_object_mut().context("config object")?.insert(
            "workspaces".into(),
            serde_json::json!({
                (self.name.clone()): {"targets":{"local":{"source":self.root.join("project")}}}
            }),
        );
        fs::write(config, serde_saphyr::to_string(&settings)?)?;
        fs::write(
            self.root.join("project/.devcontainer.json"),
            serde_json::to_vec(&serde_json::json!({
                "image":"docker.io/library/busybox:1.37",
                "remoteUser":"1000:1000",
                "updateRemoteUserUID":false,
                "postCreateCommand":r#"cd /run/sshpod-secrets/files &&
                [ "$(stat -c '%a:%u:%g' .)" = 500:1000:1000 ] &&
                [ "$(stat -c '%a:%u:%g' token)" = 400:1000:1000 ] &&
                [ "$(wc -c < token)" -eq 32 ] && [ ! -w token ] && touch /tmp/hook-saw-file"#
            }))?,
        )?;
        let result = self
            .command(BINARY)
            .args(["secret", "map", &self.name])
            .arg(self.root.join("sentinel"))
            .args([
                "--to",
                "/run/sshpod-secrets/files/token",
                "--provider",
                "local",
            ])
            .output()?;
        ensure!(result.status.success(), "map client input");
        Ok(())
    }

    fn status(&self, entries: &[&str]) -> Result<()> {
        let mut cmd = self.command(BINARY);
        cmd.args(["status", &self.name, "--secrets"]);
        let text = cmd.output().context("inspect text secret status")?;
        let rows = String::from_utf8(text.stdout)?;
        ensure!(text.status.success(), "secret status failed");
        let result = cmd
            .args(["--output", "json"])
            .output()
            .context("inspect JSON secret status")?;
        ensure!(result.status.success(), "JSON secret status failed");
        let json: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        let sets = json
            .get("secrets")
            .and_then(serde_json::Value::as_array)
            .context("secret metadata unavailable")?;
        ensure!(json.get("secrets_skipped").is_none(), "skipped generations");
        if entries.is_empty() {
            ensure!(
                sets.is_empty() && rows.contains("Secrets: none"),
                "expected no generations"
            );
        } else {
            let [set] = sets.as_slice() else {
                anyhow::bail!("expected one generation")
            };
            ensure!(
                set.get("current") == Some(&serde_json::json!(true))
                    && set.get("path") == Some(&serde_json::json!(TARGET))
                    && set.get("entries") == Some(&serde_json::json!(entries))
                    && rows.contains(&format!("Secrets: {TARGET}"))
                    && rows.contains(&format!("Entries: {}", entries.join(", "))),
                "unexpected published generation"
            );
        }
        Ok(())
    }

    fn changed_user(&self, id: &str) -> Result<()> {
        let denied = self
            .command("podman")
            .args([
                "exec",
                "--user",
                "1001:1001",
                id,
                "/bin/sh",
                "-c",
                "test -d /run/secrets && ! cd -P /run/secrets",
            ])
            .output()?;
        ensure!(
            denied.status.success(),
            "second user can traverse private tmpfs"
        );
        let project = self.root.join("project/.devcontainer.json");
        let original = fs::read_to_string(&project)?;
        fs::write(
            &project,
            original.replace(r#""remoteUser":"1000:1000""#, r#""remoteUser":"1001:1001""#),
        )?;
        let hint = format!("sshpod down {} --provider local", self.name);
        for args in [
            &["status", &self.name, "--secrets"][..],
            &["secret", "rm", &self.name, "--to", TARGET],
        ] {
            let output = self.command(BINARY).args(args).output()?;
            ensure!(
                !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(&hint),
                "missing changed-user recovery command"
            );
        }
        fs::write(&project, original)?;
        self.check_old_payload(id)
    }

    fn restart_with_secrets(&self, id: &str, empty: &str) -> Result<()> {
        ensure!(
            self.put(TARGET, &["a"]).output()?.status.success(),
            "publish before restart"
        );
        self.status(&["a"])?;
        for action in ["down", "up"] {
            ensure!(
                self.command(BINARY)
                    .args([action, &self.name, "--provider", "local"])
                    .output()?
                    .status
                    .success(),
                "workspace {action} failed"
            );
        }
        self.wait_for(id, empty)?;
        self.status(&[])
    }

    fn put(&self, target: &str, files: &[&str]) -> Command {
        let mut cmd = self.command(BINARY);
        cmd.args(["secret", "put", &self.name])
            .args(files.iter().map(|name| self.root.join(name)))
            .args(["--to", target]);
        cmd
    }

    fn probe(&self, id: &str, script: &str) -> Command {
        let mut cmd = self.command("podman");
        cmd.args(["exec", "--user", "1000:1000", id, "/bin/sh", "-c", script]);
        cmd
    }

    fn wait_for(&self, id: &str, script: &str) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(15);
        while !self
            .probe(id, script)
            .output()
            .context("run container probe")?
            .status
            .success()
        {
            ensure!(
                Instant::now() < until,
                "timed out waiting for container observation"
            );
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn scan(&self) -> Result<()> {
        // Image layers and runtime files can belong to subordinate UIDs.
        let output = self
            .command("podman")
            .arg("unshare")
            .arg(env::current_exe().context("locate storage scanner")?)
            .args([
                "--ignored",
                "--exact",
                "secrets::scan_provider_storage",
                "--nocapture",
            ])
            .env(SCAN_ROOT, &self.root)
            .output()
            .context("run storage scanner under podman unshare")?;
        // The test harness also exits successfully if the filter matches no tests.
        ensure!(
            output.status.success() && contains(&output.stdout, SCAN_COMPLETE.as_bytes()),
            "storage scanner failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn check_old_payload(&self, id: &str) -> Result<()> {
        let read = self.probe(id, "cat /run/secrets/app/payload").output()?;
        ensure!(
            read.status.success() && read.stdout == OLD,
            "held replacement obscured the old payload"
        );
        Ok(())
    }

    fn held(&self, id: &str, sentinel: &[u8], interrupt: bool) -> Result<()> {
        let gate = self.root.join(if interrupt { "cancel" } else { "resume" });
        let client = self
            .put(TARGET, &["payload"])
            .env("GATE", &gate)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start held secret transfer")?;
        let result = (|| {
            self.wait_for(
                id,
                r#"for file in /run/secrets/.sshpod-secret-v1-*/files/payload; do
                     [ "$(wc -c < "$file")" -eq 16384 ] && exit 0
                   done
                   exit 1"#,
            )
            .context("wait for partial payload")?;
            if !interrupt {
                self.check_old_payload(id)?;
            }
            self.scan().context("scan during held transfer")?;
            let start = Instant::now();
            if interrupt {
                kill_process(Pid::from_child(&client), Signal::INT)
                    .context("interrupt held transfer")?;
            } else {
                self.check_old_payload(id)?;
            }
            Ok::<_, anyhow::Error>(start)
        })();
        // A successful interrupt must stop the blocked writer on its own.
        let released = if interrupt && result.is_ok() {
            Ok(())
        } else {
            fs::write(gate, "")
        };
        let output = client.wait_with_output().context("reap secret transfer")?;
        released.context("release transfer gate")?;
        let start = result?;
        if interrupt {
            ensure!(
                start.elapsed() < Duration::from_secs(5),
                "slow SIGINT shutdown"
            );
            ensure!(
                contains(&output.stderr, b"session secret operation interrupted"),
                "missing interruption diagnostic"
            );
        }
        ensure!(
            output.status.success() != interrupt,
            "unexpected result during held transfer"
        );
        for stream in [output.stdout, output.stderr] {
            ensure!(!contains(&stream, sentinel), "payload in diagnostics");
        }
        self.scan().context("scan after held transfer")
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // The entire store was created for this workspace. Only remove its
        // labelled container, even if a setup assertion failed.
        if self.root.join("config/sshpod/config.yaml").exists() {
            match self
                .command(BINARY)
                .args(["delete", &self.name, "--provider", "local"])
                .output()
            {
                Ok(output) if output.status.success() => {}
                Ok(output) => eprintln!("delete test workspace failed: {}", output.status),
                Err(error) => eprintln!("run sshpod delete: {error}"),
            }
        }
        // Remove subordinate-owned files first. Overlay mounts can be busy
        // inside the namespace, so always finish from the host.
        let cleanup = self
            .command("podman")
            .args(["unshare", "rm", "-rf", "--"])
            .args(["data", "runtime", "state", "cache"].map(|dir| self.root.join(dir)))
            .output();
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("remove test root {}: {error}", self.root.display());
            match cleanup {
                Ok(output) if output.status.success() => {}
                Ok(output) => eprintln!(
                    "podman unshare rm: {}",
                    String::from_utf8_lossy(&output.stderr)
                ),
                Err(error) => eprintln!("run podman unshare rm: {error}"),
            }
        }
    }
}

fn contains(bytes: &[u8], sentinel: &[u8]) -> bool {
    bytes
        .windows(sentinel.len())
        .any(|window| window == sentinel)
}

#[test]
#[ignore = "scanner subprocess for session_secrets_on_rootless_tmpfs"]
fn scan_provider_storage() -> Result<()> {
    let Some(root) = env::var_os(SCAN_ROOT) else {
        // A suite-wide --ignored run also selects this helper directly.
        return Ok(());
    };
    let root = PathBuf::from(root);
    let mut sentinel = [0; 32];
    File::open(root.join("sentinel"))
        .context("open scanner sentinel")?
        .read_exact(&mut sentinel)
        .context("read scanner sentinel")?;
    for (_, dir) in DIRS {
        let path = root.join(dir);
        let root_dev = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect {}", path.display()))?
            .dev();
        scan(&path, &sentinel, root_dev)?;
    }
    println!("{SCAN_COMPLETE}");
    Ok(())
}

fn scan(path: &Path, sentinel: &[u8], root_dev: u64) -> Result<()> {
    let entries = fs::read_dir(path).with_context(|| format!("list {}", path.display()))?;
    for entry in entries {
        // Only entries below a required root may vanish during runtime churn.
        match scan_entry(entry, sentinel, root_dev) {
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            other => other.with_context(|| format!("scan entry in {}", path.display()))?,
        }
    }
    Ok(())
}

fn scan_entry(entry: io::Result<fs::DirEntry>, sentinel: &[u8], root_dev: u64) -> Result<()> {
    let entry = entry.context("read directory entry")?;
    let path = entry.path();
    let metadata =
        fs::symlink_metadata(&path).with_context(|| format!("inspect {}", path.display()))?;
    // Skip mounts such as nsfs and container overlays. We scan the storage layers directly.
    if metadata.dev() != root_dev {
        return Ok(());
    }
    if metadata.is_dir() {
        scan(&path, sentinel, root_dev)?;
    } else if metadata.is_file() {
        scan_file(&path, sentinel)?;
    }
    Ok(())
}

fn scan_file(path: &Path, sentinel: &[u8]) -> Result<()> {
    let mut file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut block = vec![0; 65536];
    let mut overlap = 0;
    loop {
        let n = file
            .read(block.get_mut(overlap..).context("read buffer")?)
            .with_context(|| format!("read {}", path.display()))?;
        if n == 0 {
            return Ok(());
        }
        let end = overlap + n;
        ensure!(
            !contains(block.get(..end).context("scan buffer")?, sentinel),
            "sentinel in provider storage at {}",
            path.display()
        );
        overlap = end.min(sentinel.len() - 1);
        block.copy_within(end - overlap..end, 0);
    }
}

// Resolve the public path once per iteration. Retirement can race either open,
// so only completed reads count. Independent opens need not form a snapshot.
const READER: &str = r#"cd /run/secrets || exit 1
n=0
while [ "$n" -lt 1500 ]; do
    n=$((n+1))
    [ -L app ] || exit 2
    root=$(cd -P app && pwd -P) || continue
    a=$(cat "$root/a") && b=$(cat "$root/b") || continue
    case "$a:$b" in
        old:old) : > reading ;;
        new:new) test -f reading; exit $? ;;
        *) exit 3 ;;
    esac
    sleep 0.01
done
exit 4"#;

fn write_payload(root: &Path) -> Result<([u8; 32], Vec<u8>)> {
    let mut sentinel = [0; 32];
    File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut sentinel)
        .context("generate random sentinel")?;
    for byte in &mut sentinel {
        *byte = *ALPHABET
            .get(usize::from(*byte & 63))
            .context("sentinel alphabet")?;
    }
    // Keep the scanner input outside every engine directory and off argv.
    fs::write(root.join("sentinel"), sentinel).context("write scanner sentinel")?;
    let mut bytes = sentinel.repeat(32768);
    bytes
        .get_mut(4095..4098)
        .context("detach sequence")?
        .copy_from_slice(&[16, 17, 0]);
    fs::write(root.join("payload"), &bytes).context("write binary payload")?;
    Ok((sentinel, bytes))
}

#[test]
#[ignore = "requires rootless native Podman on Linux and BusyBox 1.37 or network access"]
fn mapped_secrets_before_post_create() -> Result<()> {
    let test = Live::new()?;
    let (sentinel, _) = write_payload(&test.root)?;
    let id = test.configure(true)?;
    let read = test
        .probe(
            &id,
            "test -f /tmp/hook-saw-file && cat /run/sshpod-secrets/files/token",
        )
        .output()?;
    ensure!(
        read.status.success() && read.stdout == sentinel,
        "postCreate did not see mapped file"
    );
    test.scan()?;
    ensure!(
        test.command(BINARY)
            .args(["delete", &test.name, "--provider", "local"])
            .output()?
            .status
            .success(),
        "delete failed"
    );
    ensure!(
        test.command("podman")
            .args(["container", "exists", &id])
            .output()?
            .status
            .code()
            == Some(1),
        "container still present"
    );
    test.scan()
}

#[test]
#[ignore = "requires rootless native Podman on Linux and BusyBox 1.37 or network access"]
fn session_secrets_on_rootless_tmpfs() -> Result<()> {
    let test = Live::new().context("prepare isolated engine directories")?;
    let id = test
        .configure(false)
        .context("configure rootless workspace")?;
    let (sentinel, bytes) = write_payload(&test.root)?;
    let overlay = test
        .put("/tmp/app", &["payload"])
        .output()
        .context("try secret transfer outside tmpfs")?;
    ensure!(
        !overlay.status.success() && String::from_utf8_lossy(&overlay.stderr).contains("tmpfs"),
        "expected rejection of non-tmpfs target"
    );
    test.held(&id, &sentinel, true)
        .context("cancel held transfer")?;
    let empty = r#"cd /run/secrets && [ ! -L app ] && [ ! -e app ] && set -- .sshpod-* && [ "$1" = '.sshpod-*' ]"#;
    test.wait_for(&id, empty)
        .context("wait for cancellation cleanup")?;
    fs::write(test.root.join("payload"), OLD)?;
    ensure!(
        test.put(TARGET, &["payload"]).output()?.status.success(),
        "publish old payload"
    );
    test.changed_user(&id)?;
    fs::write(test.root.join("payload"), &bytes)?;
    test.held(&id, &sentinel, false)
        .context("complete held transfer")?;
    test.status(&["payload"])?;
    let read = test
        .probe(
            &id,
            r#"cd /run/secrets/app &&
        [ "$(stat -c '%a:%u:%g' payload)" = 600:1000:1000 ] &&
        [ "$(stat -c '%a:%u:%g' .)" = 700:1000:1000 ] && cat payload"#,
        )
        .output()
        .context("read published payload and permissions")?;
    ensure!(
        read.status.success() && read.stdout == bytes,
        "incorrect file mode, ownership or bytes"
    );
    fs::write(test.root.join("a"), "old").context("write initial a")?;
    fs::write(test.root.join("b"), "old").context("write initial b")?;
    ensure!(
        test.put(TARGET, &["a", "b"])
            .output()
            .context("publish initial pair")?
            .status
            .success(),
        "failed to publish initial pair"
    );
    ensure!(
        test.probe(&id, "test ! -e /run/secrets/app/payload")
            .output()
            .context("check retired payload")?
            .status
            .success(),
        "previous payload still visible"
    );
    test.status(&["a", "b"])?;
    fs::write(test.root.join("a"), "new").context("write replacement a")?;
    fs::write(test.root.join("b"), "new").context("write replacement b")?;
    let reader = test
        .probe(&id, READER)
        .stderr(Stdio::null())
        .spawn()
        .context("start concurrent reader")?;
    let replace = test
        .wait_for(&id, "test -f /run/secrets/reading")
        .context("wait for reader to observe initial pair")
        .and_then(|()| {
            test.put(TARGET, &["a", "b"])
                .output()
                .context("replace secret pair")
        });
    let observed = reader
        .wait_with_output()
        .context("reap concurrent reader")?;
    ensure!(replace?.status.success(), "failed to replace secret pair");
    ensure!(
        observed.status.success(),
        "reader observed an incomplete set"
    );
    test.status(&["a", "b"])?;
    ensure!(
        test.command(BINARY)
            .args(["secret", "rm", &test.name, "--to", TARGET])
            .output()
            .context("remove secret pair")?
            .status
            .success(),
        "failed to remove secret pair"
    );
    test.wait_for(&id, empty)
        .context("wait for secret removal")?;
    test.status(&[])?;
    test.scan().context("scan after secret removal")?;
    test.restart_with_secrets(&id, empty)
}
