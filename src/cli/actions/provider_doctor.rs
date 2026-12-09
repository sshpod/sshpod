//! Inspect configured provider prerequisites without running project code.

use std::{
    io::{self, Write},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::{
    config::Store,
    provider::{Executor, Provider, probe, validate_name},
};

#[derive(Serialize)]
struct CheckResult {
    check: &'static str,
    status: Outcome,
    detail: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pass,
    Fail,
    Skip,
}

impl Outcome {
    const fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

const SSH_TOOLS: [(&str, &str, &str); 5] = [
    ("git", "Git", "install Git to clone workspaces"),
    (
        "flock",
        "flock",
        "install flock to serialize provider checkouts",
    ),
    ("mktemp", "mktemp", "install mktemp for atomic checkouts"),
    (
        "realpath",
        "realpath -m",
        "install realpath with -m support",
    ),
    ("mv", "mv -nT", "install mv with -n and -T support"),
];

/// Check a registered local or SSH provider and print every result.
///
/// # Errors
///
/// Returns an error if the provider is unknown, a required check fails,
/// or output cannot be written.
pub fn execute(name: &str, json: bool) -> Result<()> {
    validate_name(name, "provider")?;
    let settings = Store::discover()?.load()?;
    let provider = settings
        .provider(name)
        .with_context(|| format!("provider {name:?} does not exist"))?;
    let checks = inspect(&Executor::new(name, provider).noninteractive());
    let mut out = io::stdout().lock();
    if json {
        let report = serde_json::json!({ "provider": name, "checks": checks });
        serde_json::to_writer(&mut out, &report)?;
        writeln!(out)?;
    } else {
        writeln!(out, "Provider: {name}")?;
        for row in &checks {
            writeln!(
                out,
                "{:<4}  {:<17} {}",
                row.status.label(),
                row.check,
                row.detail
            )?;
        }
    }
    ensure!(
        checks.iter().all(|row| row.status != Outcome::Fail),
        "provider readiness checks failed"
    );
    Ok(())
}

fn inspect(executor: &Executor) -> Vec<CheckResult> {
    let remote = matches!(executor.provider(), Provider::Ssh { .. });
    let command = executor.probe_command(
        "/bin/sh",
        &[
            "-c".into(),
            include_str!("../../provider/health.sh").into(),
            "sshpod-doctor".into(),
            executor.provider().podman().into_owned(),
            if remote { "ssh" } else { "local" }.into(),
        ],
    );
    let (output, trouble) = match probe::run(command, Duration::from_secs(10), |_| false) {
        Ok(probe::ProbeOutput::Completed(status, output)) if status.success() => (output, None),
        Ok(probe::ProbeOutput::Completed(_, output)) => {
            (output, Some("provider probe exited unsuccessfully"))
        }
        Ok(probe::ProbeOutput::TimedOut(output)) => (output, Some("provider probe timed out")),
        Ok(probe::ProbeOutput::Matched) => {
            (String::new(), Some("provider probe ended unexpectedly"))
        }
        Err(_) => (String::new(), Some("provider probe could not run")),
    };
    report(remote, &output, trouble)
}

fn report(remote: bool, output: &str, trouble: Option<&'static str>) -> Vec<CheckResult> {
    let has = |key: &str| output.lines().any(|line| line == key);
    let connected = has("connected");
    let mut checks = Vec::new();
    if remote {
        checks.push(CheckResult {
            check: "SSH connection",
            status: if connected {
                Outcome::Pass
            } else {
                Outcome::Fail
            },
            detail: if connected {
                "authenticated without prompts"
            } else {
                "check host reachability, trusted host key, and SSH credentials"
            },
        });
    }
    if let Some(detail) = trouble
        && (connected || !remote)
    {
        checks.push(CheckResult {
            check: "Provider probe",
            status: Outcome::Fail,
            detail,
        });
    }
    let required = |key: &str, check, detail| {
        let completed = connected && (trouble.is_none() || has(&format!("{key}-failed")));
        row(has(key), completed, false, check, detail)
    };
    checks.push(required(
        "podman",
        "Podman CLI",
        "check the configured Podman executable",
    ));
    checks.push(row(
        has("runtime"),
        connected && has("runtime-started"),
        false,
        "Podman runtime",
        "run podman info on the provider",
    ));
    if remote {
        checks.extend(
            SSH_TOOLS
                .into_iter()
                .map(|(key, check, detail)| required(key, check, detail)),
        );
    }
    checks.push(row(
        has("devcontainer"),
        connected,
        true,
        "Dev Container CLI",
        "optional dependency for Feature builds",
    ));
    checks
}

fn row(
    found: bool,
    inspected: bool,
    optional: bool,
    check: &'static str,
    detail: &'static str,
) -> CheckResult {
    let (status, detail) = if found {
        (Outcome::Pass, "available")
    } else if !inspected {
        (Outcome::Skip, "prerequisite unavailable")
    } else if optional {
        (Outcome::Skip, detail)
    } else {
        (Outcome::Fail, detail)
    };
    CheckResult {
        check,
        status,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::{Outcome, report};

    #[test]
    fn keeps_ssh_and_tool_results_after_the_runtime_check_times_out() {
        let checks = report(
            true,
            "connected\ngit\nflock-failed\nmktemp\nrealpath\nmv\npodman\nruntime-started\n",
            Some("provider probe timed out"),
        );
        for (check, outcome) in [
            ("SSH connection", Outcome::Pass),
            ("Git", Outcome::Pass),
            ("flock", Outcome::Fail),
            ("Podman CLI", Outcome::Pass),
            ("Podman runtime", Outcome::Fail),
        ] {
            assert!(
                checks
                    .iter()
                    .any(|row| row.check == check && row.status == outcome),
                "{check}"
            );
        }
    }
}
