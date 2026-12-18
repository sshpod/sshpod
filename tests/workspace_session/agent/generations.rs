use super::{Fixture, fake_agent, script};
use crate::Patch as _;
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Output,
};

const NAME: &str = "0123456789abcdef";

fn succeeded(output: &Output) -> Result<()> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// A private runtime directory under the fixture home.
fn runtime_directory(f: &Fixture, name: &str) -> Result<PathBuf> {
    let path = f.0.canonicalize()?.join(name);
    DirBuilder::new().mode(0o700).create(&path)?;
    Ok(path)
}

/// Run `args` with `runtime` as `XDG_RUNTIME_DIR`, or with it unset.
fn local(f: &Fixture, runtime: Option<&Path>, args: &[&str]) -> Result<Output> {
    let mut command = f.command("local");
    match runtime {
        Some(path) => command.env("XDG_RUNTIME_DIR", path),
        None => command.env_remove("XDG_RUNTIME_DIR"),
    };
    Ok(command
        .env_remove("SSH_AUTH_SOCK")
        .args(args)
        .args(["demo", "--provider", "local"])
        .output()?)
}

/// Let the fixture container stop and start again; starting requires the
/// agent bind source, as crun does, and nothing is created again.
fn stoppable(f: &Fixture) -> Result<()> {
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?
            .patch(r#""Status":"running""#, r#""Status":"%s""#)
            .patch(r#""$CID" "$labels""#, r#""$CID" "$(cat status)" "$labels""#)
            .patch(
                "start:*) ;;",
                r#"start:*) test -d "$(cat source)" || exit 125; echo running > status;; "#,
            )
            .patch("create:*)", "create:*) exit 94;"),
    )?;
    fs::write(f.0.join("status"), "exited")?;
    Ok(())
}

#[test]
fn failed_creates_leave_no_generation_records_or_directories() -> Result<()> {
    let f = super::fixture()?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            "touch created",
            "echo 'fixture create failure' >&2\n        exit 42",
        ),
    )?;
    let runtime = runtime_directory(&f, "runtime")?;
    let mut names = Vec::new();
    for _ in 0..2 {
        let out = local(&f, Some(&runtime), &["up"])?;
        assert!(!out.status.success());
        let diagnostic = String::from_utf8(out.stderr)?;
        assert!(
            diagnostic.contains("fixture create failure")
                && !diagnostic.contains("cleanup also failed"),
            "{diagnostic}"
        );
        names.push(fs::read_to_string(f.0.join("generation"))?);
    }
    let [first, second] = names.as_slice() else {
        anyhow::bail!("expected two generation names");
    };
    assert_ne!(first, second);
    assert_eq!(fs::read_dir(runtime.join("sshpod-agent"))?.count(), 0);
    let config = fs::read_to_string(f.0.join("sshpod/config.yaml"))?;
    assert!(!names.iter().any(|name| config.contains(name.as_str())));
    Ok(())
}

#[test]
fn recorded_directory_outlives_a_changed_runtime_directory() -> Result<()> {
    let f = super::fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"base"}"#,
    )?;
    let runtime = runtime_directory(&f, "runtime")?;
    let other = runtime_directory(&f, "other")?;
    succeeded(&local(&f, Some(&runtime), &["up"])?)?;
    let name = fs::read_to_string(f.0.join("generation"))?;
    let directory = runtime.join("sshpod-agent").join(&name);
    assert!(fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains(&name));
    stoppable(&f)?;

    // A logout removed the directory; the record restores it without
    // consulting XDG_RUNTIME_DIR.
    fs::remove_dir(&directory)?;
    succeeded(&local(&f, None, &["up", "--no-forward-agent"])?)?;
    assert_eq!(fs::read_to_string(f.0.join("status"))?.trim(), "running");
    assert_eq!(
        fs::metadata(&directory)?.permissions().mode() & 0o777,
        0o711
    );

    // A bind source that differs from the record fails with guidance.
    fs::write(f.0.join("status"), "exited")?;
    let elsewhere = other.join("sshpod-agent").join(&name);
    fs::write(f.0.join("source"), elsewhere.to_str().context("path")?)?;
    let moved = local(&f, Some(&other), &["up"])?;
    let error = String::from_utf8(moved.stderr)?;
    assert!(!moved.status.success());
    assert!(
        error.contains("but sshpod recorded") && error.contains("rebuild --forward-agent"),
        "{error}"
    );
    assert!(!other.join("sshpod-agent").exists());
    fs::write(f.0.join("source"), directory.to_str().context("path")?)?;

    // Without the recorded runtime directory, restore explains the choices.
    let parked = f.0.join("parked");
    fs::rename(&runtime, &parked)?;
    let missing = local(&f, Some(&other), &["up"])?;
    let error = String::from_utf8(missing.stderr)?;
    assert!(!missing.status.success());
    assert!(
        error.contains("restore the runtime directory it was created in"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(f.0.join("status"))?.trim(), "exited");
    fs::rename(&parked, &runtime)?;

    // Deletion under another runtime directory cleans the recorded path.
    succeeded(&local(&f, Some(&other), &["delete"])?)?;
    assert!(!directory.exists());
    assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains(&name));
    Ok(())
}

#[test]
fn delete_after_the_runtime_directory_is_gone_completes() -> Result<()> {
    let f = super::fixture()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"base"}"#,
    )?;
    let runtime = runtime_directory(&f, "runtime")?;
    succeeded(&local(&f, Some(&runtime), &["up"])?)?;
    let name = fs::read_to_string(f.0.join("generation"))?;
    fs::remove_dir_all(&runtime)?;
    succeeded(&local(&f, None, &["delete"])?)?;
    assert!(!f.0.join("created").exists());
    assert!(!fs::read_to_string(f.0.join("sshpod/config.yaml"))?.contains(&name));
    Ok(())
}

#[test]
fn image_label_and_repository_bind_never_name_an_agent_generation() -> Result<()> {
    let f = Fixture::new()?;
    let root = f.0.canonicalize()?;
    script(
        &root.join("custom podman"),
        include_str!("../../fixtures/podman-rebuild.sh"),
    )?;
    // The image claims a generation and the repository binds the directory
    // that generation would use. Forwarding is off.
    fs::write(root.join("image-agent-generation"), NAME)?;
    let claimed = root.join("sshpod-agent").join(NAME);
    fs::write(
        root.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image": "base",
            "mounts": [format!("type=bind,source={},target=/run/sshpod-agent", claimed.display())],
        }))?,
    )?;
    let run = |args: &[&str]| local(&f, Some(&root), args);
    let denied = run(&["up"])?;
    assert!(!denied.status.success());
    assert!(String::from_utf8(denied.stderr)?.contains("overlaps reserved agent directory"));
    assert!(!root.join("create-args").exists());

    // An existing container may still have a bind created before targets
    // were reserved. Its observed source must not become cleanup authority.
    fs::write(
        root.join("project/.devcontainer.json"),
        r#"{"image":"base"}"#,
    )?;
    succeeded(&run(&["up"])?)?;
    let args = fs::read_to_string(root.join("create-args"))?;
    assert!(args.lines().any(|arg| arg == "sshpod.agent-generation="));
    let container = fs::read_dir(root.join("containers"))?
        .next()
        .context("missing fixture container")??;
    fs::write(
        container.path().join("source"),
        claimed.as_os_str().as_encoded_bytes(),
    )?;
    succeeded(&run(&["down"])?)?;
    succeeded(&run(&["up"])?)?;
    assert!(!root.join("sshpod-agent").exists());
    let status = run(&["status", "--output", "json"])?;
    succeeded(&status)?;
    let status: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(
        status.get("agent_mount"),
        Some(&serde_json::Value::Bool(false))
    );
    fs::create_dir_all(&claimed)?;
    fs::write(claimed.join("kept"), "")?;
    succeeded(&run(&["delete"])?)?;
    assert!(claimed.join("kept").exists());
    assert_eq!(fs::read_dir(root.join("containers"))?.count(), 0);
    Ok(())
}

#[test]
fn failed_create_reports_both_creation_and_cleanup_failure() -> Result<()> {
    let f = super::fixture()?;
    let podman = f.0.join("custom podman");
    script(
        &podman,
        &fs::read_to_string(&podman)?.patch(
            "touch created",
            r#"
        mkdir "$(cat source)/blocked"
        echo 'fixture create failure' >&2
        exit 42"#,
        ),
    )?;
    let out = f
        .command("local")
        .env("XDG_RUNTIME_DIR", &f.0)
        .args(["up", "demo", "--provider", "local"])
        .output()?;
    assert!(!out.status.success());
    let diagnostic = String::from_utf8(out.stderr)?;
    assert!(
        diagnostic.contains("fixture create failure") && diagnostic.contains("cleanup also failed"),
        "{diagnostic}"
    );
    Ok(())
}

#[test]
fn rebuild_commits_or_rolls_back_only_its_own_generation() -> Result<()> {
    let f = Fixture::new()?;
    let root = f.0.canonicalize()?;
    let podman = include_str!("../../fixtures/podman-rebuild.sh").patch(
        "[ ! -f fail-stop ] || exit 1",
        r#"[ ! -f fail-stop ] || exit 1
                if [ -f "$HOME/wipe-on-stop" ] && case "$(cat "$container/name")" in sshpod-demo-local.*) true;; *) false;; esac; then
                    rmdir "$(cat "$container/source")" && touch "$HOME/wiped"
                fi"#,
    ).patch(
        "        rm -r -- \"$container\"\n",
        r#"        case "$(cat "$container/name")" in sshpod-previous-*)
            if [ -f "$container/source" ]; then
                test -d "$(cat "$container/source")"
                grep -q 'committed: true' "$HOME/sshpod/config.yaml"
                touch "$HOME/cleanup-after-commit"
            fi;;
        esac
        rm -r -- "$container"
"#,
    );
    script(&root.join("custom podman"), &podman)?;
    let ready = root.join("pass-hook");
    fs::write(&ready, "")?;
    fs::write(
        root.join("project/.devcontainer.json"),
        serde_json::to_vec(&serde_json::json!({
            "image":"base", "onCreateCommand":["test","-f",ready]
        }))?,
    )?;
    let run = |action, flags: &[&str]| {
        f.command("local")
            .env("XDG_RUNTIME_DIR", &root)
            .env("SSH_AUTH_SOCK", root.join("client.sock"))
            .args([action, "demo", "--provider", "local"])
            .args(flags)
            .output()
    };
    let output = run("up", &[])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = fs::read_to_string(root.join("create-args"))?;
    assert!(args.lines().any(|arg| arg == "sshpod.agent-generation="));
    assert!(!args.contains("/run/sshpod-agent"));

    let worker = fake_agent(&f, 2)?;
    let output = run("rebuild", &["--forward-agent"])?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generation = || -> Result<PathBuf> {
        let args = fs::read_to_string(root.join("create-args"))?;
        let name = args
            .lines()
            .find_map(|arg| arg.strip_prefix("sshpod.agent-generation="))
            .context("missing label")?;
        let path = root.join("sshpod-agent").join(name);
        assert!(args.contains(&format!(
            "source={},target=/run/sshpod-agent,",
            path.display()
        )));
        Ok(path)
    };
    let old = generation()?;
    assert!(old.is_dir());
    fs::remove_file(&ready)?;
    fs::write(root.join("wipe-on-stop"), "")?;
    let failed = run("rebuild", &["--forward-agent"])?;
    assert!(!failed.status.success());
    assert!(root.join("wiped").exists());
    fs::remove_file(root.join("wipe-on-stop"))?;
    let candidate = generation()?;
    assert_ne!(candidate, old);
    assert!(!candidate.exists());
    assert!(old.is_dir());
    assert!(!root.join("cleanup-after-commit").exists());
    fs::write(ready, "")?;
    let result = run("rebuild", &["--no-forward-agent"])?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(root.join("cleanup-after-commit").is_file());
    assert!(!old.exists());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("fake agent stopped"))??;
    Ok(())
}
