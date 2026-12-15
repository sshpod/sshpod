use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output, Stdio},
};

use super::SESSION;
use crate::config::TempDir;
use anyhow::{Context, Result};

const GENERATION: &str = "deadbeefdeadbeefdeadbeefdeadbeef";

/// Keep the mutation and deletion logic intact, including its fd checks,
/// but simulate the container's procfs in the private test directory.
fn start(root: &Path, op: &str, generation: &str) -> Result<std::process::Child> {
    fs::write(root.join("fdinfo"), "mnt_id: 9\n")?;
    let script = SESSION
        .replace("/proc/self/mountinfo", "/dev/null")
        .replace("/proc/self/fdinfo/3", "fdinfo");
    let mut child = Command::new("/bin/sh")
        .current_dir(root)
        .args(["-c", &script, "sh", op, "dev"])
        .arg(root.join("target"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    writeln!(
        child.stdin.as_mut().context("stdin")?,
        "{} 9 {generation} 123 input:3",
        root.display()
    )?;
    Ok(child)
}

fn run(root: &Path, op: &str, decision: &str) -> Result<Output> {
    let mut child = start(root, op, GENERATION)?;
    let mut input = child.stdin.take().context("stdin")?;
    if !decision.is_empty() {
        writeln!(input, "{decision}")?;
    }
    drop(input);
    Ok(child.wait_with_output()?)
}

#[test]
fn retirement_never_follows_links_or_removes_unlisted_entries() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    let generation = root.join(format!(".sshpod-secret-v1-{GENERATION}"));
    let files = generation.join("files");
    fs::create_dir_all(&files)?;
    let outside = root.join("outside");
    fs::write(&outside, "untouched")?;
    let link = root.join("target");
    symlink(&files, &link)?;
    let marker = generation.join("meta");
    for bad in [
        "../outside:1",
        "input:1 input:2",
        "*:1",
        "input:2\nextra",
        "input:99999999",
    ] {
        fs::write(
            &marker,
            format!("v1 {}/target {GENERATION} 123 dev {bad}\n", root.display()),
        )?;
        assert!(!run(&root, "rm", "")?.status.success());
        assert!(link.is_symlink());
    }
    fs::write(
        &marker,
        format!(
            "v1 {}/target {GENERATION} 123 dev input:1\n",
            root.display()
        ),
    )?;
    symlink(&outside, files.join("input"))?;
    assert!(!run(&root, "rm", "")?.status.success());
    assert!(files.join("input").is_symlink());
    fs::remove_file(files.join("input"))?;
    fs::write(files.join(".surprise"), "retain")?;
    assert!(!run(&root, "rm", "")?.status.success());
    assert!(marker.exists() && files.join(".surprise").exists());
    fs::remove_file(files.join(".surprise"))?;
    assert!(run(&root, "rm", "")?.status.success());
    assert!(!generation.exists());
    assert_eq!(fs::read_to_string(outside)?, "untouched");
    Ok(())
}

#[test]
fn removal_preserves_other_targets_and_refuses_directories_and_dangling_links() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    let generation = root.join(format!(".sshpod-secret-v1-{GENERATION}"));
    fs::create_dir_all(generation.join("files"))?;
    let marker = generation.join("meta");
    fs::write(
        &marker,
        format!("v1 {}/other {GENERATION} 123 dev foo:0\n", root.display()),
    )?;
    let link = root.join("target");
    for destination in [generation.join("files"), root.join("missing")] {
        symlink(destination, &link)?;
        assert!(!run(&root, "rm", "")?.status.success());
        assert!(link.is_symlink());
        fs::remove_file(&link)?;
    }
    fs::create_dir(&link)?;
    assert!(!run(&root, "rm", "")?.status.success());
    fs::remove_dir(link)?;
    assert!(run(&root, "rm", "")?.status.success());
    assert!(marker.exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn missing_file_cannot_publish_and_eof_cleans_the_generation() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    for decision in ["", "publish"] {
        let result = run(&root, "put", decision)?;
        assert!(!result.status.success());
        let output = String::from_utf8(result.stdout)?;
        assert!(output.contains("ready\n"));
        assert_eq!(output.contains("short\n"), decision == "publish");
        assert_eq!(fs::read_dir(&root)?.count(), 1); // only simulated fdinfo
    }
    Ok(())
}

#[test]
fn file_readiness_requires_matching_descriptor_and_exclusive_creation() -> Result<()> {
    let tmp = TempDir::new()?;
    let root = tmp.path().canonicalize()?;
    let script = super::FILE.replace("/proc/self/fdinfo/3", "fdinfo");
    let write = |name: &str| {
        Command::new("sh")
            .args(["-c", &script, "sh", "file"])
            .arg(&root)
            .args([name, "9"])
            .output()
    };
    for evidence in ["", "mnt_id: 91\n", "ino: 9\n"] {
        fs::write(root.join("fdinfo"), evidence)?;
        let output = write("new")?;
        assert!(!output.status.success() && output.stdout.is_empty());
        fs::remove_file(root.join("new"))?;
    }
    fs::write(root.join("fdinfo"), "mnt_id: 9\n")?;
    fs::write(root.join("old"), "preserve")?;
    symlink("old", root.join("link"))?;
    for name in ["link", "old"] {
        let output = write(name)?;
        assert!(!output.status.success() && output.stdout.is_empty());
    }
    assert_eq!(fs::read(root.join("old"))?, b"preserve");
    let output = write("new")?;
    assert!(output.status.success() && output.stdout == b"ready\n");
    Ok(())
}

#[test]
fn names_missing_tools_without_probing_the_target() -> Result<()> {
    let tmp = TempDir::new()?;
    let tools = ["cat", "mkdir", "ln", "mv", "rm", "rmdir", "chmod", "wc"];
    for tool in tools {
        symlink("/bin/sh", tmp.path().join(tool))?;
    }
    for tool in tools {
        let path = tmp.path().join(tool);
        fs::remove_file(&path)?;
        let output = Command::new("/bin/sh")
            .env("PATH", tmp.path())
            .args(["-c", SESSION, "sh", "put", "dev", "/absent/sub"])
            .output()?;
        assert!(!output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("missing {tool}\n")
        );
        symlink("/bin/sh", path)?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn simultaneous_coordinators_contend_then_retry_after_publication() -> Result<()> {
    use std::io::{BufRead, BufReader};
    const FIRST: &str = "11111111111111111111111111111111";
    for op in ["put", "rm"] {
        let tmp = TempDir::new()?;
        let root = tmp.path().canonicalize()?;
        let mut owner = start(&root, "put", FIRST)?;
        let mut lines = BufReader::new(owner.stdout.take().context("stdout")?).lines();
        assert!(
            lines
                .next()
                .transpose()?
                .is_some_and(|line| line.starts_with("mounts-v1 "))
        );
        assert_eq!(lines.next().transpose()?.as_deref(), Some("end"));
        assert_eq!(lines.next().transpose()?.as_deref(), Some("ready"));
        let competing = run(&root, op, "")?;
        assert!(!competing.status.success() && competing.stdout.ends_with(b"busy\n"));
        fs::write(
            root.join(format!(".sshpod-secret-v1-{FIRST}/files/input")),
            "one",
        )?;
        writeln!(owner.stdin.take().context("stdin")?, "publish")?;
        assert!(owner.wait()?.success());
        assert_eq!(lines.next().transpose()?.as_deref(), Some("published"));

        if op == "rm" {
            assert!(run(&root, op, "")?.status.success());
            assert!(!root.join("target").is_symlink());
        } else {
            let mut retry = start(&root, op, GENERATION)?;
            let mut responses = BufReader::new(retry.stdout.take().context("stdout")?).lines();
            assert_eq!(responses.nth(2).transpose()?.as_deref(), Some("ready"));
            fs::write(
                root.join(format!(".sshpod-secret-v1-{GENERATION}/files/input")),
                "two",
            )?;
            writeln!(retry.stdin.take().context("stdin")?, "publish")?;
            assert!(retry.wait()?.success());
            assert_eq!(fs::read(root.join("target/input"))?, b"two");
        }
        assert!(!root.join(format!(".sshpod-secret-v1-{FIRST}")).exists());
    }
    Ok(())
}
