//! Inspect configured provider prerequisites without running project code.

use std::{
    borrow::Cow,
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
    detail: Cow<'static, str>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pass,
    Warn,
    Fail,
    Skip,
}

impl Outcome {
    const fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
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

#[derive(Clone, Copy, Default)]
pub(super) struct Requirements {
    pub(super) compose: bool,
    pub(super) features: bool,
}

/// Check a registered local or SSH provider and print every result.
///
/// # Errors
///
/// Returns an error if the provider is unknown, a required check fails,
/// or output cannot be written.
pub fn execute(name: &str, json: bool) -> Result<()> {
    execute_for_requirements(name, json, Requirements::default())
}

pub(super) fn execute_for_requirements(
    name: &str,
    json: bool,
    requirements: Requirements,
) -> Result<()> {
    validate_name(name, "provider")?;
    let settings = Store::discover()?.load()?;
    let provider = settings
        .provider(name)
        .with_context(|| format!("provider {name:?} does not exist"))?;
    let checks = inspect(
        &Executor::new(name, provider).noninteractive(),
        requirements,
    );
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

fn inspect(executor: &Executor, requirements: Requirements) -> Vec<CheckResult> {
    let remote = matches!(executor.provider(), Provider::Ssh { .. });
    let command = executor.probe_command(
        "/bin/sh",
        &[
            "-c".into(),
            include_str!("../../provider/health.sh").into(),
            "sshpod-doctor".into(),
            executor.provider().podman().into_owned(),
            if remote { "ssh" } else { "local" }.into(),
            if requirements.compose { "compose" } else { "" }.into(),
        ],
    );
    let (output, trouble) = match probe::run(command, Duration::from_secs(10), |_| false) {
        Ok(probe::ProbeOutput::Completed(status, output)) if status.success() => (output, None),
        Ok(probe::ProbeOutput::Completed(_, output)) => (
            output,
            Some(Cow::Borrowed("provider probe exited unsuccessfully")),
        ),
        Ok(probe::ProbeOutput::TimedOut(output)) => {
            (output, Some(Cow::Borrowed("provider probe timed out")))
        }
        Ok(probe::ProbeOutput::Matched) => (
            String::new(),
            Some(Cow::Borrowed("provider probe ended unexpectedly")),
        ),
        Err(error) => (
            String::new(),
            Some(Cow::Owned(format!(
                "provider probe could not run: {error:#}"
            ))),
        ),
    };
    report(remote, &output, trouble, requirements)
}

fn report(
    remote: bool,
    output: &str,
    trouble: Option<Cow<'static, str>>,
    requirements: Requirements,
) -> Vec<CheckResult> {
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
            }
            .into(),
        });
    }
    let finished = trouble.is_none();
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
        let completed = connected && (finished || has(&format!("{key}-failed")));
        row(has(key), completed, false, check, detail)
    };
    let runtime_check = |key: &str, check, detail| {
        let started = connected && has(&format!("{key}-started"));
        let completed = started && (finished || has(&format!("{key}-failed")));
        let mut result = row(has(key), completed, false, check, detail);
        if started && result.status == Outcome::Skip {
            result.detail = "inspection did not finish".into();
        }
        result
    };
    checks.push(required(
        "podman",
        "Podman CLI",
        "check the configured Podman executable",
    ));
    checks.push(runtime_check(
        "runtime",
        "Podman runtime",
        "run podman info on the provider",
    ));
    if remote {
        checks.extend(
            SSH_TOOLS
                .into_iter()
                .map(|(key, check, detail)| required(key, check, detail)),
        );
        if has("linger") || has("linger-disabled") {
            let enabled = has("linger");
            checks.push(CheckResult {
                check: "Login lingering",
                status: if enabled { Outcome::Pass } else { Outcome::Warn },
                detail: if enabled {
                    "enabled for the SSH login account"
                } else {
                    "disabled; rootless Podman may stop on logout; ask the host admin about loginctl enable-linger"
                }
                .into(),
            });
        }
    }
    checks.push(row(
        has("devcontainer"),
        connected && (finished || has("devcontainer-failed")),
        !requirements.features,
        "Dev Container CLI",
        if requirements.features {
            "install the Dev Container CLI to build project Features"
        } else {
            "optional dependency for Feature builds"
        },
    ));
    if requirements.compose {
        checks.push(runtime_check(
            "compose",
            "Podman Compose",
            "install a Podman Compose backend for this project",
        ));
    }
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
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Cow, Outcome, Requirements, report};

    #[test]
    fn disabled_lingering_warns_without_failing_provider_readiness() {
        let checks = report(
            true,
            "connected\nlinger-disabled\ngit\nflock\nmktemp\nrealpath\nmv\npodman\nruntime-started\nruntime\n",
            None,
            Requirements::default(),
        );
        assert!(checks.iter().all(|row| row.status != Outcome::Fail));
        assert!(
            checks
                .iter()
                .any(|row| row.check == "Login lingering" && row.status == Outcome::Warn)
        );
    }

    #[test]
    fn keeps_ssh_and_tool_results_after_the_runtime_check_times_out() {
        let checks = report(
            true,
            "connected\ngit\nflock-failed\nmktemp\nrealpath\nmv\npodman\nruntime-started\n",
            Some(Cow::Borrowed("provider probe timed out")),
            Requirements::default(),
        );
        for (check, outcome) in [
            ("SSH connection", Outcome::Pass),
            ("Provider probe", Outcome::Fail),
            ("Git", Outcome::Pass),
            ("flock", Outcome::Fail),
            ("Podman CLI", Outcome::Pass),
            ("Podman runtime", Outcome::Skip),
        ] {
            assert!(
                checks
                    .iter()
                    .any(|row| row.check == check && row.status == outcome),
                "{check}"
            );
        }
    }

    #[test]
    fn distinguishes_interrupted_compose_checks_from_missing_backends() {
        let requirements = Requirements {
            compose: true,
            ..Requirements::default()
        };
        let started = "connected\ndevcontainer-failed\npodman\nruntime\ncompose-started\n";
        for (output, trouble, outcome, detail) in [
            (
                started.to_owned(),
                Some(Cow::Borrowed("provider probe timed out")),
                Outcome::Skip,
                "inspection did not finish",
            ),
            (
                format!("{started}compose-failed\n"),
                None,
                Outcome::Fail,
                "install a Podman Compose backend for this project",
            ),
            (
                format!("{started}compose\n"),
                None,
                Outcome::Pass,
                "available",
            ),
            (
                "connected\ndevcontainer-failed\n".to_owned(),
                None,
                Outcome::Skip,
                "prerequisite unavailable",
            ),
        ] {
            let checks = report(false, &output, trouble, requirements);
            assert!(checks.iter().any(|row| {
                row.check == "Podman Compose" && row.status == outcome && row.detail == detail
            }));
        }
    }
}
