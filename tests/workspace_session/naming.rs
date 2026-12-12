//! Verify unambiguous container names for new targets and that names created
//! by earlier releases keep resolving.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use anyhow::{Context, Result, ensure};

use super::{DEMO_LOCAL, Fixture, connect_forward, script};

const LEGACY: &str = "sshpod-demo-local";

fn fixture() -> Result<Fixture> {
    let f = Fixture::new()?;
    script(
        &f.0.join("custom podman"),
        include_str!("../fixtures/podman-rebuild.sh"),
    )?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","postCreateCommand":"test ! -f fail-hook"}"#,
    )?;
    Ok(f)
}

fn settings(f: &Fixture) -> PathBuf {
    f.0.join("sshpod/config.yaml")
}

fn run(f: &Fixture, action: &str, workspace: &str, extra: &[&str]) -> Result<Output> {
    Ok(f.command("local")
        .args([action, workspace, "--provider", "local"])
        .args(extra)
        .output()?)
}

fn succeed(output: Output) -> Result<String> {
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn fail(output: Output) -> Result<String> {
    ensure!(
        !output.status.success(),
        "unexpected success: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

pub(super) fn container(f: &Fixture, name: &str) -> Result<Option<PathBuf>> {
    let directory = f.0.join("containers");
    if !directory.exists() {
        return Ok(None);
    }
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if fs::read_to_string(path.join("name"))? == format!("{name}\n") {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

pub(super) fn container_count(f: &Fixture) -> Result<usize> {
    Ok(fs::read_dir(f.0.join("containers"))?.count())
}

/// Model a target created by an earlier release: its container carries the
/// legacy name and the binding records no name.
fn make_legacy(f: &Fixture, from: &str, to: &str, config: &str) -> Result<()> {
    let path = container(f, from)?.context("missing container to rename")?;
    fs::write(path.join("name"), format!("{to}\n"))?;
    fs::write(settings(f), config)?;
    Ok(())
}

pub(super) fn plant(f: &Fixture, name: &str, workspace: &str) -> Result<PathBuf> {
    let path = f.0.join("containers").join(format!("{:064x}", 0x99));
    fs::create_dir_all(&path)?;
    fs::write(path.join("name"), format!("{name}\n"))?;
    fs::write(path.join("state"), "running\n")?;
    fs::write(path.join("workspace"), workspace)?;
    for file in ["fingerprint", "metadata-record", "mapping-record", "token"] {
        fs::write(path.join(file), "")?;
    }
    Ok(path)
}

pub(super) fn assert_running_as(path: &Path, name: &str) -> Result<()> {
    assert_eq!(fs::read_to_string(path.join("name"))?, format!("{name}\n"));
    assert_eq!(fs::read_to_string(path.join("state"))?, "running\n");
    Ok(())
}

#[test]
fn legacy_container_keeps_its_name_across_commands_and_is_recorded() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    make_legacy(&f, DEMO_LOCAL, LEGACY, &original)?;

    let status = succeed(run(&f, "status", "demo", &[])?)?;
    assert!(
        status.contains(LEGACY) && !status.contains(DEMO_LOCAL),
        "{status}"
    );
    assert!(status.contains("State: running"), "{status}");
    assert_eq!(fs::read_to_string(settings(&f))?, original);

    let up = succeed(run(&f, "up", "demo", &[])?)?;
    assert!(
        up.contains(&format!("reused on provider \"local\" ({LEGACY})")),
        "{up}"
    );
    assert!(fs::read_to_string(settings(&f))?.contains(&format!("containerName: {LEGACY}\n")));
    succeed(run(&f, "exec", "demo", &["--", "true"])?)?;
    succeed(run(&f, "down", "demo", &[])?)?;
    let path = container(&f, LEGACY)?.context("legacy container was renamed")?;
    assert_eq!(fs::read_to_string(path.join("state"))?, "exited\n");
    succeed(run(&f, "delete", "demo", &[])?)?;
    assert!(!path.exists());
    assert_eq!(container_count(&f)?, 0);
    Ok(())
}

#[test]
fn exec_and_delete_reach_an_unrecorded_legacy_container_as_the_first_command() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    make_legacy(&f, DEMO_LOCAL, LEGACY, &original)?;
    let path = container(&f, LEGACY)?.context("missing legacy container")?;

    succeed(run(&f, "exec", "demo", &["--", "true"])?)?;
    let exec = fs::read_to_string(f.0.join("exec-args"))?;
    assert!(!exec.contains(DEMO_LOCAL), "{exec}");
    assert!(
        exec.lines()
            .any(|arg| arg == LEGACY || arg == format!("{:064x}", 1)),
        "{exec}"
    );
    assert_running_as(&path, LEGACY)?;
    assert_eq!(container_count(&f)?, 1);

    fs::write(settings(&f), &original)?;
    succeed(run(&f, "delete", "demo", &[])?)?;
    assert!(!path.exists());
    assert_eq!(container_count(&f)?, 0);
    let saved = fs::read_to_string(settings(&f))?;
    assert!(!saved.contains("      local:\n"), "{saved}");
    Ok(())
}

#[test]
fn legacy_down_records_the_name_it_stopped() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    make_legacy(&f, DEMO_LOCAL, LEGACY, &original)?;
    succeed(run(&f, "down", "demo", &[])?)?;
    assert!(fs::read_to_string(settings(&f))?.contains(&format!("containerName: {LEGACY}\n")));
    Ok(())
}

#[test]
fn colliding_binding_gets_a_hashed_name_while_the_legacy_one_keeps_working() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    let providers = original
        .split("workspaces:")
        .next()
        .context("missing fixture providers")?;
    let root = f.0.display();
    let config = format!(
        "{providers}workspaces:\n  a.b:\n    targets:\n      local:\n        source: '{root}/project'\n  a-b:\n    targets:\n      local:\n        source: '{root}/project'\n"
    );
    fs::write(settings(&f), &config)?;
    succeed(run(&f, "up", "a.b", &[])?)?;
    make_legacy(
        &f,
        "sshpod-a-b-local.f0df0f1137235aaf3b953fb2",
        "sshpod-a-b-local",
        &config,
    )?;

    let second = succeed(run(&f, "up", "a-b", &[])?)?;
    assert!(
        second.contains(
            "created and started on provider \"local\" (sshpod-a-b-local.8f1c8d60bf4b10a064738d58)"
        ),
        "{second}"
    );
    let first = succeed(run(&f, "up", "a.b", &[])?)?;
    assert!(
        first.contains("reused on provider \"local\" (sshpod-a-b-local)"),
        "{first}"
    );
    succeed(run(&f, "exec", "a.b", &["--", "true"])?)?;
    let status = succeed(run(&f, "status", "a-b", &[])?)?;
    assert!(status.contains("sshpod-a-b-local.8f1c8d60bf4b10a064738d58"));
    let saved = fs::read_to_string(settings(&f))?;
    for name in [
        "sshpod-a-b-local\n",
        "sshpod-a-b-local.8f1c8d60bf4b10a064738d58\n",
    ] {
        assert!(saved.contains(&format!("containerName: {name}")), "{saved}");
    }
    assert_eq!(container_count(&f)?, 2);
    Ok(())
}

#[test]
fn foreign_legacy_occupant_leads_to_the_hashed_name() -> Result<()> {
    let f = fixture()?;
    let planted = plant(&f, LEGACY, "other")?;
    let up = succeed(run(&f, "up", "demo", &[])?)?;
    assert!(
        up.contains(&format!(
            "created and started on provider \"local\" ({DEMO_LOCAL})"
        )),
        "{up}"
    );
    assert_running_as(&planted, LEGACY)?;
    assert!(fs::read_to_string(settings(&f))?.contains(&format!("containerName: {DEMO_LOCAL}\n")));
    Ok(())
}

#[test]
fn foreign_hashed_occupant_is_an_error_and_is_left_in_place() -> Result<()> {
    let f = fixture()?;
    let planted = plant(&f, DEMO_LOCAL, "other")?;
    let before = fs::read(settings(&f))?;
    for (action, extra) in [
        ("up", &[][..]),
        ("status", &[]),
        ("exec", &["--", "true"]),
        ("down", &[]),
        ("rebuild", &[]),
        ("delete", &[]),
    ] {
        let error = fail(run(&f, action, "demo", extra)?)?;
        assert!(
            error.contains("belongs to another workspace/provider"),
            "{action}: {error}"
        );
    }
    assert_running_as(&planted, DEMO_LOCAL)?;
    assert_eq!(container_count(&f)?, 1);
    assert_eq!(fs::read(settings(&f))?, before);
    Ok(())
}

#[test]
fn recorded_name_distinguishes_a_foreign_occupant_from_absence() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    fs::write(
        settings(&f),
        format!("{original}targetOptions:\n  demo:\n    local:\n      containerName: {LEGACY}\n"),
    )?;
    let missing = succeed(run(&f, "status", "demo", &[])?)?;
    assert!(missing.contains("State: missing"), "{missing}");

    let planted = plant(&f, LEGACY, "other")?;
    for action in ["status", "up"] {
        let error = fail(run(&f, action, "demo", &[])?)?;
        assert!(
            error.contains("belongs to another workspace/provider"),
            "{error}"
        );
    }
    assert_running_as(&planted, LEGACY)?;
    assert!(container(&f, DEMO_LOCAL)?.is_none());
    Ok(())
}

#[test]
fn legacy_rebuild_replaces_and_rolls_back_under_the_legacy_name() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    make_legacy(&f, DEMO_LOCAL, LEGACY, &original)?;

    let rebuilt = succeed(run(&f, "rebuild", "demo", &[])?)?;
    assert!(
        rebuilt.contains(&format!("({LEGACY})")) && !rebuilt.contains(DEMO_LOCAL),
        "{rebuilt}"
    );
    let active = container(&f, LEGACY)?.context("missing rebuilt container")?;
    assert_eq!(
        active.file_name().and_then(|name| name.to_str()),
        Some(format!("{:064x}", 2).as_str())
    );
    assert_eq!(container_count(&f)?, 1);
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("containerName: {LEGACY}\n")),
        "{saved}"
    );
    assert!(!saved.contains("rebuild:"), "{saved}");

    fs::write(f.0.join("fail-hook"), "")?;
    let error = fail(run(&f, "rebuild", "demo", &[])?)?;
    assert!(
        error.contains("restored original workspace container"),
        "{error}"
    );
    assert_running_as(&active, LEGACY)?;
    assert_eq!(container_count(&f)?, 1);
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("containerName: {LEGACY}\n")),
        "{saved}"
    );
    assert!(!saved.contains("rebuild:"), "{saved}");
    Ok(())
}

#[test]
fn old_rebuild_journal_uses_the_legacy_name_only_when_its_container_is_there() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    let source = format!("        source: '{}/project'\n", f.0.display());
    let journal = original.replacen(
        &source,
        &format!(
            "{source}        rebuild:\n          token: '0123456789abcdef0123456789abcdef'\n          original: '{:064x}'\n          wasRunning: true\n          committed: false\n",
            1
        ),
        1,
    );
    ensure!(journal != original, "journal was not inserted");
    fs::write(settings(&f), &journal)?;
    let error = fail(run(&f, "rebuild", "demo", &[])?)?;
    assert!(error.contains("recorded by an earlier sshpod"), "{error}");
    assert_eq!(fs::read_to_string(settings(&f))?, journal);
    assert_running_as(
        &container(&f, DEMO_LOCAL)?.context("container disappeared")?,
        DEMO_LOCAL,
    )?;

    make_legacy(&f, DEMO_LOCAL, LEGACY, &journal)?;
    let recovered = succeed(run(&f, "rebuild", "demo", &[])?)?;
    assert!(
        recovered.contains("restored original container after an interrupted rebuild")
            && recovered.contains(&format!("({LEGACY})")),
        "{recovered}"
    );
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("containerName: {LEGACY}\n")),
        "{saved}"
    );
    assert!(!saved.contains("rebuild:"), "{saved}");
    assert_running_as(&container(&f, LEGACY)?.context("missing original")?, LEGACY)?;
    Ok(())
}

#[test]
fn forward_and_attach_start_reach_a_migrated_legacy_container() -> Result<()> {
    let f = fixture()?;
    script(
        &f.0.join("socat"),
        "#!/bin/sh\nprintf 'SSH-2.0-Fixture\\r\\n'\n",
    )?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    make_legacy(&f, DEMO_LOCAL, LEGACY, &original)?;

    connect_forward(f.command("local").env("NETWORK_MODE", "bridge").args([
        "forward",
        "demo",
        "--provider",
        "local",
    ]))?;
    assert_eq!(fs::read_to_string(settings(&f))?, original);

    succeed(
        f.command("local")
            .args(["ssh", "demo", "--provider", "local", "--start"])
            .output()?,
    )?;
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("containerName: {LEGACY}\n")),
        "{saved}"
    );
    assert_running_as(
        &container(&f, LEGACY)?.context("missing legacy container")?,
        LEGACY,
    )?;
    assert_eq!(container_count(&f)?, 1);
    Ok(())
}

/// Insert a rebuild journal into the first target, `demo` on `local`.
fn with_journal(f: &Fixture, config: &str, journal: &str) -> Result<String> {
    let source = format!("        source: '{}/project'\n", f.0.display());
    let updated = config.replacen(
        &source,
        &format!(
            "{source}        rebuild:\n          token: '{TOKEN}'\n          original: '{:064x}'\n          wasRunning: true\n          committed: false\n{journal}",
            1
        ),
        1,
    );
    ensure!(updated != config, "journal was not inserted");
    fs::write(settings(f), &updated)?;
    Ok(updated)
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn rebuild_recovery_restores_a_hashed_original_from_its_backup_name() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    // Interrupted after the original moved to its backup name and before
    // the started candidate took the canonical name.
    let id = format!("{:064x}", 1);
    let active = container(&f, DEMO_LOCAL)?.context("missing original")?;
    fs::write(active.join("name"), format!("sshpod-previous-{id}\n"))?;
    fs::write(active.join("state"), "exited\n")?;
    let candidate = plant(&f, &format!("sshpod-staging-{id}"), "demo")?;
    fs::write(candidate.join("token"), TOKEN)?;
    with_journal(
        &f,
        &original,
        &format!(
            "          replacement: '{:064x}'\n          containerName: {DEMO_LOCAL}\n",
            0x99
        ),
    )?;

    let recovered = succeed(run(&f, "rebuild", "demo", &[])?)?;
    assert!(
        recovered.contains("restored original container after an interrupted rebuild")
            && recovered.contains(&format!("({DEMO_LOCAL})")),
        "{recovered}"
    );
    assert_running_as(&active, DEMO_LOCAL)?;
    assert!(!candidate.exists());
    assert_eq!(container_count(&f)?, 1);
    let saved = fs::read_to_string(settings(&f))?;
    assert!(
        saved.contains(&format!("containerName: {DEMO_LOCAL}\n")),
        "{saved}"
    );
    assert!(!saved.contains("rebuild:"), "{saved}");
    Ok(())
}

#[test]
fn old_rebuild_journal_refuses_a_foreign_legacy_occupant() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    let planted = plant(&f, LEGACY, "other")?;
    let journal = with_journal(&f, &original, "")?;

    let error = fail(run(&f, "rebuild", "demo", &[])?)?;
    assert!(error.contains("recorded by an earlier sshpod"), "{error}");
    assert_eq!(fs::read_to_string(settings(&f))?, journal);
    assert_running_as(&planted, LEGACY)?;
    assert_running_as(
        &container(&f, DEMO_LOCAL)?.context("container disappeared")?,
        DEMO_LOCAL,
    )?;
    assert_eq!(container_count(&f)?, 2);
    Ok(())
}

#[test]
fn old_rebuild_journal_records_the_legacy_name_before_a_failed_rollback() -> Result<()> {
    let f = fixture()?;
    let original = fs::read_to_string(settings(&f))?;
    succeed(run(&f, "up", "demo", &[])?)?;
    // An earlier release was interrupted after the started candidate took
    // the legacy name; the original waits stopped under its backup name.
    let id = format!("{:064x}", 1);
    let active = container(&f, DEMO_LOCAL)?.context("missing original")?;
    fs::write(active.join("name"), format!("sshpod-previous-{id}\n"))?;
    fs::write(active.join("state"), "exited\n")?;
    let candidate = plant(&f, LEGACY, "demo")?;
    fs::write(candidate.join("token"), TOKEN)?;
    with_journal(
        &f,
        &original,
        &format!("          replacement: '{:064x}'\n", 0x99),
    )?;

    // Rollback removes the candidate, releasing the legacy name, and then
    // fails before the original takes it back.
    fs::write(f.0.join("fail-rename"), "")?;
    fail(run(&f, "rebuild", "demo", &[])?)?;
    assert!(!candidate.exists());
    assert_eq!(
        fs::read_to_string(active.join("name"))?,
        format!("sshpod-previous-{id}\n")
    );
    let saved = fs::read_to_string(settings(&f))?;
    assert!(saved.contains("rebuild:"), "{saved}");
    assert_eq!(
        saved.matches(&format!("containerName: {LEGACY}\n")).count(),
        2,
        "{saved}"
    );

    fs::remove_file(f.0.join("fail-rename"))?;
    let recovered = succeed(run(&f, "rebuild", "demo", &[])?)?;
    assert!(
        recovered.contains("restored original container after an interrupted rebuild")
            && recovered.contains(&format!("({LEGACY})")),
        "{recovered}"
    );
    assert_running_as(&active, LEGACY)?;
    assert_eq!(container_count(&f)?, 1);
    let saved = fs::read_to_string(settings(&f))?;
    assert!(!saved.contains("rebuild:"), "{saved}");
    assert!(
        saved.contains(&format!("containerName: {LEGACY}\n")),
        "{saved}"
    );
    Ok(())
}
