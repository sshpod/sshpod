//! Verify that environment values reach Podman without appearing in process
//! arguments, locally and through the SSH wrapper, without Podman or SSH.

use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

use super::{Fixture, script};

const SECRET: &str = "sentinel-91b2 it's \"quoted\" a=b caf\u{e9}";

/// A value only process arguments can carry, quoted adversarially for the
/// SSH transport.
const MULTI: &str = "first\n'second' \"$HOME\" `x`; *\r\nsentinel-91b2 \\\n";

/// Values that Podman 5.4.2 reads back verbatim from an environment file.
const VERBATIM: [(&str, &str); 14] = [
    ("VERBATIM_HASH_START", "#hash-start"),
    ("VERBATIM_HASH_INNER", "a#b"),
    ("VERBATIM_HASH_SPACE", "a #b"),
    ("VERBATIM_LEADING", " lead"),
    ("VERBATIM_TRAILING", "trail "),
    ("VERBATIM_DOUBLE", "\"dq\""),
    ("VERBATIM_SINGLE", "'sq'"),
    ("VERBATIM_BACKTICK", "`bt`"),
    ("VERBATIM_ASSIGNMENT", "x=y=z"),
    ("VERBATIM_EMPTY", ""),
    ("VERBATIM_UNICODE", "unicod\u{e9} \u{2713}"),
    ("VERBATIM_DOLLAR", "$HOME"),
    ("VERBATIM.dot", "dotted-name"),
    ("VERBATIM-dash", "dashed-name"),
];

const RECORDS: [&str; 3] = ["create-args", "exec-args", "ssh-args"];

const EXPOSED: &str =
    "contains a line break or NUL or is too long; its value is visible in process arguments";

const INTACT: &str =
    "sshpod: the private environment did not arrive intact; Podman was not started";

struct Private {
    f: Fixture,
    runtime: PathBuf,
    remote_tmp: PathBuf,
}

impl Private {
    fn new(config: &serde_json::Value) -> Result<Self> {
        let f = Fixture::new()?;
        // Each Podman process records its own PATH, LD_PRELOAD, and
        // CONTAINER_HOST before reading any environment file.
        script(
            &f.0.join("custom podman"),
            &include_str!("../fixtures/podman-lifecycle.sh").replacen(
                "cd \"$HOME\"\n",
                "cd \"$HOME\"\nprintf '%s|%s|%s\\n' \"$PATH\" \"${LD_PRELOAD-unset}\" \"${CONTAINER_HOST-unset}\" >> podman-env\n",
                1,
            ),
        )?;
        let ssh = f.0.join("ssh");
        let shim = fs::read_to_string(&ssh)?.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/ssh-args\"\n",
            1,
        );
        script(&ssh, &shim)?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            serde_json::to_vec(config)?,
        )?;
        let runtime = f.0.join("runtime");
        let remote_tmp = f.0.join("remote-tmp");
        for directory in [&runtime, &remote_tmp] {
            fs::create_dir(directory)?;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            f,
            runtime,
            remote_tmp,
        })
    }

    fn command(&self, provider: &str) -> Command {
        self.cli(provider, "up")
    }

    fn cli(&self, provider: &str, action: &str) -> Command {
        let mut command = self.f.command(provider);
        command
            .env("EXPECTED", SECRET)
            .env("EXPECTED_MULTI", MULTI)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("TMPDIR", &self.remote_tmp)
            .env_remove("LD_PRELOAD")
            .env_remove("CONTAINER_HOST")
            .args([action, "demo", "--provider", provider]);
        command
    }

    /// Replace `from` once in the fixture script `name`.
    fn patch(&self, name: &str, from: &str, to: &str) -> Result<()> {
        let path = self.f.0.join(name);
        let contents = fs::read_to_string(&path)?;
        ensure!(contents.contains(from), "{name} fixture changed");
        script(&path, &contents.replacen(from, to, 1))
    }

    fn up(&self, provider: &str) -> Result<Output> {
        Ok(self.command(provider).output()?)
    }

    fn read(&self, name: &str) -> Result<String> {
        match fs::read_to_string(self.f.0.join(name)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            result => Ok(result?),
        }
    }

    fn has_line(&self, record: &str, line: &str) -> Result<bool> {
        Ok(self
            .read(record)?
            .lines()
            .any(|candidate| candidate == line))
    }

    fn assert_nothing_left(&self) -> Result<()> {
        for directory in [&self.runtime, &self.remote_tmp] {
            assert_eq!(entries(directory)?, Vec::<String>::new());
        }
        Ok(())
    }
}

fn entries(directory: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    Ok(names)
}

/// Run `command` in a new session without a controlling terminal, as from
/// cron or CI. macOS has no setsid utility, so use Perl's POSIX module.
fn without_terminal(command: &Command) -> Command {
    let mut detached = Command::new("perl");
    detached
        .args([
            "-MPOSIX",
            "-e",
            "POSIX::setsid() or die qq(setsid: $!\n); exec { $ARGV[0] } @ARGV or die qq(exec: $!\n)",
            "--",
        ])
        .arg(command.get_program())
        .args(command.get_args());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => detached.env(key, value),
            None => detached.env_remove(key),
        };
    }
    detached
}

fn pid(child: &Child) -> Result<Pid> {
    Pid::from_raw(i32::try_from(child.id())?).context("invalid process id")
}

/// Wait for a child started in its own process group, killing the group if it
/// does not exit within a bound.
fn bounded_wait(mut child: Child) -> Result<ExitStatus> {
    let group = pid(&child)?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(child.wait()));
    match receiver.recv_timeout(Duration::from_secs(20)) {
        Ok(status) => Ok(status?),
        Err(error) => {
            kill_process_group(group, Signal::KILL)?;
            Err(error).context("sshpod did not exit in time")
        }
    }
}

fn succeeded(provider: &str, output: Output) -> Result<String> {
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{provider}: {stderr}");
    Ok(stderr)
}

#[test]
fn local_exec_delivers_env_below_a_group_writable_cache_in_a_private_directory() -> Result<()> {
    let p = Private::new(&serde_json::json!({"image": "alpine", "userEnvProbe": "none"}))?;
    let cache = p.runtime.join(".cache");
    let runtime = cache.join("runtime");
    fs::create_dir_all(&runtime)?;
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o775))?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    fs::write(p.f.0.join("state"), "running\n")?;
    let child = p
        .cli("local", "exec")
        .env("XDG_RUNTIME_DIR", &runtime)
        .args([
            "--env",
            "FOO=bar",
            "--",
            "/bin/sh",
            "-c",
            r#"test "$FOO" = bar"#,
        ])
        .process_group(0)
        .spawn()?;
    assert!(bounded_wait(child)?.success());
    assert!(p.has_line("exec-env", "FOO=bar")?);
    assert_eq!(entries(&runtime)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn values_reach_the_container_but_never_process_arguments() -> Result<()> {
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": {"CREATE_TOKEN": SECRET},
            "remoteEnv": {"HOOK_TOKEN": SECRET},
            "postCreateCommand": "test \"$HOOK_TOKEN\" = \"$EXPECTED\" && echo ok > hook-ran"
        }))?;
        let stderr = succeeded(provider, p.up(provider)?)?;
        assert_eq!(p.read("hook-ran")?, "ok\n", "{provider}");
        assert!(
            p.has_line("create-env", &format!("CREATE_TOKEN={SECRET}"))?,
            "{provider}"
        );
        for record in RECORDS {
            let arguments = p.read(record)?;
            assert!(!arguments.contains("sentinel-91b2"), "{provider} {record}");
            assert!(!arguments.contains("_TOKEN="), "{provider} {record}");
        }
        assert_eq!(p.read("ssh-args")?.is_empty(), provider == "local");
        assert!(!stderr.contains("sentinel-91b2"));
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn values_podman_reads_verbatim_travel_only_in_the_file() -> Result<()> {
    let values = serde_json::Value::Object(
        VERBATIM
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).into()))
            .collect(),
    );
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": values,
            "remoteEnv": values,
            "postCreateCommand": "env > hook-env"
        }))?;
        let stderr = succeeded(provider, p.up(provider)?)?;
        for (name, value) in VERBATIM {
            let line = format!("{name}={value}");
            assert!(p.has_line("create-env", &line)?, "{provider} {name}");
            assert!(p.has_line("exec-env", &line)?, "{provider} {name}");
            // sh cannot name these variables, so the hook cannot see them.
            if !name.contains(['.', '-']) {
                assert!(p.has_line("hook-env", &line)?, "{provider} {name}");
            }
        }
        for record in RECORDS {
            assert!(!p.read(record)?.contains("VERBATIM"), "{provider} {record}");
        }
        assert!(!stderr.contains("visible in process arguments"), "{stderr}");
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn line_breaks_fall_back_to_arguments_with_a_warning_that_omits_the_value() -> Result<()> {
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": {"CREATE_MULTI": MULTI, "CREATE_PLAIN": SECRET},
            "remoteEnv": {"MULTI": MULTI, "PLAIN": SECRET},
            "postCreateCommand": "test \"$MULTI\" = \"$EXPECTED_MULTI\" && test \"$PLAIN\" = \"$EXPECTED\" && echo ok > hook-ran"
        }))?;
        let stderr = succeeded(provider, p.up(provider)?)?;
        // The value crossed the quoted remote command byte for byte.
        assert_eq!(p.read("hook-ran")?, "ok\n", "{provider}");
        assert!(
            stderr.contains(&format!("CREATE_MULTI {EXPOSED}")),
            "{stderr}"
        );
        assert!(
            stderr
                .lines()
                .any(|line| line.contains(&format!("MULTI {EXPOSED}"))
                    && !line.contains("CREATE_MULTI")),
            "{stderr}"
        );
        assert!(!stderr.contains("PLAIN"), "{stderr}");
        assert!(!stderr.contains("sentinel-91b2"), "{stderr}");
        assert!(
            p.read("create-args")?
                .contains(&format!("--env\nCREATE_MULTI={MULTI}\n"))
        );
        assert!(
            p.read("exec-args")?
                .contains(&format!("--env\nMULTI={MULTI}\n"))
        );
        assert!(p.has_line("create-env", &format!("CREATE_PLAIN={SECRET}"))?);
        assert!(!p.read("create-env")?.contains("MULTI"));
        for record in RECORDS {
            assert!(!p.read(record)?.contains("PLAIN="), "{provider} {record}");
        }
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn private_files_are_removed_when_a_hook_fails() -> Result<()> {
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "remoteEnv": {"HOOK_TOKEN": SECRET},
            "postCreateCommand": "exit 3"
        }))?;
        let output = p.up(provider)?;
        assert!(!output.status.success(), "{provider}");
        assert!(String::from_utf8(output.stderr)?.contains("postCreateCommand failed"));
        assert!(!p.read("exec-args")?.contains("sentinel-91b2"));
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn private_file_container_commands_preserve_their_exit_status() -> Result<()> {
    for provider in ["local", "remote"] {
        for code in [124, 129, 130, 143, 255] {
            let p = Private::new(&serde_json::json!({
                "image": "alpine",
                "remoteEnv": {"HOOK_TOKEN": SECRET},
                "postCreateCommand": format!("exit {code}")
            }))?;
            let output = p.up(provider)?;
            assert!(!output.status.success(), "{provider}: {code}");
            let stderr = String::from_utf8(output.stderr)?;
            assert!(stderr.contains("postCreateCommand failed"), "{stderr}");
            assert!(stderr.contains(&format!("exit status: {code}")), "{stderr}");
            assert!(!stderr.contains("setup or delivery failed"), "{stderr}");
            assert!(!stderr.contains("unreachable"), "{stderr}");
            assert!(p.has_line("exec-env", &format!("HOOK_TOKEN={SECRET}"))?);
            assert!(!p.read("exec-args")?.contains("sentinel-91b2"));
            p.assert_nothing_left()?;
        }
    }
    Ok(())
}

#[test]
fn private_files_are_removed_when_podman_create_fails() -> Result<()> {
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": {"CREATE_TOKEN": SECRET}
        }))?;
        let output = p.command(provider).env("CREATE_EXIT", "125").output()?;
        assert!(!output.status.success(), "{provider}");
        // Podman read the file before failing, and nothing outlived it.
        assert!(p.has_line("create-env", &format!("CREATE_TOKEN={SECRET}"))?);
        assert!(!String::from_utf8(output.stderr)?.contains("sentinel-91b2"));
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn a_short_payload_over_ssh_stops_before_podman() -> Result<()> {
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "containerEnv": {"CREATE_TOKEN": SECRET}
    }))?;
    // Model a connection that loses most of the wrapper's stdin.
    let ssh = p.f.0.join("ssh");
    let shim = fs::read_to_string(&ssh)?.replacen(
        "exec /bin/sh -c \"$6\"",
        "case \"$6\" in *'did not arrive intact'*) head -c 3 | /bin/sh -c \"$6\"; exit ;; esac\nexec /bin/sh -c \"$6\"",
        1,
    );
    ensure!(shim.contains("head -c 3"), "ssh shim changed");
    script(&ssh, &shim)?;
    let output = p.up("remote")?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains(INTACT), "{stderr}");
    assert!(!stderr.contains("sentinel-91b2"), "{stderr}");
    assert!(p.read("ssh-args")?.contains("did not arrive intact"));
    assert_eq!(p.read("create-args")?, "");
    assert_eq!(p.read("create-env")?, "");
    p.assert_nothing_left()
}

#[test]
fn ssh_never_answers_a_prompt_with_the_payload_without_a_terminal() -> Result<()> {
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "containerEnv": {"CREATE_TOKEN": SECRET},
        "remoteEnv": {"HOOK_TOKEN": SECRET},
        "postCreateCommand": "test \"$HOOK_TOKEN\" = \"$EXPECTED\" && echo ok > hook-ran"
    }))?;
    // Model OpenSSH without a terminal: unless BatchMode forbids prompts, it
    // reads an answer from stdin before running the remote command.
    p.patch(
        "ssh",
        "while [ \"$1\" = -o ]; do shift 2; done\n",
        "batch=\nwhile [ \"$1\" = -o ]; do [ \"$2\" = BatchMode=yes ] && batch=1; shift 2; done\nif [ -z \"$batch\" ]; then IFS= read -r answer; printf 'prompted:%s\\n' \"$answer\" >> \"$HOME/ssh-prompts\"; fi\n",
    )?;
    succeeded("remote", without_terminal(&p.command("remote")).output()?)?;
    // The payload reached the wrapper intact, so Podman and the hook ran.
    assert_eq!(p.read("hook-ran")?, "ok\n");
    assert!(p.has_line("create-env", &format!("CREATE_TOKEN={SECRET}"))?);
    assert!(p.has_line("ssh-args", "BatchMode=yes")?);
    // Calls without a payload may still prompt; their stdin is empty.
    let prompts = p.read("ssh-prompts")?;
    ensure!(
        prompts.lines().any(|line| line == "prompted:"),
        "the prompt model never ran"
    );
    assert!(prompts.lines().all(|line| line == "prompted:"), "{prompts}");
    p.assert_nothing_left()
}

#[test]
fn local_podman_reads_an_unlinked_descriptor_while_nothing_is_on_disk() -> Result<()> {
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "containerEnv": {"CREATE_TOKEN": SECRET},
        "remoteEnv": {"HOOK_TOKEN": SECRET},
        "postCreateCommand": "test \"$HOOK_TOKEN\" = \"$EXPECTED\" && echo ok > hook-ran"
    }))?;
    // Each Podman process records its path and the private directories while
    // it runs.
    p.patch(
        "custom podman",
        "then cat \"$arg\" > create-env; fi",
        "then cat \"$arg\" > create-env; printf '%s\\n' \"$arg\" >> paths; ls -A \"$XDG_RUNTIME_DIR\" \"$TMPDIR\" >> during; fi",
    )?;
    p.patch(
        "custom podman",
        "                --env-file)\n",
        "                --env-file)\n                    printf '%s\\n' \"$2\" >> paths; ls -A \"$XDG_RUNTIME_DIR\" \"$TMPDIR\" >> during\n",
    )?;
    succeeded("local", p.up("local")?)?;
    assert_eq!(p.read("hook-ran")?, "ok\n");
    assert!(p.has_line("create-env", &format!("CREATE_TOKEN={SECRET}"))?);
    let paths = p.read("paths")?;
    assert_eq!(paths.lines().count(), 2, "{paths}");
    assert!(paths.lines().all(|path| path.starts_with("/dev/fd/")));
    // `ls` prints only the two directory headers: both were empty.
    for line in p.read("during")?.lines() {
        assert!(line.is_empty() || line.ends_with(':'), "{line}");
    }
    p.assert_nothing_left()
}

#[test]
fn interrupting_sshpod_while_local_podman_runs_leaves_nothing() -> Result<()> {
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "containerEnv": {"CREATE_TOKEN": SECRET}
    }))?;
    let started = p.f.0.join("started");
    ensure!(
        Command::new("mkfifo").arg(&started).status()?.success(),
        "mkfifo failed"
    );
    // Podman reads the file, reports that it runs, and hangs.
    p.patch(
        "custom podman",
        "        test -z \"${CREATE_EXIT:-}\" || exit \"$CREATE_EXIT\"\n",
        "        echo running > started\n        exec sleep 30\n",
    )?;
    let mut command = p.command("local");
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn()?;
    let group = pid(&child)?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(fs::read_to_string(started)));
    match receiver.recv_timeout(Duration::from_secs(20)) {
        Ok(started) => ensure!(started? == "running\n", "unexpected start record"),
        Err(error) => {
            kill_process_group(group, Signal::KILL)?;
            bail!("Podman never started: {error}");
        }
    }
    // Podman already holds the only reference to the file.
    p.assert_nothing_left()?;
    kill_process(group, Signal::INT)?;
    let status = bounded_wait(child);
    // Stop the orphaned fake Podman; it shares sshpod's process group.
    kill_process_group(group, Signal::KILL)?;
    assert!(!status?.success());
    assert!(p.has_line("create-env", &format!("CREATE_TOKEN={SECRET}"))?);
    p.assert_nothing_left()
}

#[test]
fn values_over_32_kib_fall_back_to_arguments_with_a_warning() -> Result<()> {
    let big = format!("sentinel-91b2{}", "x".repeat(32 * 1024));
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": {"BIG": big, "CREATE_PLAIN": SECRET}
        }))?;
        let stderr = succeeded(provider, p.up(provider)?)?;
        assert!(stderr.contains(&format!("BIG {EXPOSED}")), "{stderr}");
        assert!(!stderr.contains("sentinel-91b2"), "{provider}");
        assert!(
            p.read("create-args")?
                .contains(&format!("--env\nBIG={big}\n")),
            "{provider}"
        );
        assert!(!p.read("create-env")?.contains("BIG"), "{provider}");
        assert!(p.has_line("create-env", &format!("CREATE_PLAIN={SECRET}"))?);
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn post_attach_values_reach_the_hook_but_never_its_arguments() -> Result<()> {
    const SEPARATOR: &str = "=====";
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "remoteEnv": {"HOOK_TOKEN": SECRET},
            "postAttachCommand": "test \"$HOOK_TOKEN\" = \"$EXPECTED\" && echo ok > attach-ran"
        }))?;
        succeeded(provider, p.up(provider)?)?;
        // Keep every exec invocation of the session, not only the last.
        p.patch(
            "custom podman",
            "printf '%s\\n' \"$@\" > exec-args",
            &format!("printf '%s\\n' \"$@\" {SEPARATOR} >> exec-args"),
        )?;
        fs::remove_file(p.f.0.join("exec-args")).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        })?;
        succeeded(
            provider,
            p.cli(provider, "ssh").stdin(Stdio::null()).output()?,
        )?;
        assert_eq!(p.read("attach-ran")?, "ok\n", "{provider}");
        let records = p.read("exec-args")?;
        let invocations = records.split(&format!("{SEPARATOR}\n")).collect::<Vec<_>>();
        let hook = invocations
            .iter()
            .find(|args| args.contains("attach-ran"))
            .context("postAttachCommand never ran")?;
        assert!(hook.contains("--env-file\n"), "{provider}");
        assert!(!hook.contains("sentinel-91b2"), "{provider}");
        assert!(!hook.contains("HOOK_TOKEN="), "{provider}");
        // Local sessions also read a descriptor; interactive SSH sessions
        // keep values in arguments (documented residual).
        assert_eq!(
            records.contains("sentinel-91b2"),
            provider == "remote",
            "{records}"
        );
        p.assert_nothing_left()?;
    }
    Ok(())
}

#[test]
fn variables_podman_itself_reads_reach_only_the_container() -> Result<()> {
    const VALUES: [(&str, &str); 3] = [
        ("PATH", "/sentinel/bin:/usr/bin:/bin"),
        ("LD_PRELOAD", "/sentinel/preload.so"),
        ("CONTAINER_HOST", "unix:///sentinel/podman.sock"),
    ];
    let values = serde_json::Value::Object(
        VALUES
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).into()))
            .collect(),
    );
    for provider in ["local", "remote"] {
        let p = Private::new(&serde_json::json!({
            "image": "alpine",
            "containerEnv": values,
            "remoteEnv": values,
            "postCreateCommand": "printf '%s|%s|%s\\n' \"$PATH\" \"$LD_PRELOAD\" \"$CONTAINER_HOST\" > hook-env"
        }))?;
        succeeded(provider, p.up(provider)?)?;
        for (name, value) in VALUES {
            assert!(
                p.has_line("create-env", &format!("{name}={value}"))?,
                "{provider} {name}"
            );
        }
        assert_eq!(
            p.read("hook-env")?,
            "/sentinel/bin:/usr/bin:/bin|/sentinel/preload.so|unix:///sentinel/podman.sock\n",
            "{provider}"
        );
        let host = format!("{}|unset|unset", super::provider_fixture::path(&p.f));
        let records = p.read("podman-env")?;
        ensure!(!records.is_empty(), "{provider}: Podman never ran");
        for record in records.lines() {
            assert_eq!(record, host, "{provider}");
        }
    }
    Ok(())
}

#[test]
fn multi_line_hook_values_are_reported_only_when_a_hook_runs() -> Result<()> {
    let warning = format!("K {EXPOSED}");
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "remoteEnv": {"K": "a\nb"}
    }))?;
    for _ in 0..2 {
        let stderr = succeeded("local", p.up("local")?)?;
        assert!(!stderr.contains(EXPOSED), "{stderr}");
    }
    let p = Private::new(&serde_json::json!({
        "image": "alpine",
        "remoteEnv": {"K": "a\nb"},
        "postCreateCommand": "true"
    }))?;
    let stderr = succeeded("local", p.up("local")?)?;
    assert_eq!(stderr.matches(&warning).count(), 1, "{stderr}");
    // The running container has no pending hook.
    let stderr = succeeded("local", p.up("local")?)?;
    assert!(!stderr.contains(EXPOSED), "{stderr}");
    Ok(())
}
