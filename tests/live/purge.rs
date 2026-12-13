//! Checkout purge against the real Podman inventory: stopped containers,
//! external root filesystems and bind-backed volumes, in a disposable store.

use std::process::{Command, Stdio};

#[test]
#[ignore = "requires rootless Linux Podman, Python 3, dash and Git"]
fn purge_vetoes_and_removes_with_real_podman() -> anyhow::Result<()> {
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/fixtures/purge_provider.py", "LivePodman"])
        .env("SSHPOD_TEST_LIVE_PODMAN", "1")
        .stdin(Stdio::null())
        .output()?;
    let report = String::from_utf8_lossy(&output.stderr);
    anyhow::ensure!(output.status.success(), "{report}");
    anyhow::ensure!(!report.contains("skipped"), "{report}");
    Ok(())
}
