//! Verify that hostRequirements are advisory in `up`, `check`, and `doctor`.

use crate::Patch as _;
use std::fs;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{Fixture, ROOTLESS_INFO, projecting_podman, script};

/// No host meets these, so every comparison warns wherever it runs.
const DEMANDING: &str = r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","hostRequirements":{"cpus":4294967295,"memory":"16777215tb","storage":"16777215tb","gpu":"optional"}}"#;
const CPU_WARNING: &str = "hostRequirements.cpus requires 4294967295; logical CPU count is ";
const GPU_WARNING: &str =
    "sshpod does not configure GPU access; GPU requirements were not verified";

fn demanding(f: &Fixture) -> Result<()> {
    Ok(fs::write(
        f.0.join("project/.devcontainer.json"),
        DEMANDING,
    )?)
}

/// Every fact command runs through `timeout`; failing it leaves facts unknown.
fn hide_facts(f: &Fixture) -> Result<()> {
    script(&f.0.join("timeout"), "#!/bin/sh\nexit 1\n")
}

fn count_ssh_calls(f: &Fixture) -> Result<()> {
    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?;
    script(
        &ssh,
        &fixture.replacen(
            "#!/bin/sh\n",
            "#!/bin/sh\necho call >> \"$HOME/ssh-calls\"\n",
            1,
        ),
    )
}

fn wrap_remote(f: &Fixture, run: &str) -> Result<()> {
    let ssh = f.0.join("ssh");
    let fixture = fs::read_to_string(&ssh)?;
    script(&ssh, &fixture.patch("exec /bin/sh -c \"$6\"", run))
}

fn up(f: &Fixture, target: &str) -> Result<std::process::Output> {
    Ok(f.command(target)
        .args(["up", "demo", "--provider", target])
        .output()?)
}

#[test]
fn up_warns_about_unmet_requirements_and_proceeds() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    let output = up(&f, "local")?;
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    let checkout = f.0.join("project");
    for expected in [
        CPU_WARNING.to_owned(),
        "hostRequirements.memory requires 16777215tb (15.9 EiB); total memory is ".to_owned(),
        format!(
            "hostRequirements.storage requires 16777215tb (15.9 EiB); available storage at {} is ",
            checkout.display()
        ),
        GPU_WARNING.to_owned(),
    ] {
        assert!(stderr.contains(&expected), "{expected}\n{stderr}");
    }
    assert_eq!(stderr.matches(GPU_WARNING).count(), 1, "{stderr}");
    assert!(!stderr.contains("does not support yet"), "{stderr}");
    Ok(())
}

#[test]
fn up_never_applies_requirements_to_the_container() -> Result<()> {
    for provider in ["local", "remote"] {
        let f = Fixture::new()?;
        script(
            &f.0.join("custom podman"),
            include_str!("../fixtures/podman-lifecycle.sh"),
        )?;
        fs::write(
            f.0.join("project/.devcontainer.json"),
            r#"{"image":"alpine","hostRequirements":{"cpus":2,"memory":"4gb","storage":"1kb","gpu":{"cores":2,"memory":"1gb"}}}"#,
        )?;
        let output = up(&f, provider)?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{provider}: {stderr}");
        assert!(stderr.contains(GPU_WARNING), "{provider}: {stderr}");
        let arguments = fs::read_to_string(f.0.join("create-args"))?;
        for flag in ["--cpus", "--memory", "--device", "--gpus"] {
            assert!(
                !arguments
                    .lines()
                    .any(|argument| argument == flag || argument.starts_with(&format!("{flag}="))),
                "{provider} {flag}: {arguments}"
            );
        }
    }
    Ok(())
}

#[test]
fn up_proceeds_when_facts_are_unknown() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    hide_facts(&f)?;
    let output = up(&f, "local")?;
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    for expected in [
        "hostRequirements.cpus requires 4294967295; logical CPU count is unknown (advisory)",
        "total memory is unknown (advisory)",
        "is unknown (advisory)",
    ] {
        assert!(stderr.contains(expected), "{expected}\n{stderr}");
    }
    Ok(())
}

#[test]
fn up_warns_when_a_df_row_has_an_invalid_capacity_group() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","hostRequirements":{"storage":"1kb"}}"#,
    )?;
    // Read as 32 GiB, the group inside the mount point would meet the
    // requirement; it must leave the fact unknown instead.
    script(
        &f.0.join("df"),
        "#!/bin/sh\nprintf '%s\\n' 'Filesystem 1024-blocks Used Available Capacity Mounted on' \
         '/dev/x 100 91 -1 102% /srv/cache 67108864 33554432 33554432 50%'\n",
    )?;
    let output = up(&f, "local")?;
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    let expected = format!(
        "hostRequirements.storage requires 1kb (1.0 KiB); available storage at {} is unknown (advisory)",
        f.0.join("project").display()
    );
    assert!(stderr.contains(&expected), "{expected}\n{stderr}");
    Ok(())
}

#[test]
fn up_reads_facts_without_extra_ssh_invocations() -> Result<()> {
    let f = Fixture::new()?;
    count_ssh_calls(&f)?;
    let calls = f.0.join("ssh-calls");
    let mut counts = Vec::new();
    // The first run records the target's names; compare the steady state.
    for settings in [None, None, Some(DEMANDING)] {
        if let Some(settings) = settings {
            fs::write(f.0.join("project/.devcontainer.json"), settings)?;
        }
        let _ = fs::remove_file(&calls);
        let output = up(&f, "remote")?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(output.status.success(), "{stderr}");
        assert_eq!(stderr.contains(CPU_WARNING), settings.is_some(), "{stderr}");
        counts.push(fs::read_to_string(&calls)?.lines().count());
    }
    assert_eq!(counts.get(1), counts.get(2), "{counts:?}");
    Ok(())
}

#[test]
fn up_keeps_podman_availability_errors_when_reading_facts() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    fs::remove_file(f.0.join("custom podman"))?;
    for target in ["local", "remote"] {
        let output = up(&f, target)?;
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains(&format!("Podman is not installed on provider {target:?}")),
            "{stderr}"
        );
        assert!(!stderr.contains(CPU_WARNING), "{stderr}");
    }

    let f = Fixture::new()?;
    demanding(&f)?;
    wrap_remote(
        &f,
        "case \"$6\" in *sshpod-facts*) echo 'connection reset' >&2; exit 255 ;; esac\nexec /bin/sh -c \"$6\"",
    )?;
    let output = up(&f, "remote")?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("provider \"remote\" is unreachable: connection reset"),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn up_with_only_gpu_requirements_warns_and_checks_podman_directly() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(
        f.0.join("project/.devcontainer.json"),
        r#"{"image":"alpine","workspaceFolder":"/work tree","remoteUser":"developer","hostRequirements":{"gpu":true}}"#,
    )?;
    wrap_remote(
        &f,
        "printf '%s\\n' \"$6\" >> \"$HOME/ssh-commands\"\nexec /bin/sh -c \"$6\"",
    )?;
    let output = up(&f, "remote")?;
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    assert_eq!(stderr.matches(GPU_WARNING).count(), 1, "{stderr}");
    assert!(!stderr.contains("hostRequirements."), "{stderr}");
    let commands = fs::read_to_string(f.0.join("ssh-commands"))?;
    assert!(!commands.contains("sshpod-facts"), "{commands}");
    assert!(
        commands.lines().any(|line| line.contains("custom podman")
            && line.contains("--version")
            && !line.contains("/bin/sh")),
        "{commands}"
    );
    Ok(())
}

#[test]
fn up_accepts_the_version_when_facts_output_overflows() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    wrap_remote(
        &f,
        "/bin/sh -c \"$6\"\nstatus=$?\ncase \"$6\" in *sshpod-facts*) printf '%70000s\\n' '' ;; esac\nexit \"$status\"",
    )?;
    let output = up(&f, "remote")?;
    let stderr = String::from_utf8(output.stderr)?;
    ensure!(output.status.success(), "{stderr}");
    for expected in [
        "logical CPU count is unknown (advisory)",
        "total memory is unknown (advisory)",
        "is unknown (advisory)",
    ] {
        assert!(stderr.contains(expected), "{expected}\n{stderr}");
    }
    Ok(())
}

fn ready_podman(f: &Fixture) -> Result<()> {
    projecting_podman(f, ROOTLESS_INFO, "--version")
}

#[test]
fn check_lists_unmet_requirements_and_exits_successfully() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    ready_podman(&f)?;
    let checkout = f.0.join("project");
    let check = |args: &[&str]| {
        f.command("local")
            .current_dir(&checkout)
            .args(args)
            .output()
    };

    let output = check(&["check"])?;
    let stdout = String::from_utf8(output.stdout)?;
    ensure!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!stdout.contains("Unsupported"), "{stdout}");
    assert!(
        stdout.contains(
            "Needs provider: hostRequirements CPU, memory, and storage capacity (advisory)"
        )
    );
    assert!(
        stdout.contains(&format!("Warning: {GPU_WARNING}")),
        "{stdout}"
    );

    let output = check(&["check", "--provider", "local"])?;
    let stdout = String::from_utf8(output.stdout)?;
    ensure!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!stdout.contains("Unsupported"), "{stdout}");
    assert!(stdout.contains("Static compatibility checks passed"));
    assert!(stdout.contains("pass  Podman runtime"), "{stdout}");
    assert!(stdout.contains("Host CPUs: "), "{stdout}");
    assert!(
        stdout.contains(&format!("Warning: {CPU_WARNING}")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "Warning: hostRequirements.storage requires 16777215tb (15.9 EiB); available storage at {} is ",
            checkout.display()
        )),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn ssh_readiness_measures_the_estimate_and_never_sends_the_client_checkout() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    ready_podman(&f)?;
    wrap_remote(
        &f,
        "printf '%s\\n' \"$@\" >> \"$HOME/ssh-args\"\nexec /bin/sh -c \"$6\"",
    )?;
    let checkout = f.0.join("project");
    let checkout = checkout.to_str().context("fixture path is not UTF-8")?;
    let log = f.0.join("ssh-args");
    for action in ["check", "doctor"] {
        let _ = fs::remove_file(&log);
        // Readiness may fail on missing provider tools; only the arguments matter.
        let output = f
            .command("remote")
            .current_dir(checkout)
            .args([action, "--provider", "remote"])
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        assert!(
            stdout.contains(
                "Available storage for new checkouts (estimate: <SSH login directory>/.local/share/sshpod/workspaces): "
            ),
            "{action}: {stdout}"
        );
        let arguments = fs::read_to_string(&log)?;
        assert!(arguments.contains("estimate"), "{action}: {arguments}");
        assert!(
            arguments.contains(".local/share/sshpod/workspaces"),
            "{action}: {arguments}"
        );
        assert!(!arguments.contains(checkout), "{action}: {arguments}");
    }
    Ok(())
}

#[test]
fn doctor_escapes_invisible_characters_in_the_measured_path() -> Result<()> {
    let f = Fixture::new()?;
    ready_podman(&f)?;
    let directory = f.0.join("a\u{202e}b\u{2028}c\u{200b}d");
    fs::create_dir(&directory)?;
    let output = f
        .command("local")
        .current_dir(&directory)
        .args(["doctor", "--provider", "local"])
        .output()?;
    let stdout = String::from_utf8(output.stdout)?;
    ensure!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = format!(
        "Available storage at {}/a\\u{{202e}}b\\u{{2028}}c\\u{{200b}}d: ",
        f.0.display()
    );
    assert!(stdout.contains(&expected), "{expected}\n{stdout}");
    assert!(
        !stdout.contains(['\u{202e}', '\u{2028}', '\u{200b}']),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn an_oversized_fact_never_fails_readiness() -> Result<()> {
    let f = Fixture::new()?;
    demanding(&f)?;
    ready_podman(&f)?;
    script(&f.0.join("nproc"), "#!/bin/sh\nprintf '%05000d\\n' 7\n")?;
    for args in [
        ["check", "--provider", "local"].as_slice(),
        &["doctor", "--provider", "local"],
    ] {
        let output = f
            .command("local")
            .current_dir(f.0.join("project"))
            .args(args)
            .output()?;
        let stdout = String::from_utf8(output.stdout)?;
        ensure!(
            output.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("pass  Podman runtime"), "{stdout}");
        assert!(stdout.contains("Host CPUs: unknown\n"), "{stdout}");
    }
    Ok(())
}

#[test]
fn doctor_json_keeps_checks_and_adds_facts() -> Result<()> {
    let f = Fixture::new()?;
    ready_podman(&f)?;
    let doctor = || -> Result<Value> {
        let output = f
            .command("local")
            .args(["doctor", "--provider", "local", "--output", "json"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let report = doctor()?;
    assert_eq!(
        report.get("provider").and_then(Value::as_str),
        Some("local")
    );
    let checks = report
        .get("checks")
        .and_then(Value::as_array)
        .context("missing checks")?;
    assert!(checks.iter().any(|row| {
        row.get("check").and_then(Value::as_str) == Some("Podman runtime")
            && row.get("status").and_then(Value::as_str) == Some("pass")
    }));
    let facts = report
        .get("facts")
        .and_then(Value::as_object)
        .context("missing facts")?;
    let keys = facts.keys().map(String::as_str).collect::<Vec<_>>();
    assert_eq!(
        keys,
        ["available_storage_bytes", "cpus", "memory_bytes"],
        "{report}"
    );
    assert!(
        facts
            .values()
            .all(|value| value.is_u64() || value.is_null())
    );
    assert_eq!(
        report.pointer("/runtime/rootless").and_then(Value::as_bool),
        Some(true),
        "{report}"
    );

    hide_facts(&f)?;
    let report = doctor()?;
    let facts = report
        .get("facts")
        .and_then(Value::as_object)
        .context("missing facts")?;
    assert!(facts.values().all(Value::is_null), "{report}");
    Ok(())
}
