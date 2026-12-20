//! Inspect configured provider prerequisites without running project code.

mod restart;
mod runtime;

use std::{
    borrow::Cow,
    io::{self, Write},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::{
    config::{RestartPolicy, Store},
    devcontainer::{ByteSize, HostRequirements},
    provider::{
        Executor, Provider,
        facts::{self, HostFacts, StorageTarget},
        probe, validate_name,
    },
};
use runtime::RuntimeFacts;

#[derive(Serialize)]
struct CheckResult {
    check: &'static str,
    status: Outcome,
    detail: Cow<'static, str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Pass,
    /// Advisory: never changes the exit status.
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

const CHECKOUT_TOOLS: [(&str, &str, &str); 4] = [
    ("git", "Git", "install Git to clone workspaces"),
    (
        "flock",
        "flock",
        "install flock to serialize provider checkouts",
    ),
    ("mktemp", "mktemp", "install mktemp for atomic checkouts"),
    ("mv", "mv -nT", "install mv with -n and -T support"),
];

#[derive(Clone, Copy, Default)]
pub(super) struct Requirements {
    pub(super) compose: bool,
    pub(super) features: bool,
    pub(super) restart: RestartPolicy,
}

/// Check a registered local or SSH provider and print every result.
///
/// # Errors
///
/// Returns an error if the provider is unknown, a required check fails,
/// or output cannot be written.
pub fn execute(name: &str, json: bool) -> Result<()> {
    execute_for_requirements(name, json, Requirements::default(), None)
}

/// Host facts are inventory here; only `compare` from `check` turns them into
/// advisory warnings, which never fail readiness.
pub(super) fn execute_for_requirements(
    name: &str,
    json: bool,
    requirements: Requirements,
    compare: Option<&HostRequirements>,
) -> Result<()> {
    validate_name(name, "provider")?;
    let settings = Store::discover()?.load()?;
    let provider = settings
        .provider(name)
        .with_context(|| format!("provider {name:?} does not exist"))?;
    let requirements = Requirements {
        restart: settings.provider_restart(name),
        ..requirements
    };
    let storage = storage_target(provider);
    let (checks, Facts { host, runtime, .. }) = inspect(
        &Executor::new(name, provider).noninteractive(),
        requirements,
        &storage,
    );
    let mut out = io::stdout().lock();
    if json {
        let report = json_report(name, &checks, &host, &runtime);
        serde_json::to_writer(&mut out, &report)?;
        writeln!(out)?;
    } else {
        writeln!(out, "Provider: {name}")?;
        for row in &checks {
            writeln!(
                out,
                "{:<4}  {:<22} {}",
                row.status.label(),
                row.check,
                row.detail
            )?;
        }
        write_facts(&mut out, &host, &storage)?;
        for warning in compare
            .map(|wanted| crate::workspace::shortfalls(wanted, &host, &storage))
            .unwrap_or_default()
        {
            writeln!(out, "Warning: {warning}")?;
        }
    }
    ensure!(
        checks.iter().all(|row| row.status != Outcome::Fail),
        "provider readiness checks failed"
    );
    Ok(())
}

pub(super) fn inspection_json(
    name: &str,
    provider: &Provider,
    restart: RestartPolicy,
) -> (serde_json::Value, bool) {
    let (checks, Facts { host, runtime, .. }) = inspect(
        &Executor::new(name, provider).noninteractive(),
        Requirements {
            restart,
            ..Requirements::default()
        },
        &storage_target(provider),
    );
    let passed = checks.iter().all(|row| row.status != Outcome::Fail);
    (json_report(name, &checks, &host, &runtime), passed)
}

fn json_report(
    name: &str,
    checks: &[CheckResult],
    host: &HostFacts,
    runtime: &RuntimeFacts,
) -> serde_json::Value {
    serde_json::json!({
        "provider": name,
        "checks": checks,
        "facts": {
            "cpus": host.cpus,
            "memory_bytes": host.memory_bytes,
            "available_storage_bytes": host.storage_bytes,
        },
        "runtime": runtime.json(),
    })
}

/// Measure where a checkout would live without a workspace: the current
/// directory locally, or the default checkout parent over SSH, so no client
/// path is ever sent to the provider.
fn storage_target(provider: &Provider) -> StorageTarget {
    match provider {
        Provider::Ssh { .. } => StorageTarget::Estimate(crate::workspace::CHECKOUT_PARENT),
        Provider::Local { .. } => std::env::current_dir()
            .ok()
            .and_then(|directory| directory.to_str().map(StorageTarget::path))
            .unwrap_or(StorageTarget::Unmeasured),
    }
}

fn write_facts(out: &mut impl Write, host: &HostFacts, storage: &StorageTarget) -> io::Result<()> {
    let bytes = |value: Option<u64>| {
        value.map_or_else(
            || "unknown".to_owned(),
            |bytes| ByteSize::new(bytes).binary().to_string(),
        )
    };
    let cpus = host
        .cpus
        .map_or_else(|| "unknown".to_owned(), |count| count.to_string());
    writeln!(out, "Host CPUs: {cpus}")?;
    writeln!(out, "Host memory: {}", bytes(host.memory_bytes))?;
    writeln!(
        out,
        "Available storage {storage}: {}",
        bytes(host.storage_bytes)
    )
}

/// Facts read from a completed probe; unknown otherwise.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    host: HostFacts,
    runtime: RuntimeFacts,
    restart: restart::Support,
}

impl Facts {
    fn parse(readiness: &str, restart: Option<&str>) -> Self {
        Self {
            host: HostFacts::parse(readiness),
            runtime: RuntimeFacts::parse(readiness),
            restart: restart::Support::parse(restart),
        }
    }
}

fn inspect(
    executor: &Executor,
    requirements: Requirements,
    storage: &StorageTarget,
) -> (Vec<CheckResult>, Facts) {
    let remote = matches!(executor.provider(), Provider::Ssh { .. });
    let [storage_mode, storage_path] = storage.arguments();
    let command = executor.probe_command(
        "/bin/sh",
        &[
            "-c".into(),
            facts::READINESS_SCRIPT.into(),
            "sshpod-doctor".into(),
            executor.provider().podman().into_owned(),
            if remote { "ssh" } else { "local" }.into(),
            if requirements.compose { "compose" } else { "" }.into(),
            storage_mode,
            storage_path,
            crate::podman::RUNTIME_FORMAT.into(),
            if requirements.restart.disabled() {
                ""
            } else {
                "restart"
            }
            .into(),
        ],
    );
    let (output, trouble, facts) = outcome(probe::run(command, Duration::from_secs(10), |_| false));
    let mut checks = report(remote, &output, trouble, requirements, &facts.runtime);
    if !requirements.restart.disabled() {
        let has = |token| output.lines().any(|line| line == token);
        let matching_manager = match (has("restart-user"), has("restart-system")) {
            (true, false) => facts.runtime.provider_rootless() == Some(true),
            (false, true) => facts.runtime.provider_rootless() == Some(false),
            _ => false,
        };
        let service = match (has("restart-enabled"), has("restart-disabled")) {
            (true, false) => BootService::Enabled,
            (false, true) => BootService::Disabled,
            _ => BootService::Unverified,
        };
        checks.push(restart_check(
            has("connected"),
            service,
            matching_manager && facts.restart.ignores_unless_stopped(),
        ));
        checks.push(facts.restart.check(has("connected"), matching_manager));
    }
    (checks, facts)
}

/// The readiness output, any probe trouble, and the facts. Facts are read
/// only from a completed probe, or from the readiness prefix preceding a
/// cut-off restart tail. A cut-off field cannot become a fact.
fn outcome(result: Result<probe::ProbeOutput>) -> (String, Option<Cow<'static, str>>, Facts) {
    let unknown = Facts::default();
    match result {
        Ok(probe::ProbeOutput::Completed(status, mut output, _)) => {
            let (readiness, restart) = restart::split(&output);
            let facts = if status.success() {
                Facts::parse(readiness, restart)
            } else {
                unknown
            };
            let trouble = (!status.success())
                .then_some(Cow::Borrowed("provider probe exited unsuccessfully"));
            output.truncate(readiness.len());
            (output, trouble, facts)
        }
        Ok(
            probe::ProbeOutput::TimedOut(mut output, _) | probe::ProbeOutput::Exceeded(mut output),
        ) if facts::started(restart::split(&output).0) => {
            let (readiness, restart) = restart::split(&output);
            let facts = if restart.is_some() {
                Facts::parse(readiness, None)
            } else {
                unknown
            };
            output.truncate(readiness.len());
            (output, None, facts)
        }
        Ok(probe::ProbeOutput::TimedOut(output, _)) => (
            output,
            Some(Cow::Borrowed("provider probe timed out")),
            unknown,
        ),
        Ok(probe::ProbeOutput::Exceeded(output)) => (
            output,
            Some(Cow::Borrowed("provider probe returned too much output")),
            unknown,
        ),
        Ok(probe::ProbeOutput::Matched) => (
            String::new(),
            Some(Cow::Borrowed("provider probe ended unexpectedly")),
            unknown,
        ),
        Err(error) => (
            String::new(),
            Some(Cow::Owned(format!(
                "provider probe could not run: {error:#}"
            ))),
            unknown,
        ),
    }
}

/// What systemd reports for `podman-restart.service`.
#[derive(Clone, Copy)]
enum BootService {
    Enabled,
    Disabled,
    Unverified,
}

/// `unit_ignores_policy`: the installed unit never starts `unless-stopped`
/// containers, so enabling the service is not a step that can help.
fn restart_check(connected: bool, service: BootService, unit_ignores_policy: bool) -> CheckResult {
    let (status, detail) = match (connected, service) {
        (false, _) => (Outcome::Skip, "provider unavailable"),
        (_, BootService::Enabled) => (Outcome::Pass, "enabled for boot on the provider"),
        (_, BootService::Disabled) if unit_ignores_policy => (
            Outcome::Skip,
            "disabled for boot; enabling it would not help, because the installed unit does not start unless-stopped containers",
        ),
        (_, BootService::Disabled) => (
            Outcome::Warn,
            "disabled for boot; on the provider, run systemctl --user enable podman-restart.service (systemctl enable podman-restart.service for a rootful engine)",
        ),
        (_, BootService::Unverified) => (
            Outcome::Warn,
            "could not verify podman-restart.service; check the provider's systemd unit and user manager",
        ),
    };
    CheckResult {
        check: "Podman restart service",
        status,
        detail: detail.into(),
    }
}

fn report(
    remote: bool,
    output: &str,
    trouble: Option<Cow<'static, str>>,
    requirements: Requirements,
    runtime: &RuntimeFacts,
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
    let engine = runtime_check(
        "runtime",
        "Podman runtime",
        "run podman info on the provider",
    );
    let ready = engine.status == Outcome::Pass;
    checks.push(engine);
    checks.extend(runtime.checks(ready));
    if remote && ready {
        checks.extend(runtime.agent_policy());
    }
    checks.extend(CHECKOUT_TOOLS.into_iter().map(|(key, check, detail)| {
        let inspected = connected && (finished || has(&format!("{key}-failed")));
        row(has(key), inspected, !remote, check, detail)
    }));
    if remote {
        checks.push(required(
            "realpath",
            "realpath -m",
            "install realpath with -m support",
        ));
        if has("linger") || has("linger-disabled") {
            checks.push(login_lingering(has("linger")));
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
    checks.push(row(
        has("python3"),
        connected && (finished || has("python3-failed")),
        true,
        "Python 3",
        "optional dependency for delete --purge",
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

fn login_lingering(enabled: bool) -> CheckResult {
    let (status, detail) = if enabled {
        (Outcome::Pass, "enabled for the SSH login account")
    } else {
        (
            Outcome::Warn,
            "disabled; for workspaces that must survive logout, ask the provider administrator to run sudo loginctl enable-linger USER",
        )
    };
    CheckResult {
        check: "Login lingering",
        status,
        detail: detail.into(),
    }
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
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};

    use super::{
        Cow, Facts, Outcome, Requirements, RuntimeFacts, outcome, probe::ProbeOutput, report,
    };

    const ROOTLESS: &str = r#"[true,false,false,[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}],[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}]]"#;

    fn completed(output: &str) -> (Vec<(&'static str, Outcome)>, Facts) {
        let (output, trouble, facts) = outcome(Ok(ProbeOutput::Completed(
            ExitStatus::from_raw(0),
            output.to_owned(),
            String::new(),
        )));
        let checks = report(
            false,
            &output,
            trouble,
            Requirements::default(),
            &facts.runtime,
        );
        (
            checks
                .into_iter()
                .map(|row| (row.check, row.status))
                .collect(),
            facts,
        )
    }

    fn status(checks: &[(&'static str, Outcome)], check: &str) -> Option<Outcome> {
        checks
            .iter()
            .find(|(name, _)| *name == check)
            .map(|(_, status)| *status)
    }

    #[test]
    fn a_completed_probe_grades_the_projected_runtime() {
        let tokens = "connected\ndevcontainer\npodman\nruntime-started\nruntime\n";
        let (checks, facts) = completed(&format!(
            "{tokens}sshpod-fact:begin\nsshpod-fact:cpus=8\nsshpod-runtime:selinux-enforce=unknown\nsshpod-runtime:info={ROOTLESS}\n"
        ));
        assert_eq!(facts.host.cpus, Some(8));
        for check in [
            "Podman runtime",
            "Rootless",
            "Subordinate UIDs",
            "Subordinate GIDs",
            "SELinux",
        ] {
            assert_eq!(status(&checks, check), Some(Outcome::Pass), "{check}");
        }
    }

    #[test]
    fn explains_selinux_socket_policy_on_enforcing_ssh_providers() -> anyhow::Result<()> {
        use anyhow::Context;

        for (remote, enforce) in [(true, "1"), (true, "0"), (false, "1")] {
            let output = format!(
                "connected\npodman\nruntime-started\nruntime\nsshpod-fact:begin\nsshpod-runtime:selinux-enforce={enforce}\nsshpod-runtime:info=[true,true,false,null,null]\n"
            );
            let runtime = RuntimeFacts::parse(&output);
            let checks = report(remote, &output, None, Requirements::default(), &runtime);
            let agent = checks
                .iter()
                .find(|row| row.check == "SELinux agent forwarding");
            if remote && enforce == "1" {
                let agent = agent.context("SSH provider needs agent socket policy guidance")?;
                assert_eq!(agent.status, Outcome::Warn);
                for detail in [
                    "sshd_session_t",
                    "container_file_t",
                    "#selinux-agent-forwarding",
                ] {
                    assert!(agent.detail.contains(detail), "{}", agent.detail);
                }
            } else {
                assert!(agent.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn a_failed_projection_with_a_healthy_engine_passes_with_unknown_facts() {
        let (checks, facts) = completed(
            "connected\ndevcontainer\npodman\nruntime-started\nruntime\nsshpod-fact:begin\nsshpod-runtime:selinux-enforce=unknown\nsshpod-runtime:info=unknown\n",
        );
        assert_eq!(facts.runtime, RuntimeFacts::default());
        assert_eq!(status(&checks, "Podman runtime"), Some(Outcome::Pass));
        for check in [
            "Rootless",
            "Subordinate UIDs",
            "Subordinate GIDs",
            "SELinux",
        ] {
            assert_eq!(status(&checks, check), Some(Outcome::Warn), "{check}");
        }
        assert!(checks.iter().all(|(_, status)| *status != Outcome::Fail));
    }

    #[test]
    fn a_payload_shaped_like_a_token_or_fact_changes_nothing() {
        let tokens = "connected\ndevcontainer\npodman\nruntime-started\nruntime-failed\n";
        for payload in [
            "runtime",
            "connected",
            "sshpod-fact:begin",
            "sshpod-fact:cpus=99",
        ] {
            let (checks, facts) = completed(&format!(
                "{tokens}sshpod-runtime:selinux-enforce=unknown\nsshpod-runtime:info={payload}\n"
            ));
            assert_eq!(status(&checks, "Podman runtime"), Some(Outcome::Fail));
            assert_eq!(status(&checks, "Rootless"), Some(Outcome::Skip));
            assert_eq!(facts, Facts::default(), "{payload}");
        }
    }

    #[test]
    fn a_probe_cut_inside_the_payload_keeps_tokens_and_drops_runtime_facts() {
        let tokens = "connected\ndevcontainer\npodman\nruntime-started\nruntime\n";
        let cut = format!(
            "{tokens}sshpod-fact:begin\nsshpod-fact:cpus=8\nsshpod-fact:memory-kib=16\nsshpod-fact:storage-kib=4\nsshpod-runtime:selinux-enforce=1\nsshpod-runtime:info=[true,false,false,null"
        );
        for result in [
            ProbeOutput::TimedOut(cut.clone(), String::new()),
            ProbeOutput::Exceeded(cut.clone()),
        ] {
            let (output, trouble, facts) = outcome(Ok(result));
            assert!(trouble.is_none());
            assert_eq!(facts, Facts::default());
            let checks = report(
                false,
                &output,
                trouble,
                Requirements::default(),
                &facts.runtime,
            );
            assert!(
                checks
                    .iter()
                    .any(|row| row.check == "Podman runtime" && row.status == Outcome::Pass)
            );
            assert!(
                checks
                    .iter()
                    .any(|row| row.check == "Rootless" && row.status == Outcome::Warn)
            );
        }
    }

    #[test]
    fn restart_tail_cannot_supply_readiness_tokens_or_facts() {
        let payload = format!(
            "connected\npodman\nruntime-started\nruntime-failed\nsshpod-fact:begin\n\
             sshpod-fact:cpus=8\nsshpod-runtime:info={ROOTLESS}\n\
             sshpod-restart:unit\n/usr/bin/podman\npodman version 6.0.0\nconnected\nruntime\nrestart-enabled\nsshpod-fact:cpus=99\n"
        );
        for result in [
            ProbeOutput::Completed(ExitStatus::from_raw(0), payload.clone(), String::new()),
            ProbeOutput::TimedOut(payload.clone(), String::new()),
            ProbeOutput::Exceeded(payload.clone()),
        ] {
            let (readiness, trouble, facts) = outcome(Ok(result));
            assert!(trouble.is_none());
            assert_eq!(facts.host.cpus, Some(8));
            assert_eq!(facts.runtime.provider_rootless(), Some(true));
            assert!(
                !readiness
                    .lines()
                    .any(|line| matches!(line, "runtime" | "restart-enabled"))
            );
            assert_eq!(facts.restart, super::restart::Support::Unknown);
        }
        let (_, trouble, facts) = outcome(Ok(ProbeOutput::Completed(
            ExitStatus::from_raw(1 << 8),
            payload,
            String::new(),
        )));
        assert!(trouble.is_some());
        assert_eq!(facts, Facts::default());
    }

    #[test]
    fn only_failures_change_the_exit_status() {
        let tokens = "connected\ndevcontainer\npodman\nruntime-started\nruntime\n";
        let singleton = r#"[{"container_id":0,"host_id":1000,"size":1}]"#;
        for (info, fails) in [
            ("[false,true,true,null,null]".to_owned(), false),
            (format!("[true,true,false,{singleton},{singleton}]"), true),
        ] {
            let (checks, _) = completed(&format!(
                "{tokens}sshpod-runtime:selinux-enforce=0\nsshpod-runtime:info={info}\n"
            ));
            assert!(
                checks.iter().any(|(_, status)| *status == Outcome::Warn),
                "{info}"
            );
            assert_eq!(
                checks.iter().any(|(_, status)| *status == Outcome::Fail),
                fails,
                "{info}"
            );
        }
    }

    #[test]
    fn a_cut_off_facts_tail_keeps_readiness_and_leaves_facts_unknown() {
        let tokens = "connected\ndevcontainer\npodman\nruntime-started\nruntime\n";
        // The last value is cut inside its digits; it must not become a fact.
        let partial =
            format!("{tokens}sshpod-fact:begin\nsshpod-fact:cpus=8\nsshpod-fact:memory-kib=16");
        for result in [
            ProbeOutput::TimedOut(partial.clone(), String::new()),
            ProbeOutput::Exceeded(partial.clone()),
        ] {
            let (output, trouble, facts) = outcome(Ok(result));
            assert!(trouble.is_none());
            assert_eq!(facts, Facts::default());
            let checks = report(
                false,
                &output,
                trouble,
                Requirements::default(),
                &facts.runtime,
            );
            assert!(checks.iter().all(|row| row.status != Outcome::Fail));
            assert!(
                checks
                    .iter()
                    .any(|row| row.check == "Podman runtime" && row.status == Outcome::Pass)
            );
        }
        for (result, expected) in [
            (
                ProbeOutput::TimedOut(tokens.to_owned(), String::new()),
                "provider probe timed out",
            ),
            (
                ProbeOutput::Exceeded(tokens.to_owned()),
                "provider probe returned too much output",
            ),
        ] {
            let (_, trouble, facts) = outcome(Ok(result));
            assert_eq!(trouble.as_deref(), Some(expected));
            assert_eq!(facts, Facts::default());
        }
    }

    #[test]
    fn disabled_lingering_warns_without_failing_provider_readiness() {
        let checks = report(
            true,
            "connected\nlinger-disabled\ngit\nflock\nmktemp\nrealpath\nmv\npodman\nruntime-started\nruntime\n",
            None,
            Requirements::default(),
            &RuntimeFacts::default(),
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
            &RuntimeFacts::default(),
        );
        for (check, outcome) in [
            ("SSH connection", Outcome::Pass),
            ("Provider probe", Outcome::Fail),
            ("Git", Outcome::Pass),
            ("flock", Outcome::Fail),
            ("Podman CLI", Outcome::Pass),
            ("Podman runtime", Outcome::Skip),
            ("Rootless", Outcome::Skip),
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
            let checks = report(
                false,
                &output,
                trouble,
                requirements,
                &RuntimeFacts::default(),
            );
            assert!(checks.iter().any(|row| {
                row.check == "Podman Compose" && row.status == outcome && row.detail == detail
            }));
        }
    }
}
