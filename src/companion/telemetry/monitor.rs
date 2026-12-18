//! Render the pinned agent's samples and add provider capacity when unbounded.

use std::{
    io::Write,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use serde_json::{Value, json};

use super::{Cpu, HealthSnapshot};
use crate::{devcontainer::ByteSize, diagnostics::bounded_quote, provider::facts::HostFacts};

/// Options forwarded to the companion monitor when explicitly selected.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Options {
    /// Sample once and exit.
    pub once: bool,
    /// Write one JSON object per sample.
    pub json: bool,
    /// Seconds between samples.
    pub interval: Option<u64>,
    /// Memory alert threshold in percent.
    pub memory_threshold: Option<u8>,
    /// CPU alert threshold in percent.
    pub cpu_threshold: Option<u8>,
    /// Workspace disk alert threshold in percent.
    pub disk_threshold: Option<u8>,
    /// Workspace inode alert threshold in percent.
    pub inode_threshold: Option<u8>,
    /// Herdr machine ID or label.
    pub herdr_machine: Option<String>,
    /// Herdr workspace ID.
    pub herdr_workspace: Option<String>,
}

impl Options {
    pub(crate) fn arguments(&self) -> Result<Vec<String>> {
        let mut args = vec!["monitor".to_owned()];
        if self.once {
            args.push("--once".into());
        }
        args.push("--json".into());
        if let Some(interval) = self.interval {
            ensure!(
                (1..=3600).contains(&interval),
                "--interval must be 1–3600 seconds"
            );
            args.extend(["--interval".into(), interval.to_string()]);
        }
        for (flag, value) in [
            ("--memory-threshold", self.memory_threshold),
            ("--cpu-threshold", self.cpu_threshold),
            ("--disk-threshold", self.disk_threshold),
            ("--inode-threshold", self.inode_threshold),
        ] {
            if let Some(value) = value {
                ensure!((1..=100).contains(&value), "{flag} must be 1–100 percent");
                args.extend([flag.into(), value.to_string()]);
            }
        }
        if let Some(machine) = &self.herdr_machine {
            args.extend([
                "--herdr-machine".into(),
                herdr_machine(machine).map_err(anyhow::Error::msg)?,
            ]);
        }
        if let Some(workspace) = &self.herdr_workspace {
            args.extend([
                "--herdr-workspace".into(),
                herdr_workspace(workspace).map_err(anyhow::Error::msg)?,
            ]);
        }
        Ok(args)
    }
}

pub(crate) fn herdr_machine(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" ._-".contains(&byte))
    {
        return Err("expected a Herdr machine ID or label using ASCII letters, digits, spaces, dots, underscores, or hyphens".into());
    }
    Ok(value.to_owned())
}

pub(crate) fn herdr_workspace(value: &str) -> Result<String, String> {
    if value.len() > 128
        || !value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err("expected a Herdr workspace ID using ASCII letters, digits, dots, underscores, or hyphens".into());
    }
    Ok(value.to_owned())
}

pub(crate) struct Monitor {
    host: HostFacts,
    previous: Option<HealthSnapshot>,
    memory_alert: AlertState,
    cpu_alert: AlertState,
}

impl Monitor {
    pub(crate) fn new(host: HostFacts, previous: Option<HealthSnapshot>) -> Self {
        Self {
            host,
            previous,
            memory_alert: AlertState::default(),
            cpu_alert: AlertState::default(),
        }
    }

    pub(crate) fn display(
        &mut self,
        line: &[u8],
        options: &Options,
        out: &mut impl Write,
    ) -> Result<()> {
        let mut document: Value = serde_json::from_slice(line)
            .map_err(|_| anyhow::anyhow!("invalid sshpod-agent monitor JSON"))?;
        let fields = document
            .as_object_mut()
            .context("invalid sshpod-agent monitor sample")?;
        let mut extra =
            ["source", "pressure_percent", "alerts"].map(|key| (key, fields.remove(key)));
        let snapshot = HealthSnapshot::parse(&serde_json::to_vec(&document)?)?;
        let rate = snapshot
            .cpu
            .as_ref()
            .and_then(|cpu| self.rate(cpu, &snapshot.captured_at));
        let (memory, cpu) = self.pressure(&snapshot, rate);
        let extra_fields = document
            .as_object_mut()
            .context("invalid health snapshot")?;
        for (key, value) in &mut extra {
            if let Some(value) = value.take() {
                extra_fields.insert((*key).into(), value);
            }
        }
        let pressure = extra_fields
            .entry("pressure_percent")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("invalid monitor pressure data")?;
        pressure.insert("memory".into(), json!(memory.percent));
        pressure.insert("cpu".into(), json!(cpu.percent));
        let alerts = extra_fields
            .entry("alerts")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("invalid monitor alerts")?;
        for (name, metric, state, threshold) in [
            (
                "memory",
                &memory,
                &mut self.memory_alert,
                options.memory_threshold,
            ),
            ("cpu", &cpu, &mut self.cpu_alert, options.cpu_threshold),
        ] {
            let threshold = threshold.unwrap_or(90);
            if metric.host_comparison
                && let Some(percent) = state.observe(metric.percent, threshold, options.once)
            {
                alerts.push(
                    json!({"metric": name, "percent": percent, "threshold_percent": threshold}),
                );
            }
        }
        extra_fields.insert(
            "host_capacity".into(),
            json!({"cpus": self.host.cpus, "memory_bytes": self.host.memory_bytes}),
        );
        if options.json {
            extra_fields.insert("cpu_usage_hundredths_of_a_core".into(), json!(rate));
            serde_json::to_writer(&mut *out, &document)?;
            writeln!(out)?;
        } else {
            write_sample(out, &snapshot, &document, &memory, &cpu, rate)?;
        }
        out.flush()?;
        self.previous = Some(snapshot);
        Ok(())
    }

    fn rate(&self, cpu: &Cpu, captured: &str) -> Option<u64> {
        let previous = self.previous.as_ref()?;
        let elapsed = captured
            .parse::<Timestamp>()
            .ok()?
            .as_microsecond()
            .checked_sub(
                previous
                    .captured_at
                    .parse::<Timestamp>()
                    .ok()?
                    .as_microsecond(),
            )?;
        let delta = cpu.usage.checked_sub(previous.cpu.as_ref()?.usage)?;
        percent(u128::from(delta), u128::try_from(elapsed).ok()?)
    }

    fn pressure(&self, snapshot: &HealthSnapshot, rate: Option<u64>) -> (Metric, Metric) {
        let memory = snapshot
            .memory
            .as_ref()
            .map_or_else(Metric::default, |memory| {
                let host_comparison = memory.max.is_none();
                Metric {
                    host_comparison,
                    percent: memory.max.or(self.host.memory_bytes).and_then(|total| {
                        percent(u128::from(memory.working_set()?), u128::from(total))
                    }),
                }
            });
        let cpu = snapshot.cpu.as_ref().map_or_else(Metric::default, |cpu| {
            let host_comparison = cpu.quota.is_none();
            Metric {
                host_comparison,
                percent: rate.and_then(|rate| match cpu.quota {
                    Some(quota) => u64::try_from(
                        u128::from(rate) * u128::from(cpu.period) / u128::from(quota.max(1)),
                    )
                    .ok()
                    .filter(|_| quota > 0),
                    None => rate.checked_div(self.host.cpus?),
                }),
            }
        });
        (memory, cpu)
    }
}

#[derive(Default)]
struct Metric {
    host_comparison: bool,
    percent: Option<u64>,
}

impl Metric {
    fn note(&self, capacity: Option<String>) -> String {
        if !self.host_comparison {
            return self
                .percent
                .map_or_else(String::new, |percent| format!(" ({percent}% of limit)"));
        }
        let Some(capacity) = capacity else {
            return "; provider host capacity unavailable, threshold cannot be evaluated"
                .to_owned();
        };
        self.percent.map_or_else(
            || format!("; provider host capacity {capacity}"),
            |percent| format!(" ({percent}% of provider host capacity {capacity})"),
        )
    }
}

#[derive(Default)]
struct AlertState {
    consecutive: u8,
    last: Option<Instant>,
}

impl AlertState {
    fn observe(&mut self, percent: Option<u64>, threshold: u8, once: bool) -> Option<u64> {
        let Some(percent) = percent.filter(|percent| *percent >= u64::from(threshold)) else {
            self.consecutive = 0;
            return None;
        };
        self.consecutive = self.consecutive.saturating_add(1);
        if (once || self.consecutive >= 2)
            && self
                .last
                .is_none_or(|sent| sent.elapsed() >= Duration::from_secs(300))
        {
            self.last = Some(Instant::now());
            Some(percent)
        } else {
            None
        }
    }
}

fn percent(used: u128, total: u128) -> Option<u64> {
    u64::try_from(used.checked_mul(100)?.checked_div(total)?).ok()
}

fn write_sample(
    out: &mut impl Write,
    snapshot: &HealthSnapshot,
    document: &Value,
    memory: &Metric,
    cpu: &Metric,
    rate: Option<u64>,
) -> Result<()> {
    let size = |bytes| ByteSize::new(bytes).binary().to_string();
    writeln!(
        out,
        "Workspace folder: {}",
        bounded_quote(&snapshot.workspace.workspace_folder)
    )?;
    for (label, value) in snapshot.rows() {
        match label {
            "Workspace health" => (),
            "Memory" => {
                let capacity = document
                    .pointer("/host_capacity/memory_bytes")
                    .and_then(Value::as_u64)
                    .map(size);
                writeln!(out, "Memory: {value}{}", memory.note(capacity))?;
            }
            "CPU" => {
                let usage = rate.map_or_else(
                    || "rate unavailable".into(),
                    |rate| format!("{}.{:02} cores in use", rate / 100, rate % 100),
                );
                let limit = snapshot.cpu.as_ref().map_or_else(
                    || "limit unavailable".into(),
                    |cpu| match cpu.quota {
                        None => "unlimited".into(),
                        Some(quota) => format!("{} µs quota / {} µs", quota, cpu.period),
                    },
                );
                let capacity = document
                    .pointer("/host_capacity/cpus")
                    .and_then(Value::as_u64)
                    .map(|cpus| format!("{cpus} cores"));
                writeln!(out, "CPU: {usage}, {limit}{}", cpu.note(capacity))?;
            }
            _ => writeln!(
                out,
                "{label}: {}",
                crate::diagnostics::bounded_quote(&value)
            )?,
        }
    }
    for (name, label) in [("disk", "Disk"), ("inodes", "Inode")] {
        if let Some(percent) = document
            .get("pressure_percent")
            .and_then(|values| values.get(name))
            .and_then(Value::as_u64)
        {
            writeln!(out, "{label} pressure: {percent}%")?;
        }
    }
    if let Some(alerts) = document.get("alerts").and_then(Value::as_array) {
        for alert in alerts {
            if let (Some(metric @ ("memory" | "cpu" | "disk" | "inodes")), Some(percent)) = (
                alert.get("metric").and_then(Value::as_str),
                alert.get("percent").and_then(Value::as_u64),
            ) {
                writeln!(out, "Pressure alert for {metric} at {percent}%")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../../tests/fixtures/companion/health-snapshot.json");

    #[test]
    fn unlimited_uses_host_capacity_and_two_cpu_counter_samples() -> Result<()> {
        let mut sample: Value = serde_json::from_str(SAMPLE)?;
        *sample
            .pointer_mut("/memory/max_bytes")
            .context("missing fixture metric")? = Value::Null;
        *sample
            .pointer_mut("/cpu/quota_usec")
            .context("missing fixture metric")? = Value::Null;
        let previous = HealthSnapshot::parse(&serde_json::to_vec(&sample)?)?;
        *sample
            .get_mut("captured_at")
            .context("missing fixture timestamp")? = json!("2026-12-16T12:00:01Z");
        *sample
            .pointer_mut("/cpu/usage_usec")
            .context("missing fixture metric")? = json!(1_054_321);
        let mut monitor = Monitor::new(
            HostFacts {
                memory_bytes: Some(2 << 30),
                cpus: Some(4),
                storage_bytes: None,
            },
            Some(previous),
        );
        let mut output = Vec::new();
        monitor.display(
            &serde_json::to_vec(&sample)?,
            &Options {
                once: true,
                json: true,
                memory_threshold: Some(25),
                cpu_threshold: Some(25),
                ..Options::default()
            },
            &mut output,
        )?;
        let output: Value = serde_json::from_slice(&output)?;
        assert_eq!(
            output
                .pointer("/pressure_percent/memory")
                .and_then(Value::as_u64),
            Some(25)
        );
        assert_eq!(
            output
                .pointer("/pressure_percent/cpu")
                .and_then(Value::as_u64),
            Some(25)
        );
        assert_eq!(
            output
                .get("cpu_usage_hundredths_of_a_core")
                .and_then(Value::as_u64),
            Some(100)
        );
        assert_eq!(
            output.get("alerts").and_then(Value::as_array).map(Vec::len),
            Some(2)
        );
        Ok(())
    }

    #[test]
    fn memory_pressure_uses_the_working_set_with_or_without_a_limit() -> Result<()> {
        let mut sample: Value = serde_json::from_str(SAMPLE)?;
        for (limit, capacity, expected) in [
            (Some(2_u64 << 30), None, Some(22)),
            (None, Some(4_u64 << 30), Some(11)),
            (None, None, None),
        ] {
            *sample.get_mut("memory").context("fixture missing memory")? = json!({
                "current_bytes": 1_793_148_846_u64,
                "max_bytes": limit,
                "inactive_file_bytes": 1_299_227_607_u64,
            });
            let bytes = serde_json::to_vec(&sample)?;
            let host = HostFacts {
                memory_bytes: capacity,
                ..HostFacts::default()
            };
            let options = Options {
                once: true,
                json: true,
                memory_threshold: Some(40),
                ..Options::default()
            };
            let mut output = Vec::new();
            Monitor::new(host, None).display(&bytes, &options, &mut output)?;
            let document: Value = serde_json::from_slice(&output)?;
            assert_eq!(
                document
                    .pointer("/pressure_percent/memory")
                    .and_then(Value::as_u64),
                expected
            );
            assert_eq!(document.get("memory"), sample.get("memory"));
            assert_eq!(document.get("alerts"), Some(&json!([])));
            output.clear();
            let options = Options {
                json: false,
                ..options
            };
            Monitor::new(host, None).display(&bytes, &options, &mut output)?;
            let text = String::from_utf8(output)?;
            assert!(text.contains("Memory: 471.0 MiB"), "{text}");
            // Every line is a label, a colon and its value.
            assert!(text.starts_with("Workspace folder: \""), "{text}");
            assert!(
                text.lines()
                    .all(|line| line.contains(": ") || line.starts_with("Pressure alert")),
                "{text}"
            );
        }
        Ok(())
    }

    #[test]
    fn unknown_and_racing_inactive_file_counters_are_safe() -> Result<()> {
        let mut sample: Value = serde_json::from_str(SAMPLE)?;
        let options = Options {
            once: true,
            json: true,
            memory_threshold: Some(1),
            ..Options::default()
        };
        for (inactive, expected) in [(None, None), (Some(20), Some(0))] {
            *sample.get_mut("memory").context("fixture missing memory")? = json!({
                "current_bytes": 10,
                "max_bytes": null,
                "inactive_file_bytes": inactive,
            });
            let mut output = Vec::new();
            Monitor::new(
                HostFacts {
                    memory_bytes: Some(100),
                    ..HostFacts::default()
                },
                None,
            )
            .display(&serde_json::to_vec(&sample)?, &options, &mut output)?;
            let document: Value = serde_json::from_slice(&output)?;
            assert_eq!(
                document
                    .pointer("/pressure_percent/memory")
                    .and_then(Value::as_u64),
                expected
            );
            assert_eq!(document.get("alerts"), Some(&json!([])));
        }
        Ok(())
    }

    #[test]
    fn reports_unlimited_with_unknown_host_capacity() -> Result<()> {
        let mut snapshot: Value = serde_json::from_str(SAMPLE)?;
        *snapshot
            .pointer_mut("/memory/max_bytes")
            .context("missing fixture metric")? = Value::Null;
        *snapshot
            .pointer_mut("/cpu/quota_usec")
            .context("missing fixture metric")? = Value::Null;
        let mut monitor = Monitor::new(HostFacts::default(), None);
        let mut out = Vec::new();
        monitor.display(
            &serde_json::to_vec(&snapshot)?,
            &Options::default(),
            &mut out,
        )?;
        let text = String::from_utf8(out)?;
        assert!(text.contains("512.0 MiB / unlimited"));
        assert!(text.contains("rate unavailable, unlimited"));
        assert!(text.contains("host capacity unavailable"));
        assert!(text.contains("1.0 GiB / 2.0 GiB available"));
        assert!(!text.contains("54321 µs used"));
        Ok(())
    }
}
