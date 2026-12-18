//! Exercise CLI, transport and real shell scripts. Substitute just the
//! container's procfs evidence and optional faults in the fake engine.
use crate::Patch as _;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde_json::{Value, json};

use super::{Fixture, script};

#[path = "secrets/coordinator.rs"]
mod coordinator;
#[path = "secrets/mappings.rs"]
mod mappings;

const CONTENT: &[u8] = b"ephemeral-marker\0\x10\x11\n";

fn fixture() -> Result<Fixture> {
    install_runtime(Fixture::new()?)
}

fn install_runtime(f: Fixture) -> Result<Fixture> {
    fs::create_dir(f.0.join("s"))?;
    fs::write(f.0.join("state"), "running")?;
    fs::write(f.0.join("started-at"), "2026-01-01T00:00:01Z")?;
    fs::write(f.0.join("input"), CONTENT)?;
    fs::write(f.0.join("empty"), "")?;
    fs::write(f.0.join("fdinfo"), "mnt_id:\t42\n")?;
    let podman = include_str!("../fixtures/podman-lifecycle.sh")
        .patch("> exec-args", ">> exec-args")
        .patch("cd \"$HOME\"",r#"cd "$HOME"
printf '%s\n' "$1" >> invocations
stall() { echo "$$" > held; exec sleep 30; }
case "$1:$2" in
   info:*) if [ "$FAULT" = info ]; then stall; fi ;;
   container:inspect) case "$4" in
        *NetworkMode*) if [ "$FAULT" = service ]; then
            case "$4" in *'.Mounts'*'eq .Type "tmpfs"'*'.Destination'*) ;; *) exit 94 ;; esac
            printf '{"Tmpfs":["%s/s",null]}' "$HOME"; exit
            fi ;;
        *HostConfig.Tmpfs*) test "$5" = "$CID"
            if [ "$FAULT" = inspect ]; then stall; fi
            if [ "$FAULT" = resize-input ]; then : > input; fi
            if [ "$FAULT" = service ]; then
                case "$4" in *'.Mounts'*'eq .Type "tmpfs"'*'.Destination'*) ;; *) exit 94 ;; esac
                printf '["%s/s",null]' "$HOME"; exit
            fi
            printf '["%s/s","/var/cache/build+data",null]' "$HOME"; exit ;;
        *) if [ "$FAULT" = initial ]; then stall; fi ;;
   esac ;;
   exec:*) test "$2 $3" = "-i --detach-keys="
       case "$FAULT" in
          mapped) test "$4 $5 $6" = "--user 123:456 $CID" ;;
          implicit) test "$4" = "$CID" ;;
          changed) test "$4 $5 $6" = "--user replacement $CID" ;;
          *) test "$4 $5 $6" = "--user developer $CID" ;;
       esac ;;
esac"#)
        .patch("        exec \"$@\" ;;",r#"        test "$1 $2 $4" = "/bin/sh -c sh"
        printf '%s\n' "$5" >> operations
        if [ "$FAULT" = evidence ]; then stall; fi
        # Adapt the simulated procfs paths, leaving the scripts' stdin intact.
        prog=$(printf '%s\n' "$3" | sed -e 's|/proc/self/mountinfo|"$HOME/mountinfo"|g' -e 's|/proc/self/fdinfo/3|"$HOME/fdinfo"|g')
        shift 3
        if [ "$2" = file ] && [ "$FAULT" = interrupt ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/exec cat >\&3/head -c 4 >\&3; exit 255/')
        elif [ "$2" = file ] && [ "${FAULT%%-*}" = short ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/exec cat >\&3/head -c 4 >\&3/')
        elif [ "$2" = file ] && [ "$FAULT" = hold ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|exec cat >\&3|: > "$HOME/held"; while [ ! -f "$HOME/release" ]; do sleep 0.05; done; exec cat >\&3|')
        elif [ "$2" = file ] && [ "$FAULT" = slow ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|exec cat >\&3|sleep 0.55; cat >\&3 \&\& echo done >> "$HOME/completed"|')
        elif [ "$2" = file ] && [ "$FAULT" = changed-mount ] && [ "$4" = empty ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|exec cat >\&3|cat >\&3 \&\& set +C \&\& echo "mnt_id: 43" > "$HOME/fdinfo"|')
        elif [ "$2" = status ] && [ "$FAULT" = pause-scan ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|if ! exists "$gen"; then|pause_scan; if ! exists "$gen"; then|')
        elif [ "$2" = status ] && [ "$FAULT" = churn ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/if current; then state=current; fi/if [ "$attempt" = 1 ] || [ "$attempt" = 3 ]; then state=current; fi/')
        elif [ "$2" = status ] && [ "$FAULT" = oversized ]; then
            printf '%070000d' 1; exit 0
        elif [ "$2" = put ] && [ "$FAULT" = disconnect ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/^reply=published$/exit 255/')
        elif [ "$2" = rm ] && [ "$FAULT" = lost-rm ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/^    reply=removed$/    exit 255/')
        elif [ "$2" = rm ] && [ "$FAULT" = delay-rm ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/^    reply=removed$/    : > held; read -r ignored; reply=removed/')
        elif [ "$FAULT" = stalled-ack ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/^    if \[ -n "\$reply" \]; then/    echo "$$" > held; exec sleep 30; &/')
        elif [ "$FAULT" = stalled-exit ] || [ "$FAULT" = stalled-error ]; then
            if [ "$FAULT" = stalled-error ]; then
                prog=$(printf '%s\n' "$prog" | sed 's/^reply=published$/reply=unknown/;s/^    reply=removed$/    reply=cleanup/')
            fi
            # Wait for client EOF so SIGINT cannot race its read of the reply.
            prog=$(printf '%s\n' "$prog" | sed 's/^    exit "\$result"$/    exec 1>\&-; read -r ignored || :; echo "$$" > held; exec sleep 30/')
        elif [ "$FAULT" = wc-error ]; then
            prog=$(printf '%s\n' "$prog" | sed 's/wc -c < "\$file"/&; exit 1/')
        elif [ "$2" = put ] && [ "${FAULT%%-*}" = init ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|> "$init/meta"|> "$init/missing/meta"|')
        elif [ "$2" = file ] && [ "$FAULT" = extra ] && [ "$4" = input ]; then
            prog=$(printf '%s\n' "$prog" | sed 's|exec cat >\&3|: > "input empty"; exec cat >\&3|')
        elif [ "$2" = status ] && [ "$FAULT" = hostile ]; then
            printf 'secrets-v1\nbad\033[2J\nend\n'; exit 0
        fi
        exec /bin/sh -c ". \"$HOME/faults.sh\"
$prog" "$@" ;;"#);
    fs::write(f.0.join("faults.sh"), FAULTS)?;
    script(&f.0.join("custom podman"), &podman)?;
    mount(&f, "tmpfs")?;
    Ok(f)
}

const FAULTS: &str = r#"
mkdir() {
    if [ "$FAULT" = lock ] && [ "$3" = "$HOME/s/.sshpod-secret-v1.lock" ]; then return 1; fi
    command mkdir "$@" || return 1
    case "$FAULT:$3" in
        signal-lock:*.lock|signal-init:*.init) kill -TERM "$$" ;;
    esac
}
ln() {
    if [ "$FAULT" = full ]; then return 1; fi
    command ln "$@" || return 1
    case "$FAULT:$3" in signal-link:*.sshpod-next-*) kill -TERM "$$" ;; esac
}
pause_scan() {
    : > held
    n=0
    while [ ! -f release ]; do
        [ "$n" -lt 250 ] || exit 1
        sleep 0.02
        n=$((n+1))
    done
}
rmdir() {
    case "$FAULT:$1" in
        ready-retained:*/files|unlock:*.lock|init-retained:*.init|short-retained:*/files|final:*/.sshpod-secret-v1-*[a-f0-9]) return 1 ;;
    esac
    command rmdir "$@"
}
mv() {
    if [ "$FAULT" = no-t ] && [ "$1" = -T ]; then return 1; fi
    if [ "$3" = "$HOME/s/app" ]; then
        case "$FAULT" in
            rename) return 1 ;;
            before-switch) kill -TERM "$$"; return 1 ;;
            after-switch) command mv "$@" && kill -TERM "$$"; return 1 ;;
        esac
    fi
    command mv "$@" || return 1
    case "$FAULT:$2" in
        signal-stage:*.init) kill -TERM "$$" ;;
        ready-stalled:*.init) echo "$$" > held; exec sleep 30 ;;
        ready*:*.init) echo "$$" > held; read -r ignored || : ;;
    esac
}
"#;

fn mount(f: &Fixture, kind: &str) -> Result<()> {
    fs::write(
        f.0.join("mountinfo"),
        format!("42 1 0:3 / {}/s rw - {kind} none rw\n", f.0.display()),
    )?;
    Ok(())
}

fn base(f: &Fixture, provider: &str) -> Command {
    let mut cli = f.command(provider);
    cli.current_dir(&f.0)
        .env("FAULT", "")
        .env("MAPPING_INFO", "false")
        .env(
            "RUNTIME_RESULT",
            json!({"Tmpfs":[f.0.join("s"),"/var/cache/build+data",null]}).to_string(),
        );
    cli
}

fn command(f: &Fixture, provider: &str, args: &[&str]) -> Command {
    let mut cli = base(f, provider);
    cli.args(args).args(["--provider", provider]);
    if args.first() == Some(&"secret") {
        cli.arg("--to").arg(f.0.join("s/app"));
    }
    cli
}

fn put(f: &Fixture, provider: &str) -> Command {
    command(f, provider, &["secret", "put", "demo", "input", "empty"])
}

fn check(result: Output, success: bool) -> Result<String> {
    let text = format!(
        "{}{}",
        String::from_utf8(result.stdout)?,
        String::from_utf8(result.stderr)?
    );
    ensure!(
        !text.contains("ephemeral-marker") && !text.contains('\x1b'),
        "private output disclosed"
    );
    ensure!(
        result.status.success() == success,
        "unexpected exit {} {text}",
        result.status
    );
    Ok(text)
}

#[test]
fn refuses_invalid_files_overlay_restart_and_busy_before_file_exec() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        fs::File::create(f.0.join("large"))?.set_len(1 << 20)?;
        let result =
            command(&f, provider, &["secret", "put", "demo", "large", "input"]).output()?;
        assert!(check(result, false)?.contains("1 MiB"));
        assert!(!f.0.join("invocations").exists());
        mount(&f, "overlay")?;
        assert!(check(put(&f, provider).output()?, false)?.contains("tmpfs"));
        mount(&f, "tmpfs")?;
        check(
            put(&f, provider).env("LIVENESS", "restart").output()?,
            false,
        )?;
        fs::create_dir(f.0.join("s/.sshpod-secret-v1.lock"))?;
        assert!(check(put(&f, provider).output()?, false)?.contains("busy"));
        assert_eq!(fs::read_to_string(f.0.join("operations"))?, "put\nput\n");
    }
    Ok(())
}

#[test]
fn interrupted_file_cleans_stage_and_lost_publish_ack_preserves_set() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = fixture()?;
        check(put(&f, provider).env("FAULT", "interrupt").output()?, false)?;
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
        let short = check(put(&f, provider).env("FAULT", "short").output()?, false)?;
        assert!(short.contains("incomplete"), "{short}");
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
        let error = check(
            put(&f, provider).env("FAULT", "disconnect").output()?,
            false,
        )?;
        assert!(error.contains("publication outcome unknown"), "{error}");
        let status = recover(&f, provider, &error)?;
        assert_eq!(status.pointer("/secrets/0/current"), Some(&json!(true)));
        assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
        assert_eq!(fs::metadata(f.0.join("s/app/empty"))?.len(), 0);
        let args = fs::read_to_string(f.0.join("exec-args"))?;
        assert!(!args.contains("ephemeral-marker"));
        let operations = fs::read_to_string(f.0.join("operations"))?;
        assert_eq!(
            args.matches("exec\n-i\n--detach-keys=\n").count(),
            operations.lines().count()
        );
        assert!(operations.matches("file\n").count() >= 5);
        check(put(&f, provider).env("FAULT", "interrupt").output()?, false)?;
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 2);
        assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
    }
    Ok(())
}

#[test]
fn removal_rejects_foreign_link_and_is_idempotent() -> Result<()> {
    let f = fixture()?;
    let remove = || command(&f, "local", &["secret", "rm", "demo"]).output();
    let link = f.0.join("s/app");
    symlink(f.0.join("project"), &link)?;
    assert!(check(remove()?, false)?.contains("unmanaged"));
    assert!(link.is_symlink());
    fs::remove_file(link)?;
    check(put(&f, "local").output()?, true)?;
    check(remove()?, true)?;
    check(remove()?, true)?;
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    Ok(())
}

#[test]
fn only_explicit_status_probes_metadata_text_and_json() -> Result<()> {
    let f = fixture()?;
    let status = |args: &[&str]| {
        command(&f, "remote", &["status", "demo"])
            .args(args)
            .output()
    };
    let plain = check(status(&["--output", "json"])?, true)?;
    assert!(
        serde_json::from_str::<Value>(&plain)?
            .get("secrets")
            .is_none()
    );
    assert!(!f.0.join("operations").exists());
    let baseline = fs::read_to_string(f.0.join("invocations"))?;
    fs::write(f.0.join("invocations"), "")?;
    assert!(check(status(&["--secrets"])?, true)?.contains("Secrets: none"));
    let probes = fs::read_to_string(f.0.join("invocations"))?;
    assert_eq!(probes.matches("exec\n").count(), 1);
    assert_eq!(probes.patch("exec\n", ""), baseline);
    check(put(&f, "remote").output()?, true)?;
    let text = check(status(&["--secrets"])?, true)?;
    assert!(text.contains(&format!("Secrets: {}/s/app", f.0.display())));
    assert!(text.contains("Entries: input, empty") && text.contains("Age: "));
    let data = check(status(&["--secrets", "--output", "json"])?, true)?;
    let value: Value = serde_json::from_str(&data)?;
    let set = value.pointer("/secrets/0").context("missing secret set")?;
    assert_eq!(set.get("entries"), Some(&json!(["input", "empty"])));
    assert_eq!(set.get("current"), Some(&json!(true)));
    assert_eq!(set.get("path"), Some(&json!(f.0.join("s/app"))));
    assert!(set.get("age_seconds").is_some_and(Value::is_u64));
    let oversized = command(
        &f,
        "remote",
        &["status", "demo", "--secrets", "--output", "json"],
    )
    .env("FAULT", "oversized")
    .output()?;
    assert_eq!(
        serde_json::from_str::<Value>(&check(oversized, true)?)?.get("secrets"),
        Some(&Value::Null)
    );
    let hostile = command(&f, "remote", &["status", "demo", "--secrets"])
        .env("FAULT", "hostile")
        .output()?;
    assert!(check(hostile, true)?.contains("Secrets: unavailable"));
    Ok(())
}

fn interrupted(f: &Fixture, cmd: &mut Command) -> Result<String> {
    check(interrupt_with(f, cmd, kill_process)?, false)
}

fn interrupt_with(
    f: &Fixture,
    cmd: &mut Command,
    send: fn(Pid, Signal) -> rustix::io::Result<()>,
) -> Result<Output> {
    let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f.0.join("held").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    let signal = send(Pid::from_child(&child), Signal::INT);
    let output = child.wait_with_output()?;
    signal?;
    ensure!(f.0.join("held").exists(), "fixture never blocked");
    ensure!(
        start.elapsed() < Duration::from_secs(4),
        "slow cancellation"
    );
    Ok(output)
}

#[test]
fn signal_cancels_blocked_file_without_publishing() -> Result<()> {
    let f = fixture()?;
    fs::File::create(f.0.join("input"))?.set_len(1 << 20)?;
    let error = interrupted(&f, put(&f, "local").env("FAULT", "hold"))?;
    assert!(error.contains("interrupted"), "{error}");
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    Ok(())
}

#[test]
fn complete_replacement_at_both_limits_and_recovery_guidance() -> Result<()> {
    let f = fixture()?;
    let mut cli = command(&f, "remote", &["secret", "put", "demo"]);
    for n in 0..64 {
        let name = format!(".{n:099}");
        fs::File::create(f.0.join(&name))?.set_len(16384)?;
        cli.arg(name);
    }
    check(cli.output()?, true)?;
    let app = f.0.join("s/app");
    assert_eq!(fs::read_dir(&app)?.count(), 64);
    check(put(&f, "remote").output()?, true)?;
    assert_eq!(fs::read_dir(&app)?.count(), 2);
    assert_eq!(fs::metadata(&app)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(app.join("input"))?.permissions().mode() & 0o777,
        0o600
    );
    fs::write(f.0.join("project/.devcontainer.json"), "{")?;
    for args in [
        &["secret", "rm", "demo"][..],
        &["status", "demo", "--secrets"],
    ] {
        assert!(check(command(&f, "remote", args).output()?, false)?.contains("sshpod down"));
    }
    assert!(app.is_symlink());
    Ok(())
}

fn recover(f: &Fixture, provider: &str, error: &str) -> Result<Value> {
    let args = error
        .split_once("sshpod status ")
        .context("missing recovery command")?
        .1
        .lines()
        .next()
        .context("missing arguments")?;
    let output = base(f, provider)
        .arg("status")
        .args(args.split_ascii_whitespace())
        .args(["--output", "json"])
        .output()?;
    let result: Value = serde_json::from_str(&check(output, true)?)?;
    assert_eq!(result.get("provider"), Some(&json!(provider)));
    assert_eq!(result.get("workspace"), Some(&json!("demo")));
    Ok(result)
}

fn remove(f: &Fixture) -> Command {
    command(f, "local", &["secret", "rm", "demo"])
}

fn status(f: &Fixture) -> Command {
    command(f, "local", &["status", "demo", "--secrets"])
}

fn interrupt_selection(f: &Fixture, prompt: &str, args: &[&str]) -> Result<()> {
    const DRIVER: &str = r"import os, pty, select, signal, subprocess, sys
master, slave = pty.openpty()
prompt = sys.argv[1].encode()
p = subprocess.Popen(sys.argv[2:], stdin=slave, stderr=slave)
try:
    text = b''
    while prompt not in text:
        if not select.select([master], [], [], 5)[0]:
            raise RuntimeError(f'{prompt!r} prompt did not arrive')
        text += os.read(master, 4096)
    p.send_signal(signal.SIGINT)
    if p.wait(timeout=4) != -signal.SIGINT:
        raise RuntimeError('expected default SIGINT termination')
finally:
    if p.poll() is None:
        p.kill()
        p.wait()
";
    let output = f
        .command_with("local", Command::new("python3"))
        .current_dir(&f.0)
        .env("FAULT", "")
        .args([
            "-c",
            DRIVER,
            prompt,
            env!("CARGO_BIN_EXE_sshpod"),
            "secret",
            "put",
            "demo",
            "input",
            "--to",
        ])
        .arg(f.0.join("s/app"))
        .args(args)
        .output()?;
    check(output, true)?;
    assert!(!f.0.join("operations").exists());
    Ok(())
}

#[test]
fn sigint_terminates_interactive_provider_selection() -> Result<()> {
    let f = fixture()?;
    interrupt_selection(&f, "Select provider", &[])?;
    assert!(!f.0.join("invocations").exists());
    Ok(())
}

#[test]
fn sigint_terminates_interactive_configuration_selection() -> Result<()> {
    let f = fixture()?;
    let config = f.0.join("project/.devcontainer.json");
    for name in ["one", "two"] {
        let dir = f.0.join("project/.devcontainer").join(name);
        fs::create_dir_all(&dir)?;
        fs::copy(&config, dir.join("devcontainer.json"))?;
    }
    fs::remove_file(config)?;
    interrupt_selection(&f, "Select configuration", &["--provider", "local"])
}

#[test]
fn initial_ownership_inspection_keeps_default_sigint_termination() -> Result<()> {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    let f = fixture()?;
    // Terminal Ctrl-C reaches both sshpod and the foreground ownership probe.
    let output = interrupt_with(
        &f,
        put(&f, "local").env("FAULT", "initial").process_group(0),
        kill_process_group,
    )?;
    assert_eq!(output.status.signal(), Some(signal_hook::consts::SIGINT));
    assert!(!f.0.join("operations").exists());
    check(put(&f, "local").output()?, true)?;
    Ok(())
}

#[test]
fn sigint_cancels_secret_inspections_before_coordinator_and_releases_lock() -> Result<()> {
    for fault in ["info", "inspect"] {
        let f = fixture()?;
        let error = interrupted(&f, put(&f, "local").env("FAULT", fault))?;
        assert!(error.contains("interrupted"), "{fault} {error}");
        let pid = fs::read_to_string(f.0.join("held"))?;
        assert!(
            !Command::new("kill")
                .args(["-0", pid.trim()])
                .output()?
                .status
                .success(),
            "{fault}"
        );
        assert!(!f.0.join("operations").exists());
        check(put(&f, "local").output()?, true)?;
    }
    Ok(())
}

#[test]
fn reads_client_contents_after_inspection_and_before_starting_coordinator() -> Result<()> {
    let f = fixture()?;
    let error = check(
        put(&f, "local").env("FAULT", "resize-input").output()?,
        false,
    )?;
    assert!(error.contains("changed length"), "{error}");
    assert!(!f.0.join("operations").exists());
    Ok(())
}

#[test]
fn inspection_timeout_disconnection_and_remote_mode_are_distinct() -> Result<()> {
    let f = fixture()?;
    for (key, value, message) in [
        ("MAPPING_INFO_EXIT", "255", "disconnected"),
        ("MAPPING_INFO", "true", "disable remote mode"),
        ("FAULT", "info", "timed out"),
    ] {
        let result = put(&f, "remote")
            .env(key, value)
            .env("SSHPOD_TEST_SHORT_PODMAN_TIMEOUT", "1")
            .output()?;
        let error = check(result, false)?;
        assert!(error.contains(message), "{error}");
    }
    assert!(!f.0.join("operations").exists());
    Ok(())
}

#[test]
fn missing_lock_storage_and_unsupported_mv_fail_before_file_exec() -> Result<()> {
    let f = fixture()?;
    for (fault, message) in [("no-t", "mv -T"), ("lock", "tmpfs storage")] {
        let error = check(put(&f, "local").env("FAULT", fault).output()?, false)?;
        assert!(
            error.contains(message) && !error.contains("busy"),
            "{error}"
        );
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    }
    assert_eq!(fs::read_to_string(f.0.join("operations"))?, "put\nput\n");
    Ok(())
}

#[test]
fn full_temporary_link_limit_is_checked_before_provider_execution() -> Result<()> {
    let f = fixture()?;
    let parent = format!("/{}", "a".repeat(242)).repeat(16);
    let path = format!("{parent}/{}", "b".repeat(161));
    assert_eq!(path.len() + ".sshpod-next-".len() + 32, 4095);
    let run = |target: &str, name: &str| {
        base(&f, "local")
            .args([
                "secret",
                "put",
                "demo",
                name,
                "--provider",
                "local",
                "--to",
                target,
            ])
            .output()
    };
    assert!(check(run(&format!("{path}b"), "input")?, false)?.contains("invalid --to"));
    let name = "c".repeat(4095 - path.len() - 1);
    let longer = format!("{name}c");
    fs::write(f.0.join(&name), "")?;
    fs::write(f.0.join(&longer), "")?;
    assert!(check(run(&path, &longer)?, false)?.contains("4095 bytes"));
    assert!(!f.0.join("invocations").exists());
    assert!(check(run(&path, &name)?, false)?.contains("tmpfs"));
    assert!(f.0.join("invocations").exists());
    Ok(())
}

#[test]
fn removal_loss_or_interrupt_after_unlink_has_actionable_uncertainty() -> Result<()> {
    for fault in ["delay-rm", "lost-rm"] {
        let f = fixture()?;
        check(put(&f, "local").output()?, true)?;
        let mut cmd = remove(&f);
        cmd.env("FAULT", fault);
        let error = if fault == "delay-rm" {
            interrupted(&f, &mut cmd)?
        } else {
            check(cmd.output()?, false)?
        };
        assert!(
            error.contains("removal outcome unconfirmed") && !error.contains("publication"),
            "{error}"
        );
        assert!(!f.0.join("s/app").is_symlink());
        assert_eq!(
            recover(&f, "local", &error)?.get("secrets"),
            Some(&json!([]))
        );
        check(remove(&f).output()?, true)?;
    }
    Ok(())
}

#[test]
fn unrelated_tmpfs_and_implicit_container_user_allow_put_status_and_removal() -> Result<()> {
    let f = fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine"}"#,
    )?;
    for mut cmd in [put(&f, "local"), status(&f), remove(&f)] {
        check(cmd.env("FAULT", "implicit").output()?, true)?;
    }
    assert!(!fs::read_to_string(f.0.join("exec-args"))?.contains("\n--user\n"));
    assert_eq!(
        fs::read_to_string(f.0.join("operations"))?,
        "put\nfile\nfile\nstatus\nrm\n"
    );
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    Ok(())
}

fn compose_service(f: &Fixture) -> Result<String> {
    let label = format!("sshpod-{}", "a".repeat(32));
    let fingerprint = format!("compose-v2:{}", "b".repeat(64));
    fs::write(f.0.join("fingerprint"), &fingerprint)?;
    let settings = f.0.join("sshpod/config.yaml");
    let config = fs::read_to_string(&settings)?;
    fs::write(
        settings,
        format!(
            "{config}targetOptions:\n  demo:\n    local:\n      compose:\n        project: {label}\n        file: {}/project/compose.yaml\n        fingerprint: {fingerprint}\n",
            f.0.display()
        ),
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"dockerComposeFile":"compose.yaml","service":"app","workspaceFolder":"/work","remoteUser":"developer"}"#,
    )?;
    fs::write(
        f.0.join("project/compose.yaml"),
        format!(
            "services:\n  app:\n    image: alpine\n    tmpfs:\n      - {}/s:mode=0700,uid=1000,gid=1000\n",
            f.0.display()
        ),
    )?;
    Ok(label)
}

#[test]
fn compose_service_tmpfs_supports_publication_inspection_and_removal() -> Result<()> {
    let f = fixture()?;
    let label = compose_service(&f)?;
    let run = |mut cmd: Command| {
        check(
            cmd.env("FAULT", "service")
                .env("COMPOSE_LABEL", &label)
                .output()?,
            true,
        )
    };
    run(put(&f, "local"))?;
    assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
    assert!(run(status(&f))?.contains("Entries: input, empty"));
    run(remove(&f))?;
    assert!(run(status(&f))?.contains("Secrets: none"));
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    Ok(())
}

#[test]
fn compose_feature_plan_drift_preserves_files_and_suggests_workspace_reset() -> Result<()> {
    use super::compose::{succeeded, workspace_command};

    let f = super::compose_features::fixture()?;
    let project = f.0.join("project/.devcontainer/devcontainer.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&project)?)?;
    config
        .as_object_mut()
        .context("project")?
        .insert("remoteUser".into(), json!("developer"));
    fs::write(&project, serde_json::to_vec(&config)?)?;
    succeeded(workspace_command(&f, "local", "up", &[])?)?;

    // Keep the actual binding and model from up when installing the secret runtime.
    let service: Value = serde_json::from_slice(&fs::read(f.0.join("compose-override"))?)?;
    fs::write(
        f.0.join("fingerprint"),
        service
            .pointer("/services/app/labels/sshpod.fingerprint")
            .and_then(Value::as_str)
            .context("binding")?,
    )?;
    let label = fs::read_to_string(f.0.join("compose-project"))?;
    let engine = f.0.join("custom podman");
    fs::rename(&engine, f.0.join("feature-podman"))?;
    let f = install_runtime(f)?;
    fs::rename(&engine, f.0.join("secret-podman"))?;
    script(
        &engine,
        r#"#!/bin/sh
case "$1:${4-}" in
    compose:*|container:'{{json .Image}}') exec "$HOME/feature-podman" "$@" ;;
    *) exec "$HOME/secret-podman" "$@" ;;
esac
"#,
    )?;
    check(
        put(&f, "local").env("COMPOSE_LABEL", &label).output()?,
        true,
    )?;
    let link = f.0.join("s/app");
    let generation = fs::read_link(&link)?;
    fs::write(
        &project,
        fs::read_to_string(&project)?.patch("developer", "replacement"),
    )?;
    for mut cmd in [remove(&f), status(&f)] {
        let error = check(cmd.env("COMPOSE_LABEL", &label).output()?, false)?;
        assert!(
            error.contains("Compose configuration drift")
                && error.contains("sshpod down demo --provider local"),
            "{error}"
        );
        assert_eq!(fs::read_link(&link)?, generation);
        assert_eq!(fs::read(link.join("input"))?, CONTENT);
    }
    Ok(())
}

#[test]
fn changed_session_user_cannot_inspect_or_remove_published_files() -> Result<()> {
    for mode in ["regular", "mapped", "compose"] {
        let f = fixture()?;
        let project = f.0.join("project/.devcontainer.json");
        if mode == "mapped" {
            fs::write(f.0.join("fingerprint"), "v1:fixture")?;
            fs::write(
                f.0.join("mapping-record"),
                "v1:v1:fixture:auto:123:456:0:0:remoteUser=developer",
            )?;
        }
        let label = if mode == "compose" {
            compose_service(&f)?
        } else {
            String::new()
        };
        check(
            put(&f, "local")
                .env("FAULT", mode)
                .env("COMPOSE_LABEL", &label)
                .output()?,
            true,
        )?;
        let config = fs::read_to_string(&project)?.patch("developer", "replacement");
        fs::write(&project, config)?;
        for mut cmd in [status(&f), remove(&f)] {
            let error = check(
                cmd.env("FAULT", "changed")
                    .env("COMPOSE_LABEL", &label)
                    .output()?,
                false,
            )?;
            assert!(
                error.contains("session user")
                    && error.contains("sshpod down demo --provider local"),
                "{mode} {error}"
            );
            if mode == "mapped" {
                assert!(error.contains("remoteUser changed"), "{error}");
            }
            assert_eq!(fs::read(f.0.join("s/app/input"))?, CONTENT);
        }
    }
    Ok(())
}

#[test]
fn explicit_status_distinguishes_empty_stopped_and_missing_in_text_and_json() -> Result<()> {
    let f = fixture()?;
    for (state, label, value) in [
        (Some("running"), "none", json!([])),
        (Some("exited"), "unavailable", Value::Null),
        (None, "unavailable", Value::Null),
    ] {
        if let Some(state) = state {
            fs::write(f.0.join("state"), state)?;
        } else {
            fs::remove_file(f.0.join("state"))?;
        }
        assert!(check(status(&f).output()?, true)?.contains(&format!("Secrets: {label}")));
        let data = check(status(&f).args(["--output", "json"]).output()?, true)?;
        assert_eq!(
            serde_json::from_str::<Value>(&data)?.get("secrets"),
            Some(&value)
        );
    }
    assert_eq!(
        fs::read_to_string(f.0.join("operations"))?,
        "status\nstatus\n"
    );
    Ok(())
}

#[test]
fn failed_metadata_initialization_does_not_obstruct_either_target() -> Result<()> {
    let f = fixture()?;
    let mount = f.0.join("s");
    let fail = |fault: &str| put(&f, "local").env("FAULT", fault).output();
    assert!(check(fail("init")?, false)?.contains("tmpfs storage"));
    assert_eq!(fs::read_dir(&mount)?.count(), 0);
    let error = check(fail("init-retained")?, false)?;
    assert!(
        error.contains("tmpfs storage") && error.contains("cleanup incomplete"),
        "{error}"
    );
    let abandoned = fs::read_dir(&mount)?
        .next()
        .context("missing init")??
        .path();
    assert!(abandoned.extension().is_some_and(|ext| ext == "init"));
    // Also cover incomplete state from an earlier version.
    let old = mount.join(format!(".sshpod-secret-v1-{}", "a".repeat(32)));
    fs::create_dir(&old)?;
    fs::write(old.join("meta"), "v1 partial")?;
    for target in ["app", "other"] {
        let path = mount.join(target);
        for args in [
            &["secret", "put", "demo", "input"][..],
            &["secret", "rm", "demo"],
        ] {
            let result = base(&f, "local")
                .args(args)
                .args(["--provider", "local", "--to"])
                .arg(&path)
                .output()?;
            assert!(check(result, true)?.contains("skipped incomplete"));
            let text = check(status(&f).output()?, true)?;
            assert!(text.contains("skipped incomplete"), "{text}");
            let data = check(status(&f).args(["--output", "json"]).output()?, true)?;
            let value: Value = serde_json::from_str(&data)?;
            assert_eq!(value.get("secrets_skipped"), Some(&json!(true)));
            if args.contains(&"put") {
                assert_eq!(value.pointer("/secrets/0/path"), Some(&json!(path)));
                assert_eq!(fs::read(path.join("input"))?, CONTENT);
            } else {
                assert_eq!(value.get("secrets"), Some(&json!([])));
                assert!(!path.is_symlink());
            }
        }
    }
    // The warning is a warning: a stricter log level leaves it out, and
    // status still reports what was skipped.
    let quiet = base(&f, "local")
        .env("SSHPOD_LOG_LEVEL", "err")
        .args([
            "secret",
            "put",
            "demo",
            "input",
            "--provider",
            "local",
            "--to",
        ])
        .arg(mount.join("app"))
        .output()?;
    assert!(!check(quiet, true)?.contains("skipped incomplete"));
    assert!(check(status(&f).output()?, true)?.contains("skipped incomplete"));
    assert!(abandoned.is_dir() && old.join("meta").is_file());
    Ok(())
}

#[test]
fn unexpected_generation_entry_and_failed_final_rmdir_preserve_retry_marker() -> Result<()> {
    for fault in ["unexpected", "final"] {
        let f = fixture()?;
        check(put(&f, "local").output()?, true)?;
        let files = fs::read_link(f.0.join("s/app"))?;
        let generation = files.parent().context("generation")?;
        let marker = generation.join("meta");
        let record = fs::read(&marker)?;
        let extra = generation.join(".unexpected");
        if fault == "unexpected" {
            fs::write(&extra, "retain")?;
        }
        let error = check(remove(&f).env("FAULT", fault).output()?, false)?;
        assert!(error.contains("cleanup incomplete"), "{error}");
        assert_eq!(fs::read(&marker)?, record);
        if fault == "unexpected" {
            assert_eq!(fs::read(files.join("input"))?, CONTENT);
            fs::remove_file(extra)?;
        } else {
            assert!(!files.exists());
        }
        check(remove(&f).output()?, true)?;
        assert!(!generation.exists());
    }
    Ok(())
}

#[test]
fn unlisted_space_name_and_short_transfer_report_failed_cleanup_without_switching() -> Result<()> {
    for fault in ["extra", "short-retained"] {
        let f = fixture()?;
        check(put(&f, "local").output()?, true)?;
        let target = f.0.join("s/app");
        let original = fs::read_link(&target)?;
        let error = check(put(&f, "local").env("FAULT", fault).output()?, false)?;
        assert!(
            error.contains("failed verification") && error.contains("cleanup incomplete"),
            "{error}"
        );
        assert_eq!(fs::read_link(&target)?, original);
        assert_eq!(fs::read(target.join("input"))?, CONTENT);
        let value = recover(&f, "local", &error)?;
        let generations = value
            .get("secrets")
            .and_then(Value::as_array)
            .context("sets")?;
        assert_eq!(generations.len(), 2);
        assert_eq!(
            generations
                .iter()
                .filter(|g| g.get("current") == Some(&Value::Bool(true)))
                .count(),
            1
        );
        if fault == "short-retained" {
            check(remove(&f).output()?, true)?;
            assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
        }
    }
    Ok(())
}

#[test]
fn publication_with_failed_retirement_is_partial_success_and_retry_reclaims_old_set() -> Result<()>
{
    let f = fixture()?;
    check(put(&f, "local").output()?, true)?;
    let target = f.0.join("s/app");
    let old = fs::read_link(&target)?;
    let extra = old.join("unexpected");
    fs::write(&extra, "retain")?;
    fs::write(f.0.join("input"), "replacement")?;
    let error = check(put(&f, "local").output()?, false)?;
    assert!(
        error.contains("partial success") && error.contains("published but cleanup incomplete"),
        "{error}"
    );
    assert_ne!(fs::read_link(&target)?, old);
    assert_eq!(fs::read(target.join("input"))?, b"replacement");
    fs::remove_file(extra)?;
    check(put(&f, "local").output()?, true)?;
    assert!(!old.exists());
    assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 2);
    Ok(())
}

#[test]
fn interruption_either_side_of_rename_preserves_current_and_recovers_inactive() -> Result<()> {
    for fault in ["before-switch", "after-switch"] {
        let f = fixture()?;
        check(put(&f, "local").output()?, true)?;
        let link = f.0.join("s/app");
        let old = fs::read_link(&link)?;
        let error = check(put(&f, "local").env("FAULT", fault).output()?, false)?;
        assert!(error.contains("publication outcome unknown"), "{error}");
        assert_eq!(old == fs::read_link(&link)?, fault == "before-switch");
        let data = recover(&f, "local", &error)?;
        let sets = data
            .get("secrets")
            .and_then(Value::as_array)
            .context("generations")?;
        assert_eq!(sets.len(), 2);
        assert_eq!(
            sets.iter()
                .filter(|g| g.get("current") == Some(&Value::Bool(true)))
                .count(),
            1
        );
        check(remove(&f).output()?, true)?;
        assert_eq!(fs::read_dir(f.0.join("s"))?.count(), 0);
    }
    Ok(())
}

#[test]
fn put_and_remove_confirm_the_destination_without_printing_file_contents() -> Result<()> {
    let f = fixture()?;
    let help = check(
        f.command("local")
            .args(["secret", "put", "--help"])
            .output()?,
        true,
    )?;
    assert!(help.contains("Local file to publish"));
    let published = check(put(&f, "local").output()?, true)?;
    assert!(published.contains("Published 2 files") && published.contains("/s/app"));
    let removed = check(remove(&f).output()?, true)?;
    assert!(removed.contains("Removed the managed files") && removed.contains("/s/app"));
    Ok(())
}
