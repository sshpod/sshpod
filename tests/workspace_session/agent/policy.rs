use super::{fixture, script};
use anyhow::{Result, ensure};
use std::{fs, io::ErrorKind, os::unix::net::UnixListener};

#[test]
fn restarts_restore_the_same_generation_without_hook_access() -> Result<()> {
    for provider in ["local", "remote"] {
        check_restarts(provider)?;
    }
    Ok(())
}

fn check_restarts(provider: &str) -> Result<()> {
    use std::{os::unix::fs::PermissionsExt, path::PathBuf};
    let f = if provider == "local" {
        fixture()?
    } else {
        super::provider::remote_fixture()?
    };
    let root = f.0.canonicalize()?;
    fs::write(
        root.join("project/.devcontainer.json"),
        r#"{"image":"base","postStartCommand":"startup"}"#,
    )?;
    let run = |action| {
        let mut command = f.command(provider);
        command
            .env("XDG_RUNTIME_DIR", &root)
            .args([action, "demo", "--provider", provider]);
        command
    };
    if provider == "remote" {
        let settings = root.join("sshpod/config.yaml");
        fs::write(
            &settings,
            fs::read_to_string(&settings)?
                .replace("type: ssh", "type: ssh\n    forwardAgent: true"),
        )?;
    }
    let created = run("up").env_remove("SSH_AUTH_SOCK").output()?;
    ensure!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let source = PathBuf::from(fs::read_to_string(root.join("source"))?);
    let podman = root.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?
            .replace(r#""Status":"running""#, r#""Status":"%s""#)
            .replace(r#""$CID" "$labels""#, r#""$CID" "$(cat status)" "$labels""#)
            .replace(
                "start:*) ;;",
                r#"start:*) test "$2" = "$CID"; test -d "$(cat source)"; echo running > status;; "#,
            )
            .replace("create:*)", "create:*) exit 94;"),
    )?;
    for action in ["up", "ssh"] {
        fs::write(root.join("status"), "exited")?;
        fs::remove_dir(&source)?;
        let parent = root.join("sshpod-agent");
        fs::remove_dir(&parent)?;
        let mut cmd = run(action);
        if action == "ssh" {
            cmd.arg("--start");
        }
        let resumed = cmd.arg("--no-forward-agent").output()?;
        ensure!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        assert_eq!(fs::read_to_string(root.join("status"))?.trim(), "running");
        assert_eq!(fs::metadata(&source)?.permissions().mode() & 0o777, 0o711);
        assert_eq!(fs::metadata(parent)?.permissions().mode() & 0o777, 0o700);
        if action == "up" {
            assert!(fs::read_to_string(root.join("hook-args"))?.contains("startup"));
        }
    }
    Ok(())
}

#[test]
fn repository_forward_agent_key_never_mounts_the_agent() -> Result<()> {
    // The provider default is off; only the operator can enable forwarding.
    let f = super::Fixture::new()?;
    let root = f.0.canonicalize()?;
    script(
        &root.join("custom podman"),
        include_str!("../../fixtures/podman-rebuild.sh"),
    )?;
    fs::write(
        root.join("project/.devcontainer.json"),
        r#"{"image":"base","forwardAgent":true}"#,
    )?;
    let up = f
        .command("local")
        .env("XDG_RUNTIME_DIR", &root)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let args = fs::read_to_string(root.join("create-args"))?;
    let labels: Vec<_> = args
        .lines()
        .filter(|arg| arg.starts_with("sshpod.agent-generation"))
        .collect();
    assert_eq!(labels, ["sshpod.agent-generation="]);
    assert!(!args.contains("/run/sshpod-agent"));
    assert!(!root.join("sshpod-agent").exists());
    Ok(())
}

#[test]
fn unavailable_mount_inspection_is_not_a_rebuild_request() -> Result<()> {
    let f = fixture()?;
    let up = f
        .command("local")
        .env("XDG_RUNTIME_DIR", &f.0)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    for explicit in [true, false] {
        let mut cmd = f.command("local");
        cmd.env("RUNTIME_RESULT", "failure")
            .args(["exec", "demo", "--provider", "local"]);
        if explicit {
            cmd.arg("--forward-agent");
        }
        let result = cmd.args(["--", "true"]).output()?;
        let error = String::from_utf8(result.stderr)?;
        assert_eq!(result.status.success(), !explicit, "{error}");
        assert!(error.contains("mount inspection failed"), "{error}");
        assert!(!error.contains("rebuild --forward-agent"), "{error}");
    }
    Ok(())
}

#[test]
fn ssh_transport_never_probes_the_agent_or_starts_an_agent_lease() -> Result<()> {
    let f = fixture()?;
    let root = f.0.canonicalize()?;
    let up = f
        .command("local")
        .env("XDG_RUNTIME_DIR", &root)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    ensure!(
        up.status.success(),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    let podman = root.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.replace("exec:*)", "exec:*) printf 'SSH-2.0-Fixture\\r\\n';"),
    )?;
    let socket = root.join("client.sock");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    for args in [
        &["ssh-proxy", "demo", "--provider", "local", "--port", "22"][..],
        &[
            "ssh-config",
            "--stdout",
            "demo",
            "--provider",
            "local",
            "--port",
            "22",
            "--check",
        ],
    ] {
        let out = f
            .command("local")
            .env("XDG_RUNTIME_DIR", &root)
            .env("SSH_AUTH_SOCK", &socket)
            .args(args)
            .output()?;
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    }
    assert_eq!(
        fs::read_to_string(root.join("runtime-inspections"))?,
        "inspect\ninspect\n"
    );
    Ok(())
}
