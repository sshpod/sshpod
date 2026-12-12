use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

const BINARY: &str = env!("CARGO_BIN_EXE_sshpod");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/workflows");
const GIT_CONFIG: &str = "# retain formatting\n[user]\n\tsigningkey = ssh-ed25519 fixture-public\n[gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = /usr/bin/ssh-keygen\n\tallowedSignersFile = ~/.config/git/signers\n";

fn checked(command: &mut Command) -> Result<String> {
    let result = command.output()?;
    ensure!(
        result.status.success(),
        "{command:?} exited with {}\n{}\n{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

struct Project {
    root: PathBuf,
    dir: PathBuf,
    name: String,
    home: PathBuf,
}

impl Project {
    fn new(kind: &str) -> Result<Self> {
        Self::from_fixture(kind, kind)
    }

    fn from_fixture(kind: &str, template: &str) -> Result<Self> {
        let root = PathBuf::from(
            env::var_os("SSHPOD_WORKFLOW_ROOT").context("run just test-integration")?,
        );
        let dir = root.join(format!("{kind} project"));
        let home = root.join("home").join(kind);
        let nonce = root
            .file_name()
            .context("missing temporary directory")?
            .to_string_lossy();
        let name = format!("{kind}-{}", nonce.to_ascii_lowercase().replace('.', "-"));
        fs::create_dir_all(&home)?;
        fs::write(home.join(".gitconfig"), GIT_CONFIG)?;
        checked(
            Command::new("cp")
                .args(["-R", "--"])
                .arg(Path::new(FIXTURES).join(template))
                .arg(&dir),
        )?;
        let project = Self {
            root,
            dir,
            name,
            home,
        };
        let podman = project.root.join("bin/podman");
        checked(
            project
                .command(BINARY)
                .args(["provider", "add", "local", "--type", "local", "--podman"])
                .arg(&podman),
        )?;
        Ok(project)
    }

    fn command(&self, binary: &str) -> Command {
        let mut cmd = Command::new(binary);
        cmd.current_dir(&self.dir)
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("SSHPOD_WORKFLOW_WORKSPACE", &self.name)
            .env_remove("GIT_CONFIG_GLOBAL");
        cmd
    }

    fn cli(&self, action: &str, args: &[&str]) -> Command {
        let mut cmd = self.command(BINARY);
        cmd.args([action, &self.name]).args(args);
        cmd
    }

    fn exec(&self, args: &[&str]) -> Result<String> {
        checked(self.cli("exec", &["--"]).args(args))
    }

    fn up(&self) -> Result<String> {
        checked(&mut self.cli("up", &[]))
    }

    /// Look containers up by their exact labels: new bindings record a
    /// hashed name rather than the legacy one.
    fn containers(&self, workspace: &str) -> Result<String> {
        checked(
            Command::new(self.root.join("bin/podman"))
                .args(["ps", "--all", "--no-trunc", "--format", "{{.ID}}"])
                .args(["--filter", "label=sshpod.managed=true"])
                .arg("--filter")
                .arg(format!("label=sshpod.workspace={workspace}"))
                .args(["--filter", "label=sshpod.provider=local"]),
        )
    }

    fn container_id(&self) -> Result<String> {
        let ids = self.containers(&self.name)?;
        ensure!(ids.lines().count() == 1, "expected one container: {ids:?}");
        Ok(ids.trim_end().to_owned())
    }

    fn competing_container(&self) -> Result<String> {
        let ids = checked(Command::new(self.root.join("bin/podman")).args([
            "ps",
            "--all",
            "--no-trunc",
            "--format",
            "{{.ID}}",
            "--filter",
            "label=sshpod.managed=true",
            "--filter",
            &format!("label=sshpod.workspace={}", self.name),
            "--filter",
            "label=sshpod.provider=fault",
            "--filter",
            "label=sshpod.rebuild=competing",
        ]))?;
        ensure!(
            ids.lines().count() == 1,
            "expected exactly one competing container, found {ids:?}"
        );
        Ok(ids.trim_end().to_owned())
    }

    fn container_name(&self, provider: &str) -> Result<String> {
        #[derive(serde::Deserialize)]
        struct Status {
            container: String,
        }
        let status: Status = serde_json::from_str(&checked(
            &mut self.cli("status", &["--provider", provider, "--output", "json"]),
        )?)?;
        Ok(status.container)
    }

    fn host_config_unchanged(&self) -> Result<()> {
        assert_eq!(
            fs::read(self.home.join(".gitconfig"))?,
            GIT_CONFIG.as_bytes()
        );
        Ok(())
    }
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store and network access"]
fn generated_ubuntu_template_starts() -> Result<()> {
    let p = Project::new("ubuntu")?;
    let start = p.cli("up", &[]).output()?;
    let stderr = String::from_utf8(start.stderr)?;
    ensure!(start.status.success(), "{stderr}");
    assert!(
        stderr.contains("Applied from image metadata: remoteUser=vscode"),
        "{stderr}"
    );
    assert_eq!(p.exec(&["id", "-un"])?, "vscode\n");
    assert_eq!(
        p.exec(&[
            "sh",
            "-c",
            ". /etc/os-release && echo \"$ID:$VERSION_CODENAME\""
        ])?,
        "ubuntu:noble\n"
    );
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store and network access"]
fn orders_hooks_and_preserves_a_named_volume_across_restarts() -> Result<()> {
    // This fixture also writes a freshly mounted, root-owned named volume.
    let p = Project::new("lifecycle")?;
    let trace = p.dir.join("hook-trace");
    let initialize = format!("initializeCommand {}\n", p.dir.canonicalize()?.display());
    let folder = format!("/workspaces/{}", p.name);
    let post_start = format!("postStartCommand {folder}\n");
    let mut expected = format!(
        "{initialize}onCreateCommand {folder}\nupdateContentCommand {folder}\npostCreateCommand {folder}\n{post_start}"
    );

    p.up()?;
    let id = p.container_id()?;
    assert_eq!(p.exec(&["cat", "/second project/hook-trace"])?, expected);
    p.exec(&["sh", "-ec", "test -z \"${FIXTURE_SCOPE+x}\""])?;
    assert_eq!(
        checked(Command::new(p.root.join("bin/podman")).args([
            "exec",
            id.trim(),
            "printenv",
            "FIXTURE_SCOPE"
        ]))?,
        "container\n"
    );
    assert_eq!(fs::read_to_string(&trace)?, expected);
    p.up()?;
    expected.push_str(&initialize);
    assert_eq!(fs::read_to_string(&trace)?, expected);

    checked(&mut p.cli("down", &[]))?;
    assert!(checked(&mut p.cli("status", &[]))?.contains("State: exited"));
    assert_eq!(fs::read_to_string(&trace)?, expected);

    // Read with only the named volume mounted, while the workspace is stopped.
    let podman = p.root.join("bin/podman");
    let image = checked(Command::new(&podman).args([
        "container",
        "inspect",
        "--format",
        "{{.Image}}",
        id.trim(),
    ]))?;
    let marker = format!("{folder}\n");
    let mount = format!("{}-data:/probe:ro", p.name);
    assert_eq!(
        checked(Command::new(&podman).args([
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--volume",
            &mount,
            "--entrypoint",
            "/bin/cat",
            image.trim(),
            "/probe/marker",
        ]))?,
        marker
    );

    p.up()?;
    expected.push_str(&initialize);
    expected.push_str(&post_start);
    assert_eq!(fs::read_to_string(&trace)?, expected);
    assert_eq!(p.container_id()?, id);
    assert_eq!(p.exec(&["cat", "/hook-data/marker"])?, marker);
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store and network access"]
fn builds_and_resumes_the_generated_rust_template() -> Result<()> {
    let p = Project::new("rust")?;
    let start = p.cli("up", &[]).output()?;
    let stderr = String::from_utf8(start.stderr)?;
    ensure!(start.status.success(), "{stderr}");
    assert!(
        stderr.contains("Applied from image metadata: remoteUser=vscode"),
        "{stderr}"
    );
    assert_eq!(p.exec(&["id", "-un"])?, "vscode\n");
    let id = p.container_id()?;
    assert!(checked(&mut p.cli("status", &[]))?.contains(".devcontainer/devcontainer.json"));
    assert_eq!(
        p.exec(&["pwd"])?.trim_end(),
        format!("/workspaces/{}", p.name)
    );
    p.exec(&["sh", "-ec", "test -f /run/.containerenv; test -z \"${SSH_AUTH_SOCK:-}\"; rustc --version; cargo --version"])?;
    // Seed the disposable container user's real config, including a literal signing key.
    fs::write(p.dir.join("signing.fixture"), GIT_CONFIG)?;
    p.exec(&[
        "sh",
        "-ec",
        "cp signing.fixture ~/.gitconfig; echo persistent > /tmp/sshpod-state",
    ])?;
    p.exec(&["cargo", "build", "--offline"])?;
    assert!(p.dir.join("target/debug/hello-sshpod").is_file());
    assert_eq!(
        p.exec(&["cargo", "run", "--offline", "--quiet"])?,
        "Hello from sshpod\n"
    );
    assert!(
        p.exec(&["cargo", "test", "--offline"])?
            .contains("1 passed")
    );
    // util-linux script allocates a PTY for the shell and returns its exit code.
    fs::write(
        p.home.join("terminal-input"),
        "test -t 0 && test -t 1 && test -t 2 && exit 23\nexit 1\n",
    )?;
    let terminal = p
        .command("timeout")
        .args([
            "--kill-after=5",
            "30",
            "script",
            "-qec",
            r#""$SSHPOD_BINARY" ssh "$SSHPOD_WORKSPACE""#,
            "/dev/null",
        ])
        .env("SSHPOD_BINARY", BINARY)
        .env("SSHPOD_WORKSPACE", &p.name)
        .stdin(Stdio::from(fs::File::open(p.home.join("terminal-input"))?))
        .output()?;
    assert_eq!(
        terminal.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&terminal.stdout)
    );
    assert!(p.up()?.contains("reused"));
    checked(&mut p.cli("down", &[]))?;
    assert!(checked(&mut p.cli("status", &[]))?.contains("State: exited"));
    fs::write(p.dir.join("source-edit"), "edited on host while stopped")?;
    assert!(p.up()?.contains("started"));
    assert_eq!(
        p.exec(&["cat", "source-edit"])?,
        "edited on host while stopped"
    );
    assert_eq!(p.container_id()?, id);
    assert_eq!(p.exec(&["cat", "/tmp/sshpod-state"])?, "persistent\n");
    assert_eq!(p.exec(&["sh", "-c", "cat ~/.gitconfig"])?, GIT_CONFIG);
    assert_eq!(
        p.exec(&["./target/debug/hello-sshpod"])?,
        "Hello from sshpod\n"
    );
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store and network access"]
fn dockerfile_builds_from_project_context_once_and_recovers_from_error() -> Result<()> {
    let p = Project::new("dockerfile")?;
    let config_path = p.dir.join(".devcontainer/devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&config_path)?)?;
    config
        .get_mut("build")
        .and_then(serde_json::Value::as_object_mut)
        .context("fixture build object")?
        .insert(
            "options".into(),
            serde_json::json!(["--label", "sshpod.test=two words"]),
        );
    fs::write(config_path, serde_json::to_vec(&config)?)?;
    let path = p.dir.join(".devcontainer/Dockerfile");
    let original = fs::read(&path)?;
    fs::write(&path, "INVALID_FIXTURE_INSTRUCTION\n")?;
    let failure = p.cli("up", &[]).output()?;
    assert!(!failure.status.success());
    let diagnostic = String::from_utf8(failure.stderr)?;
    assert!(
        diagnostic.contains(path.to_str().context("expected a UTF-8 path")?),
        "{diagnostic}"
    );
    assert!(diagnostic.to_lowercase().contains("from"), "{diagnostic}");
    fs::write(&path, original)?;
    p.up()?;
    let id = p.container_id()?;
    let podman = p.root.join("bin/podman");
    assert_eq!(
        checked(Command::new(podman).args([
            "container",
            "inspect",
            "--format",
            r#"{{index .Config.Labels "sshpod.test"}}"#,
            id.trim()
        ]))?
        .trim_end(),
        "two words"
    );
    assert_eq!(
        p.exec(&["/usr/local/bin/hello-sshpod"])?,
        "Hello from the Dockerfile\n"
    );
    assert!(p.up()?.contains("reused"));
    checked(&mut p.cli("down", &[]))?;
    p.up()?;
    assert_eq!(p.container_id()?, id);
    assert_eq!(p.exec(&["hello-sshpod"])?, "Hello from the Dockerfile\n");
    assert_eq!(fs::read_to_string(p.root.join("builds"))?, "build\nbuild\n");
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration for rootless Podman"]
fn maps_only_the_nonroot_session_to_the_checkout_owner() -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let p = Project::from_fixture("ownership", "ubuntu")?;
    let podman = p.root.join("bin/podman");
    if checked(Command::new(&podman).args(["info", "--format", "{{.Host.Security.Rootless}}"]))?
        .trim()
        != "true"
    {
        return Ok(());
    }
    let host_user = checked(Command::new("id").arg("-u"))?
        .trim()
        .parse::<u32>()?;
    let host_group = checked(Command::new("id").arg("-g"))?
        .trim()
        .parse::<u32>()?;
    // These accounts in the pinned Ubuntu image have equal UID and GID.
    let (selector, number) = [("daemon", 1), ("bin", 2), ("sys", 3)]
        .into_iter()
        .find(|(_, id)| *id != host_user && *id != host_group)
        .context("need an image account distinct from the host")?;
    let path = p.dir.join(".devcontainer/devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    config
        .as_object_mut()
        .context("expected fixture object")?
        .insert("remoteUser".into(), selector.into());
    fs::write(path, serde_json::to_vec(&config)?)?;
    p.up()?;
    assert_eq!(
        p.exec(&["sh", "-ec", "id -u; id -g"])?,
        format!("{number}\n{number}\n")
    );
    let dir = p.dir.join("ownership");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777))?;
    p.exec(&["touch", "ownership/session"])?;
    checked(Command::new(&podman).args([
        "exec",
        "--user",
        "0:0",
        "--workdir",
        &format!("/workspaces/{}", p.name),
        p.container_id()?.trim(),
        "touch",
        "ownership/root",
    ]))?;
    let session = fs::metadata(dir.join("session"))?;
    assert_eq!((session.uid(), session.gid()), (host_user, host_group));
    assert_ne!(fs::metadata(dir.join("root"))?.uid(), host_user);
    Ok(())
}

#[test]
#[ignore = "use just test-integration for rootless Podman"]
fn builds_with_different_container_session_and_host_users() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let p = Project::from_fixture("users", "rust")?;
    let owner = fs::metadata(&p.dir)?;
    let uid = if owner.uid() == 2345 { 2347 } else { 2345 };
    let gid = if owner.gid() == 2346 { 2348 } else { 2346 };
    let path = p.dir.join(".devcontainer/devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let fields = config
        .as_object_mut()
        .context("expected a fixture object")?;
    fields.insert(
        "runArgs".into(),
        serde_json::json!([format!("--userns=keep-id:uid={uid},gid={gid}")]),
    );
    fields.insert("containerUser".into(), "65534:65534".into());
    fields.insert("remoteUser".into(), format!("{uid}:{gid}").into());
    fs::write(path, serde_json::to_vec(&config)?)?;
    p.up()?;
    for pass in 0..2 {
        if pass == 1 {
            checked(&mut p.cli("down", &[]))?;
            p.up()?;
        }
        assert_eq!(
            p.exec(&[
                "sh",
                "-ec",
                "awk '/^Uid:|^Gid:/ {print $2}' /proc/1/status; id -u; id -g"
            ])?,
            format!("65534\n65534\n{uid}\n{gid}\n")
        );
        fs::write(p.dir.join("message"), "from host")?;
        p.exec(&[
            "sh",
            "-ec",
            "test \"$(cat message)\" = 'from host'; printf 'from container' > message",
        ])?;
        assert_eq!(fs::read_to_string(p.dir.join("message"))?, "from container");
        assert_eq!(
            p.exec(&["cargo", "run", "--quiet", "--offline"])?,
            "Hello from sshpod\n"
        );
        let built = fs::metadata(p.dir.join("target/debug/hello-sshpod"))?;
        assert_eq!((built.uid(), built.gid()), (owner.uid(), owner.gid()));
    }
    Ok(())
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store"]
fn waits_for_parallel_hooks_and_runs_the_attach_hook_only_for_shells() -> Result<()> {
    let p = Project::from_fixture("parallel", "ubuntu")?;
    let path = p.dir.join(".devcontainer/devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let fields = config
        .as_object_mut()
        .context("expected a fixture object")?;
    // Both workers must run concurrently. Bound the wait so serial execution fails.
    fs::write(
        p.dir.join("meet.sh"),
        r#"set -eu
touch "$1"
for i in 1 2 3 4 5; do test ! -e "$2" || exit 0; sleep 1; done
exit 42
"#,
    )?;
    fields.insert(
        "onCreateCommand".into(),
        serde_json::json!({
            "one":["sh","meet.sh","one","two"], "two":"sh meet.sh two one"
        }),
    );
    fields.insert(
        "postAttachCommand".into(),
        serde_json::json!({
            "record":"echo attached >> attachments",
            "gate":["test","-f","allow-shell"]
        }),
    );
    fs::write(path, serde_json::to_vec(&config)?)?;
    p.up()?;
    p.exec(&["true"])?;
    assert!(!p.dir.join("attachments").exists());
    let denied = p.cli("ssh", &[]).output()?;
    assert!(!denied.status.success());
    let diagnostic = String::from_utf8(denied.stderr)?;
    assert!(
        diagnostic.contains("postAttachCommand") && diagnostic.contains("gate"),
        "{diagnostic}"
    );
    fs::write(p.dir.join("allow-shell"), "")?;
    for _ in 0..2 {
        checked(p.cli("ssh", &[]).stdin(Stdio::null()))?;
    }
    assert_eq!(
        fs::read_to_string(p.dir.join("attachments"))?,
        "attached\nattached\nattached\n"
    );
    Ok(())
}

#[test]
#[ignore = "use just test-integration for isolated Podman storage"]
fn delete_removes_only_one_target_and_preserves_its_data() -> Result<()> {
    let p = Project::from_fixture("deletion", "lifecycle")?;
    let podman = p.root.join("bin/podman");
    p.up()?;
    let old = p.container_id()?;
    checked(
        p.command(BINARY)
            .args(["provider", "add", "other", "--type", "local", "--podman"])
            .arg(&podman),
    )?;
    checked(&mut p.cli("up", &["--provider", "other"]))?;
    checked(&mut p.cli("delete", &["--provider", "local"]))?;
    assert_eq!(
        Command::new(&podman)
            .args(["container", "exists", old.trim()])
            .status()?
            .code(),
        Some(1)
    );
    assert!(checked(&mut p.cli("status", &["--provider", "other"]))?.contains("State: running"));
    assert!(p.dir.join("hook-trace").is_file());
    assert!(
        Command::new(&podman)
            .args(["volume", "exists", &format!("{}-data", p.name)])
            .status()?
            .success()
    );
    assert!(
        p.cli("status", &["--provider", "local"])
            .output()?
            .status
            .code()
            .is_some_and(|exit| exit != 0)
    );
    checked(&mut p.cli("delete", &["--provider", "other"]))?;
    assert!(!checked(p.command(BINARY).arg("list"))?.contains(&p.name));
    Ok(())
}

#[test]
#[ignore = "use just test-integration for an isolated Podman store"]
fn exposes_resolved_tool_settings_and_uses_the_same_id_in_hooks_and_sessions() -> Result<()> {
    let p = Project::from_fixture("vars", "ubuntu")?;
    let path = p.dir.join(".devcontainer/devcontainer.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let fields = config.as_object_mut().context("expected fixture object")?;
    fields.insert(
        "remoteUser".into(),
        "${localEnv:SSHPOD_FIXTURE_UID:0}".into(),
    );
    fields.insert(
        "workspaceFolder".into(),
        "/project/${devcontainerId}".into(),
    );
    fields.insert(
        "remoteEnv".into(),
        serde_json::json!({"WORK_ID":"${devcontainerId}"}),
    );
    fields.insert(
        "postCreateCommand".into(),
        serde_json::json!([
            "sh",
            "-c",
            "printf '%s' \"$1\" > named-id; printf '%s' \"$2\" > source-path",
            "sh",
            "${devcontainerId}",
            "${localWorkspaceFolder}"
        ]),
    );
    fields.insert("customizations".into(),serde_json::json!({
        "demo":{"nested":[{"id":"${devcontainerId}","folder":"${containerWorkspaceFolder}"}],"enabled":true}
    }));
    fs::write(path, serde_json::to_vec(&config)?)?;
    p.up()?;
    let id = fs::read_to_string(p.dir.join("named-id"))?;
    assert_eq!(id.len(), 64);
    assert_eq!(p.exec(&["printenv", "WORK_ID"])?.trim(), id);
    assert_eq!(
        fs::read_to_string(p.dir.join("source-path"))?,
        p.dir.display().to_string()
    );
    checked(&mut p.cli("down", &[]))?;
    let settings: serde_json::Value =
        serde_json::from_str(&checked(&mut p.cli("customizations", &["--tool", "demo"]))?)?;
    assert_eq!(
        settings,
        serde_json::json!({"nested":[{"id":id,"folder":format!("/project/{id}")}],"enabled":true})
    );
    assert!(
        !p.cli("customizations", &["--tool", "absent"])
            .output()?
            .status
            .success()
    );
    p.up()?;
    assert_eq!(p.exec(&["printenv", "WORK_ID"])?.trim(), id);
    Ok(())
}

#[test]
#[ignore = "use just test-integration for isolated Podman storage"]
fn rebuild_qualifies_replacement_before_discarding_the_original() -> Result<()> {
    let p = Project::from_fixture("replacement", "dockerfile")?;
    let dockerfile = p.dir.join(".devcontainer/Dockerfile");
    let config = p.dir.join(".devcontainer/devcontainer.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&config)?)?;
    let mount = format!("type=volume,source={}-cache,target=/cache", p.name);
    let fields = settings.as_object_mut().context("expected object")?;
    // The replacement must also be able to write the root-owned cache volume.
    fields.insert("remoteUser".into(), "root".into());
    fields.insert("mounts".into(), serde_json::json!([mount]));
    fs::write(&config, serde_json::to_vec(&settings)?)?;
    p.up()?;
    let old = p.container_id()?;
    p.exec(&[
        "sh",
        "-ec",
        "echo layer >/tmp/layer; echo volume >/cache/marker; echo source >edited",
    ])?;
    let saved = fs::read(&dockerfile)?;
    fs::write(&dockerfile, "INVALID_INSTRUCTION\n")?;
    assert!(!p.cli("rebuild", &[]).output()?.status.success());
    assert_eq!(p.container_id()?, old);
    assert_eq!(p.exec(&["cat", "/tmp/layer"])?, "layer\n");
    fs::write(&dockerfile, saved)?;
    settings
        .as_object_mut()
        .context("expected object")?
        .insert("postCreateCommand".into(), "exit 33".into());
    fs::write(&config, serde_json::to_vec(&settings)?)?;
    for was_running in [true, false] {
        if !was_running {
            checked(&mut p.cli("down", &[]))?;
        }
        let result = p.cli("rebuild", &[]).output()?;
        assert!(!result.status.success());
        assert!(String::from_utf8(result.stderr)?.contains("restored original"));
        assert_eq!(p.container_id()?, old);
        let expected = if was_running {
            "State: running"
        } else {
            "State: exited"
        };
        assert!(checked(&mut p.cli("status", &[]))?.contains(expected));
    }
    settings.as_object_mut().context("expected object")?.insert(
        "postCreateCommand".into(),
        "echo ready >/tmp/qualify".into(),
    );
    fs::write(config, serde_json::to_vec(&settings)?)?;
    fs::write(
        p.dir.join("hello.rs"),
        "fn main() { println!(\"rebuilt\"); }\n",
    )?;
    checked(&mut p.cli("rebuild", &[]))?;
    assert_ne!(p.container_id()?, old);
    assert_eq!(p.exec(&["hello-sshpod"])?, "rebuilt\n");
    assert_eq!(
        p.exec(&["cat", "/tmp/qualify", "/cache/marker", "edited"])?,
        "ready\nvolume\nsource\n"
    );
    p.exec(&["test", "!", "-e", "/tmp/layer"])?;
    assert_eq!(
        Command::new(p.root.join("bin/podman"))
            .args(["container", "exists", old.trim()])
            .status()?
            .code(),
        Some(1)
    );
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration for isolated Podman storage"]
fn rollback_preserves_and_resumes_original_startup_hooks() -> Result<()> {
    for (name, already_pending) in [("completed-hooks", false), ("pending-create", true)] {
        let p = Project::from_fixture(name, "ubuntu")?;
        let config = p.dir.join(".devcontainer/devcontainer.json");
        let original = serde_json::json!({
            "image": "docker.io/library/alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc",
            "postCreateCommand": "echo create >> /tmp/hook-trace; test -f allow",
            "postStartCommand": "echo start >> /tmp/hook-trace"
        });
        fs::write(&config, serde_json::to_vec(&original)?)?;
        if already_pending {
            assert!(!p.cli("up", &[]).output()?.status.success());
        } else {
            fs::write(p.dir.join("allow"), "")?;
            p.up()?;
        }
        let before = p.exec(&["cat", "/tmp/hook-trace"])?;
        let id = p.container_id()?;
        let mut candidate = original.clone();
        let hooks = candidate.as_object_mut().context("expected object")?;
        hooks.insert("postCreateCommand".into(), "exit 34".into());
        hooks.insert(
            "postStartCommand".into(),
            "echo candidate >> /tmp/hook-trace".into(),
        );
        fs::write(&config, serde_json::to_vec(&candidate)?)?;
        let result = p.cli("rebuild", &[]).output()?;
        assert!(!result.status.success());
        assert_eq!(p.container_id()?, id);
        assert_eq!(p.exec(&["cat", "/tmp/hook-trace"])?, before);
        fs::write(&config, serde_json::to_vec(&original)?)?;
        fs::write(p.dir.join("allow"), "")?;
        p.up()?;
        p.up()?;
        let expected = if already_pending {
            "create\ncreate\nstart\n"
        } else {
            "create\nstart\nstart\n"
        };
        assert_eq!(p.exec(&["cat", "/tmp/hook-trace"])?, expected);
        assert!(
            String::from_utf8(result.stderr)?
                .contains(&format!("sshpod up {} --provider local", p.name))
        );
    }
    Ok(())
}

#[test]
#[ignore = "use just test-integration for isolated Podman storage"]
fn rebuild_recovers_interrupted_swaps_without_rerunning_hooks() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::from_fixture("recovery", "ubuntu")?;
    let podman = p.root.join("bin/podman");
    let wrapper = p.home.join("fault-podman");
    fs::write(&wrapper, include_str!("live/rebuild_fault.sh"))?;
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
    checked(
        p.command(BINARY)
            .args(["provider", "add", "fault", "--type", "local", "--podman"])
            .arg(&wrapper),
    )?;
    checked(&mut p.cli("up", &["--provider", "fault"]))?;
    let name = p.container_name("fault")?;
    let inspect = || {
        checked(Command::new(&podman).args(["container", "inspect", "--format", "{{.Id}}", &name]))
    };
    let original = inspect()?;
    let competed = p
        .cli("rebuild", &["--provider", "fault"])
        .env("CONCURRENT_CREATE", "1")
        .output()?;
    assert!(!competed.status.success());
    assert_eq!(inspect()?, original);
    // Production records canonical names and verifies staged containers by
    // ownership and transaction labels. Do not reconstruct either name here.
    let id = p.competing_container().with_context(|| {
        format!(
            "rebuild stderr: {}",
            String::from_utf8_lossy(&competed.stderr)
        )
    })?;
    assert_ne!(id.trim(), original.trim());
    assert_eq!(
        checked(Command::new(&podman).args([
            "container",
            "inspect",
            "--format",
            "{{index .Config.Labels \"sshpod.rebuild\"}}",
            id.trim()
        ]))?
        .trim(),
        "competing"
    );
    checked(Command::new(&podman).args(["rm", "--", id.trim()]))?;
    for (operation, message) in [
        ("create", "restored original"),
        ("rename", "restored original"),
        ("rm", "finished cleanup"),
    ] {
        assert!(
            !p.cli("rebuild", &[])
                .env("INTERRUPT_AFTER", operation)
                .output()?
                .status
                .success()
        );
        for blocked in ["up", "down", "delete"] {
            let result = p.cli(blocked, &[]).output()?;
            assert!(!result.status.success(), "unexpected success of {blocked}");
            assert!(String::from_utf8(result.stderr)?.contains("interrupted rebuild"));
        }
        if operation == "rename" {
            // Interrupt recovery immediately after Podman restarts the original.
            let result = p
                .cli("rebuild", &[])
                .env("INTERRUPT_AFTER", "start")
                .output()?;
            assert!(!result.status.success());
            assert_eq!(inspect()?, original);
        }
        let recovery = p.cli("rebuild", &[]).output()?;
        assert!(recovery.status.success());
        assert!(String::from_utf8(recovery.stdout)?.contains(message));
        if operation == "rename" {
            let hint = String::from_utf8(recovery.stderr)?;
            assert!(hint.contains(&format!("sshpod up {} --provider fault", p.name)));
        }
        assert_eq!(inspect()? == original, operation != "rm");
        assert!(checked(&mut p.cli("status", &[]))?.contains("State: running"));
        p.exec(&["true"])?;
    }
    Ok(())
}

#[test]
#[ignore = "use just test-integration with @devcontainers/cli on PATH"]
fn installs_ordered_features_and_tracks_local_inputs() -> Result<()> {
    let p = Project::new("features")?;
    let lock = p.dir.join(".devcontainer/devcontainer-lock.json");
    fs::remove_file(&lock)?;
    let scripts = p.dir.join(".devcontainer/check-color");
    fs::hard_link(scripts.join("install.sh"), scripts.join("install-copy.sh"))?;
    let bin = p.home.join("bin");
    fs::create_dir(&bin)?;
    let old_cli = bin.join("devcontainer");
    fs::write(
        &old_cli,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo 0.91.0\n",
    )?;
    checked(Command::new("chmod").arg("700").arg(&old_cli))?;
    let mut paths = vec![bin];
    paths.extend(env::split_paths(
        &env::var_os("PATH").context("missing PATH")?,
    ));
    let refused = p
        .cli("up", &[])
        .env("PATH", env::join_paths(paths)?)
        .output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("0.92.0 or later"));

    p.up()?;
    assert_eq!(p.exec(&["color"])?, "my favorite color is green\n");
    assert_eq!(
        p.exec(&["cat", "/feature-message"])?,
        "with two words features project\n"
    );
    assert_eq!(
        p.exec(&["printenv", "FEATURE_BAKED_ENV"])?,
        "from Feature\n"
    );
    let id = p.container_id()?;
    assert!(p.up()?.contains("reused"));
    let link = p.dir.join(".devcontainer/check-color/linked-script");
    std::os::unix::fs::symlink(p.home.join(".gitconfig"), &link)?;
    let output = p.cli("up", &[]).output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("symlink or special file"));
    fs::remove_file(link)?;
    fs::write(
        p.dir.join(".devcontainer/check-color/install.sh"),
        "#!/bin/sh\nexit 1\n",
    )?;
    let result = p.cli("up", &[]).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("configuration drift"));
    assert_eq!(p.container_id()?, id);
    assert!(!lock.exists());
    p.host_config_unchanged()
}

#[test]
#[ignore = "use just test-integration with @devcontainers/cli on PATH"]
fn applies_runtime_settings_a_local_feature_requests() -> Result<()> {
    let p = Project::new("feature-runtime")?;
    p.up()?;
    let settings = checked(
        Command::new(p.root.join("bin/podman"))
            .args([
                "container",
                "inspect",
                "--format",
                "{{.HostConfig.Init}} {{.HostConfig.SecurityOpt}}",
            ])
            .arg(p.container_id()?),
    )?;
    assert!(settings.starts_with("true "), "{settings}");
    assert!(settings.contains("no-new-privileges"), "{settings}");
    assert!(p.up()?.contains("reused"));
    p.host_config_unchanged()
}

#[test]
#[ignore = "needs the upstream Dev Container CLI, Podman and a registry"]
fn installs_ordered_features_on_a_dockerfile_with_a_frozen_lockfile() -> Result<()> {
    let p = Project::from_fixture("locked-features", "features")?;
    let config_dir = p.dir.join(".devcontainer");
    let config_file = config_dir.join("devcontainer.json");
    let mut config: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&config_file)?)?;
    let base = config.remove("image").context("missing fixture image")?;
    let base = base.as_str().context("invalid fixture image")?;
    fs::write(
        config_dir.join("Dockerfile"),
        format!("FROM {base}\nRUN echo from-dockerfile > /base-marker\n"),
    )?;
    config.insert(
        "build".into(),
        serde_json::json!({"dockerfile":"Dockerfile"}),
    );
    fs::write(config_file, serde_json::to_vec(&config)?)?;
    let lock = p.dir.join(".devcontainer/devcontainer-lock.json");
    let original = fs::read(&lock)?;
    p.up()?;
    assert_eq!(p.exec(&["cat", "/base-marker"])?, "from-dockerfile\n");
    assert_eq!(p.exec(&["color"])?, "my favorite color is green\n");
    assert_eq!(fs::read(&lock)?, original);

    fs::write(&lock, br#"{"features":{}}"#)?;
    let stale = format!("stale-{}", p.name);
    let output = p.command(BINARY).args(["up", &stale]).output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Feature build failed"));
    assert_eq!(fs::read(&lock)?, br#"{"features":{}}"#);
    fs::write(&lock, &original)?;

    let manifest = p
        .dir
        .join(".devcontainer/check-color/devcontainer-feature.json");
    let mut metadata: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&manifest)?)?;
    metadata.insert("privileged".into(), true.into());
    fs::write(manifest, serde_json::to_vec(&metadata)?)?;
    let name = format!("rejected-{}", p.name);
    let output = p.command(BINARY).args(["up", &name]).output()?;
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Feature \"./check-color\": unsupported property \"privileged\"")
    );
    assert_eq!(p.containers(&name)?, "");
    let podman = p.root.join("bin/podman");
    assert_eq!(
        checked(Command::new(&podman).args([
            "images",
            "--filter",
            "reference=localhost/sshpod-feature-*:build",
            "--format",
            "{{.ID}}"
        ]))?,
        ""
    );
    assert_eq!(fs::read(&lock)?, original);
    p.host_config_unchanged()
}
