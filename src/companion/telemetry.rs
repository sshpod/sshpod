//! The v1 JSON status snapshot emitted by the pinned companion.

pub(crate) mod monitor;

use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize};

use crate::devcontainer::ByteSize;

pub(crate) const MAX_BYTES: usize = 64 * 1024;
const MAX_CAPTURED_AT: usize = 128;
const MAX_ISSUES: usize = 32;
const MAX_ISSUE_TEXT: usize = 512;

// A nullable field in the agent's schema is still required to appear.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HealthSnapshot {
    schema_version: u8,
    captured_at: String,
    workspace: WorkspaceIdentity,
    #[serde(deserialize_with = "nullable")]
    memory: Option<Memory>,
    #[serde(deserialize_with = "nullable")]
    cpu: Option<Cpu>,
    #[serde(deserialize_with = "nullable")]
    disk: Option<Disk>,
    issues: Vec<HealthIssue>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceIdentity {
    #[serde(deserialize_with = "nullable")]
    sshpod: Option<String>,
    #[serde(deserialize_with = "nullable")]
    workspace_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    workspace_uid: Option<String>,
    #[serde(deserialize_with = "nullable")]
    remote_containers: Option<String>,
    workspace_folder: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Memory {
    #[serde(rename = "current_bytes")]
    current: u64,
    #[serde(rename = "max_bytes", deserialize_with = "nullable")]
    max: Option<u64>,
    #[serde(rename = "inactive_file_bytes", default)]
    inactive_file: Option<u64>,
}

impl Memory {
    fn working_set(&self) -> Option<u64> {
        Some(self.current.saturating_sub(self.inactive_file?))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
/// CPU counters and limits measured in microseconds.
struct Cpu {
    #[serde(rename = "usage_usec")]
    usage: u64,
    #[serde(rename = "quota_usec", deserialize_with = "nullable")]
    quota: Option<u64>,
    #[serde(rename = "period_usec")]
    period: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Disk {
    bytes: Capacity,
    inodes: Capacity,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Capacity {
    total: u64,
    free: u64,
    available: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HealthIssue {
    metric: String,
    message: String,
}

impl HealthSnapshot {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_BYTES,
            "sshpod-agent health snapshot exceeds 64 KiB"
        );
        // Typed deserialization rejects duplicate fields, unknown fields, and
        // extra JSON values. Keep raw provider output out of diagnostics.
        let snapshot: Self = serde_json::from_slice(bytes).map_err(|error| {
            anyhow::anyhow!(
                "invalid sshpod-agent health JSON at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
        ensure!(
            snapshot.schema_version == 1,
            "unsupported sshpod-agent health schema version {} (expected 1)",
            snapshot.schema_version
        );
        ensure!(
            !snapshot.captured_at.trim().is_empty()
                && snapshot.captured_at.len() <= MAX_CAPTURED_AT
                && !snapshot.captured_at.chars().any(char::is_control),
            "invalid captured_at in sshpod-agent health snapshot"
        );
        ensure!(
            snapshot.issues.len() <= MAX_ISSUES
                && snapshot.issues.iter().all(|issue| {
                    issue.metric.len() <= MAX_ISSUE_TEXT && issue.message.len() <= MAX_ISSUE_TEXT
                }),
            "sshpod-agent health issues exceed the count or text limit"
        );
        Ok(snapshot)
    }

    pub(crate) fn rows(&self) -> Vec<(&'static str, String)> {
        let size = |bytes| ByteSize::new(bytes).binary().to_string();
        let unavailable = || "unavailable".to_owned();
        let memory = self.memory.as_ref().map_or_else(unavailable, |memory| {
            let limit = memory.max.map_or_else(|| "unlimited".into(), size);
            let usage = memory
                .working_set()
                .map_or_else(|| "working set unavailable".into(), size);
            format!("{usage} / {limit}")
        });
        let cpu = self.cpu.as_ref().map_or_else(unavailable, |cpu| {
            let quota = cpu.quota.map_or_else(
                || format!("unlimited quota, {} µs period", cpu.period),
                |quota| format!("quota {quota} µs / {} µs", cpu.period),
            );
            format!("{} µs used, {quota}", cpu.usage)
        });
        let (disk, inodes) = self.disk.as_ref().map_or_else(
            || (unavailable(), unavailable()),
            |disk| {
                (
                    format!(
                        "{} / {} available",
                        size(disk.bytes.available),
                        size(disk.bytes.total)
                    ),
                    format!(
                        "{} / {} available",
                        disk.inodes.available, disk.inodes.total
                    ),
                )
            },
        );
        let mut rows = vec![
            ("Workspace health", format!("sampled {}", self.captured_at)),
            ("Memory", memory),
            ("CPU", cpu),
            ("Disk", disk),
            ("Inodes", inodes),
        ];
        rows.extend(self.issues.iter().map(|issue| {
            (
                "Health issue",
                format!("{} ({})", issue.metric, issue.message),
            )
        }));
        rows
    }
}

#[cfg(test)]
mod tests;
