//! Compare advisory `hostRequirements` with provider facts. Shortfalls and
//! unknown facts are warnings only; they never fail an operation.

use crate::{
    devcontainer::{ByteSize, GpuRequirement, HostRequirements},
    provider::facts::{HostFacts, StorageTarget},
};

pub(crate) const GPU_WARNING: &str =
    "sshpod does not configure GPU access; GPU requirements were not verified";

/// Warn once when the project asks for a GPU in any form.
pub(crate) fn gpu_warning(requirements: &HostRequirements) -> Option<&'static str> {
    requirements
        .gpu
        .is_some_and(GpuRequirement::requested)
        .then_some(GPU_WARNING)
}

/// Describe each CPU, memory, or storage requirement that is unmet or cannot
/// be compared. Equal counts as met.
pub(crate) fn shortfalls(
    requirements: &HostRequirements,
    facts: &HostFacts,
    storage: &StorageTarget,
) -> Vec<String> {
    let mut findings = Vec::new();
    if let Some(cpus) = requirements.cpus {
        let required = u64::from(cpus.get());
        let observed = match facts.cpus {
            Some(count) if count >= required => None,
            Some(count) => Some(count.to_string()),
            None => Some("unknown".to_owned()),
        };
        if let Some(observed) = observed {
            findings.push(format!(
                "hostRequirements.cpus requires {required}; logical CPU count is {observed} (advisory)"
            ));
        }
    }
    let sizes = [
        (
            "memory",
            requirements.memory,
            facts.memory_bytes,
            "total memory".to_owned(),
        ),
        (
            "storage",
            requirements.storage,
            facts.storage_bytes,
            format!("available storage {storage}"),
        ),
    ];
    for (property, required, observed, subject) in sizes {
        let Some(required) = required else {
            continue;
        };
        let observed = match observed {
            Some(bytes) if bytes >= required.bytes() => continue,
            Some(bytes) => ByteSize::new(bytes).binary().to_string(),
            None => "unknown".to_owned(),
        };
        findings.push(format!(
            "hostRequirements.{property} requires {required} ({}); {subject} is {observed} (advisory)",
            required.binary()
        ));
    }
    findings
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::{GPU_WARNING, gpu_warning, shortfalls};
    use crate::{
        devcontainer::{ByteSize, GpuDetails, GpuRequirement, HostRequirements},
        provider::facts::{HostFacts, StorageTarget},
    };

    const GIB: u64 = 1024 * 1024 * 1024;

    fn requirements() -> HostRequirements {
        HostRequirements {
            cpus: NonZeroU32::new(4),
            memory: Some(ByteSize::new(4 * GIB)),
            storage: Some(ByteSize::new(32 * GIB)),
            gpu: None,
        }
    }

    fn facts(cpus: u64, memory: u64, storage: u64) -> HostFacts {
        HostFacts {
            cpus: Some(cpus),
            memory_bytes: Some(memory),
            storage_bytes: Some(storage),
        }
    }

    #[test]
    fn requirements_above_or_equal_to_facts_are_met() {
        let storage = StorageTarget::path("/srv/checkout");
        for host in [facts(4, 4 * GIB, 32 * GIB), facts(64, 64 * GIB, 1024 * GIB)] {
            assert_eq!(
                shortfalls(&requirements(), &host, &storage),
                [] as [&str; 0]
            );
        }
    }

    #[test]
    fn facts_below_requirements_are_listed_with_both_values() {
        let findings = shortfalls(
            &requirements(),
            &facts(3, 2 * GIB, 32 * GIB - 1),
            &StorageTarget::path("/srv/checkout"),
        );
        assert_eq!(
            findings,
            [
                "hostRequirements.cpus requires 4; logical CPU count is 3 (advisory)",
                "hostRequirements.memory requires 4gb (4.0 GiB); total memory is 2.0 GiB (advisory)",
                "hostRequirements.storage requires 32gb (32.0 GiB); available storage at /srv/checkout is 31.9 GiB (advisory)",
            ]
        );
    }

    #[test]
    fn storage_warnings_escape_invisible_path_characters() {
        let findings = shortfalls(
            &requirements(),
            &facts(4, 4 * GIB, GIB),
            &StorageTarget::path("/srv/\u{202e}kcab\u{2028}x\u{200b}y\u{feff}"),
        );
        assert_eq!(
            findings,
            [
                "hostRequirements.storage requires 32gb (32.0 GiB); available storage at /srv/\\u{202e}kcab\\u{2028}x\\u{200b}y\\u{feff} is 1.0 GiB (advisory)",
            ]
        );
    }

    #[test]
    fn unknown_facts_are_warnings_never_passes() {
        let findings = shortfalls(
            &requirements(),
            &HostFacts::default(),
            &StorageTarget::Estimate(".local/share/sshpod/workspaces"),
        );
        assert_eq!(
            findings,
            [
                "hostRequirements.cpus requires 4; logical CPU count is unknown (advisory)",
                "hostRequirements.memory requires 4gb (4.0 GiB); total memory is unknown (advisory)",
                "hostRequirements.storage requires 32gb (32.0 GiB); available storage for new checkouts (estimate: <SSH login directory>/.local/share/sshpod/workspaces) is unknown (advisory)",
            ]
        );
        assert_eq!(
            shortfalls(
                &HostRequirements::default(),
                &HostFacts::default(),
                &StorageTarget::Unmeasured
            ),
            [] as [&str; 0]
        );
    }

    #[test]
    fn every_requested_gpu_form_warns_and_disabled_is_quiet() {
        for (gpu, warns) in [
            (None, false),
            (Some(GpuRequirement::Disabled), false),
            (Some(GpuRequirement::Required), true),
            (Some(GpuRequirement::Optional), true),
            (Some(GpuRequirement::Detailed(GpuDetails::default())), true),
        ] {
            let requirements = HostRequirements {
                gpu,
                ..HostRequirements::default()
            };
            assert_eq!(gpu_warning(&requirements), warns.then_some(GPU_WARNING));
        }
    }
}
