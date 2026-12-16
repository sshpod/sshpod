//! Offline integration coverage starting at the embedded transport actions.
//! The test build substitutes a synthetic pinned release. All acquisition,
//! verification, provider transport, Podman argv, and cleanup still run.

use std::{
    env, fs,
    io::{self, Write},
    os::{
        fd::OwnedFd,
        unix::fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    cli::actions::ssh_config::{self, AuthorizationOptions, EntryDestination},
    companion::cache,
    config::TempDir,
    provider::probe,
};

const WORKER: &str = "companion_runtime_tests::cli_worker";
const ID: &str = "a0867132a0867132a0867132a0867132a0867132a0867132a0867132a0867132";
const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA fixture\n";
const BANNER: &[u8] = b"SSH-2.0-sshpod-agent_fixture\r\n";

#[path = "../companion_telemetry.rs"]
mod telemetry;

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = TempDir::new()?;
        let root = temp.path().canonicalize()?;
        for directory in ["client-runtime", "config/sshpod", "home", "project", "temp"] {
            fs::create_dir_all(root.join(directory))?;
        }
        for (name, source) in [
            (
                "podman",
                include_str!("../../fixtures/companion/session-podman.sh"),
            ),
            (
                "agent",
                include_str!("../../fixtures/companion/session-agent.sh"),
            ),
            (
                "probe",
                include_str!("../../fixtures/companion/session-probe.sh"),
            ),
            ("ssh", include_str!("../../fixtures/companion/ssh.sh")),
            ("head", include_str!("../../fixtures/companion/head.sh")),
        ] {
            script(&root.join(name), source)?;
        }
        // Model Linux utilities when the simulated provider runs on macOS.
        if cfg!(target_os = "macos") {
            // The production reader resets PATH. Use the simulated provider's
            // trusted directory so the reader sees GNU tools, ahead of shims.
            let bin = root.join("provider-bin");
            fs::create_dir_all(bin.join("transport"))?;
            script(
                &bin.join("transport/ssh"),
                include_str!("../../fixtures/provider-ssh.py"),
            )?;
            let search = env::var_os("PATH").context("missing fixture PATH")?;
            for name in ["timeout", "head"] {
                let program = env::split_paths(&search)
                    .map(|directory| directory.join(name))
                    .find(|program| program.is_absolute() && program.is_file())
                    .with_context(|| {
                        format!("the simulated Linux provider needs {name} on PATH")
                    })?;
                symlink(program, bin.join(name))?;
            }
            script(
                &root.join("mv"),
                "#!/bin/sh\nif [ \"$1\" = -fT ]; then shift; set -- -f \"$@\"; fi\nexec /bin/mv \"$@\"\n",
            )?;
        }
        script(
            &root.join("curl"),
            "#!/bin/sh\ntouch \"$FIXTURE/network-download\"\nexit 89\n",
        )?;
        fs::write(root.join("login.pub"), KEY)?;
        fs::write(
            root.join("project/.devcontainer.json"),
            r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","remoteEnv":{"MODE":"hi there","SSHPOD_WORKSPACE_FOLDER":"/overridden","SSHPOD_WORKSPACE_ID":"overridden","REMOTE_CONTAINERS":"false"},"postAttachCommand":"exit 88"}"#,
        )?;
        let dir = root.display();
        fs::write(
            root.join("config/sshpod/config.yaml"),
            format!(
                "sshpodAgent:\n  releaseDir: '{dir}/releases'\nproviders:\n  local:\n    type: local\n    podman: '{dir}/podman'\n  remote:\n    type: ssh\n    host: fixture\n    podman: '{dir}/podman'\nworkspaces:\n  demo:\n    targets:\n      local:\n        source: '{dir}/project'\n      remote:\n        source: '{dir}/project'\n"
            ),
        )?;
        cache::prepare_session_fixture(&root.join("releases"))?;
        Ok(Self { _temp: temp, root })
    }

    fn command(&self, provider: &str, action: &str) -> Result<Command> {
        let executable = env::current_exe()?;
        let search = env::var_os("PATH").context("missing fixture PATH")?;
        let transport = cfg!(target_os = "macos").then(|| self.root.join("provider-bin/transport"));
        let path = env::join_paths(
            transport
                .into_iter()
                .chain(std::iter::once(self.root.clone()))
                .chain(env::split_paths(&search)),
        )?;
        let mut command = Command::new(&executable);
        command
            .args(["--exact", WORKER, "--nocapture", "--quiet"])
            .env("PATH", path)
            .env("FIXTURE_TEST_EXE", executable)
            .env("FIXTURE", &self.root)
            .env("FIXTURE_PROVIDER", provider)
            .env("FIXTURE_ACTION", action)
            .env("CID", ID)
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_CACHE_HOME", self.root.join("client-cache"))
            .env("XDG_RUNTIME_DIR", self.root.join("client-runtime"))
            .env_remove("FIXTURE_CONTAINER_STATE")
            .env_remove("FIXTURE_ECHO_STDIN")
            .env_remove("ENV")
            .stdin(Stdio::null());
        Ok(command)
    }

    fn check_paths(&self, ephemeral: bool) -> Result<()> {
        let environment = fs::read_to_string(self.root.join("server-environment"))?;
        let mut lines = environment.lines();
        let path = Path::new(lines.next().context("missing staged path")?);
        assert_eq!(
            lines.collect::<Vec<_>>(),
            ["/work tree", "true", "demo", "fixture", "true"]
        );
        if ephemeral {
            assert!(path.starts_with(self.root.join("temp")));
            assert_eq!(fs::read_dir(self.root.join("temp"))?.count(), 0);
        } else {
            assert!(path.starts_with(self.root.join("state")));
            assert!(path.is_file());
        }
        assert!(!self.root.join("network-probe").exists());
        assert!(!self.root.join("network-download").exists());
        Ok(())
    }
}

fn script(path: &Path, source: &str) -> Result<()> {
    fs::write(path, source)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn success(output: Output) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

#[test]
fn authorization_precedes_embedded_banner_and_detects_login_user() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        let output = success(probe::fixture_output(
            f.command(provider, "authorize")?,
            "embedded SSH authorization fixture",
        )?)?;
        let host = String::from_utf8(output)?;
        assert!(host.contains(&format!("Host demo.{provider}.sshpod\n")));
        assert!(host.contains("  User developer\n"));
        assert!(host.contains(&format!(
            " ssh-proxy demo --provider {provider} --sshpod-agent\n"
        )));
        assert_eq!(
            fs::read_to_string(f.root.join("home/.ssh/authorized_keys"))?,
            KEY
        );
        f.check_paths(false)?;
    }
    Ok(())
}

#[test]
fn banner_failure_points_to_keys_and_staging() -> Result<()> {
    let f = Fixture::new()?;
    let output = probe::fixture_output(
        f.command("local", "check")?,
        "embedded banner failure fixture",
    )?;
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "sshpod-agent",
        "~/.ssh/authorized_keys",
        "--authorize-key",
        "writable, executable staging",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    Ok(())
}

#[test]
fn host_network_proxy_streams_on_both_providers_and_cleans_up_ephemeral_staging() -> Result<()> {
    let payload = b"client\x00\xff\r\n";
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        fs::write(f.root.join("state"), "")?;
        fs::write(f.root.join("runtime"), "")?;
        fs::create_dir(f.root.join("home/.ssh"))?;
        fs::write(f.root.join("home/.ssh/authorized_keys"), KEY)?;
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(payload)?;
        drop(writer);
        let mut command = f.command(provider, "proxy")?;
        command
            .env("FIXTURE_ECHO_STDIN", "yes")
            .stdin(OwnedFd::from(reader));
        let output = success(probe::fixture_output(
            command,
            "embedded SSH proxy fixture",
        )?)?;
        // The Rust test harness writes its progress before the provider owns
        // stdout. The server banner and everything after it are binary data.
        let banner = output
            .windows(BANNER.len())
            .position(|part| part == BANNER)
            .context("missing embedded SSH banner")?;
        assert_eq!(
            output.get(banner + BANNER.len()..),
            Some(payload.as_slice())
        );
        f.check_paths(true)?;
        if provider == "remote" {
            assert_eq!(
                fs::read_to_string(f.root.join("uploads")).context("missing SSH upload log")?,
                "upload\n"
            );
            assert_eq!(
                fs::read_to_string(f.root.join("ssh-container-stdin"))?.trim(),
                "0"
            );
        }
    }
    Ok(())
}

#[test]
fn a_failed_session_launch_retires_ephemeral_staging() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.root.join("state"), "")?;
    fs::write(f.root.join("runtime"), "")?;
    // Only the client session uses this path for its private env descriptor.
    // The simulated container selects its own separate temporary directory.
    let mut command = f.command("local", "proxy")?;
    command
        .env_remove("XDG_RUNTIME_DIR")
        .env("TMPDIR", f.root.join("state"));
    let output = probe::fixture_output(command, "failed embedded SSH session fixture")?;
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("cannot create a private directory"),
        "{error}"
    );
    assert!(f.root.join("cleanup-ran").is_file());
    assert!(!f.root.join("server-environment").exists());
    assert_eq!(fs::read_dir(f.root.join("temp"))?.count(), 0);
    Ok(())
}

#[test]
fn successful_banner_probe_allows_ephemeral_cleanup_at_eof() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(f.root.join("state"), "")?;
    fs::write(f.root.join("runtime"), "")?;
    fs::create_dir(f.root.join("home/.ssh"))?;
    fs::write(f.root.join("home/.ssh/authorized_keys"), KEY)?;
    let mut command = f.command("remote", "check")?;
    command.env("FIXTURE_ECHO_STDIN", "yes");
    success(probe::fixture_output(
        command,
        "embedded banner EOF fixture",
    )?)?;
    f.check_paths(true)
}

#[test]
fn cli_worker() -> Result<()> {
    let Ok(action) = env::var("FIXTURE_ACTION") else {
        return Ok(());
    };
    let root = PathBuf::from(env::var_os("FIXTURE").context("missing fixture root")?);
    let provider = env::var("FIXTURE_PROVIDER")?;
    let _cancelled = crate::cli::enable_probe_signals();
    cache::use_session_fixture()?;
    match action.as_str() {
        "authorize" | "check" => {
            ensure!(
                ssh_config::SESSION_TEST_EXECUTABLE
                    .set(root.join("probe"))
                    .is_ok(),
                "test probe already initialized"
            );
            let files = [root.join("login.pub")];
            ssh_config::execute_companion(
                "demo",
                Some(&provider),
                &AuthorizationOptions {
                    port: None,
                    sshd_config: None,
                    user: None,
                    forward_agent: false,
                    check: true,
                    agent: false,
                    files: if action == "authorize" { &files } else { &[] },
                },
                EntryDestination::Stdout,
            )
        }
        "proxy" | "probe" => {
            ssh_config::proxy_companion_checked("demo", Some(&provider), action == "probe")
        }
        "health-text" | "health-json" | "plain-json" | "monitor" => {
            telemetry::run_action(&provider, &action)
        }
        _ => bail!("unexpected companion session fixture action"),
    }
}
