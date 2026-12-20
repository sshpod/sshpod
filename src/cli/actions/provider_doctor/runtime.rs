//! Grade the runtime facts projected by the readiness probe.

use std::borrow::Cow;

use crate::{
    podman::RuntimeInfo,
    provider::facts::{RuntimeProbe, SelinuxMode},
};

use super::{CheckResult, Outcome};

const CHECKS: [&str; 4] = [
    "Rootless",
    "Subordinate UIDs",
    "Subordinate GIDs",
    "SELinux",
];

#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct RuntimeFacts {
    info: RuntimeInfo,
    selinux_mode: Option<SelinuxMode>,
}

#[derive(Clone, Copy)]
enum IdKind {
    User,
    Group,
}

impl RuntimeFacts {
    pub(super) fn parse(output: &str) -> Self {
        let probe = RuntimeProbe::parse(output);
        let info = probe.info.map(RuntimeInfo::decode).unwrap_or_default();
        let selinux_mode = info.selinux_mode(probe.enforcement);
        Self { info, selinux_mode }
    }

    pub(super) fn provider_rootless(&self) -> Option<bool> {
        self.info.local_rootless()
    }

    pub(super) fn agent_policy(&self) -> Option<CheckResult> {
        (self.selinux_mode == Some(SelinuxMode::Enforcing)).then(|| CheckResult {
            check: "SELinux agent forwarding",
            status: Outcome::Skip,
            detail: "policy access is unverified; if remote socket forwarding fails, check that SELinux allows the OpenSSH session domain (sshd_session_t on recent Fedora) to create and remove sockets in the container_file_t agent directory. See https://github.com/sshpod/sshpod#selinux-agent-forwarding".into(),
        })
    }

    /// The `runtime` object of `doctor --output json`. `null` is unknown or,
    /// for mappings, not reported.
    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "rootless": self.info.rootless,
            "uid_mappings": self.info.uid_mappings.listed(),
            "gid_mappings": self.info.gid_mappings.listed(),
            "selinux_enabled": self.info.selinux_enabled,
            "selinux_mode": self.selinux_mode,
        })
    }

    pub(super) fn checks(&self, runtime_ready: bool) -> [CheckResult; 4] {
        if !runtime_ready {
            return CHECKS.map(|check| CheckResult {
                check,
                status: Outcome::Skip,
                detail: "prerequisite unavailable".into(),
            });
        }
        let [rootless, uids, gids, selinux] = CHECKS;
        [
            self.rootless(rootless),
            self.subordinate(uids, IdKind::User),
            self.subordinate(gids, IdKind::Group),
            self.selinux(selinux),
        ]
    }

    fn rootless(&self, check: &'static str) -> CheckResult {
        let (status, detail) = match self.info.rootless {
            Some(true) => (Outcome::Pass, "rootless Podman"),
            Some(false) => (
                Outcome::Warn,
                "rootful Podman: containers run with the provider user's root authority; sshpod is designed for rootless Podman",
            ),
            None => (
                Outcome::Warn,
                "could not determine whether Podman is rootless; run podman info on the provider",
            ),
        };
        CheckResult {
            check,
            status,
            detail: detail.into(),
        }
    }

    fn subordinate(&self, check: &'static str, kind: IdKind) -> CheckResult {
        let (ids, mappings) = match kind {
            IdKind::User => ("UID", &self.info.uid_mappings),
            IdKind::Group => ("GID", &self.info.gid_mappings),
        };
        let unknown = || {
            Cow::Owned(format!(
                "could not determine the subordinate {ids} range; run podman info on the provider"
            ))
        };
        let (status, detail) = match (self.info.rootless, mappings.listed()) {
            (Some(false), _) => (
                Outcome::Skip,
                Cow::Borrowed("not applicable to rootful Podman"),
            ),
            (None, Some(_)) => (
                Outcome::Warn,
                Cow::Owned(format!(
                    "could not determine whether Podman is rootless, so the subordinate {ids} range cannot be graded; run podman info on the provider"
                )),
            ),
            (None | Some(true), None) => (Outcome::Warn, unknown()),
            (Some(true), Some(list)) => {
                // The caller's own ID is a single-ID entry; only a larger
                // range gives a container more than one ID.
                let mapped = list
                    .iter()
                    .map(|mapping| u64::from(mapping.size().get()))
                    .filter(|size| *size > 1)
                    .sum::<u64>();
                if mapped == 0 {
                    (
                        Outcome::Fail,
                        Cow::Owned(format!(
                            "no effective subordinate {ids} range; ask the provider administrator to add ranges for this user to /etc/subuid and /etc/subgid (or the identity service), install newuidmap and newgidmap, then run podman system migrate"
                        )),
                    )
                } else {
                    (
                        Outcome::Pass,
                        Cow::Owned(format!("{mapped} subordinate {ids}s mapped")),
                    )
                }
            }
        };
        CheckResult {
            check,
            status,
            detail,
        }
    }

    fn selinux(&self, check: &'static str) -> CheckResult {
        let (status, detail) = match (self.selinux_mode, self.info.selinux_enabled) {
            (Some(SelinuxMode::Enforcing), _) => (
                Outcome::Pass,
                "enforcing; the default workspace mount already relabels (relabel=shared), so devcontainer.json needs no SELinux options",
            ),
            (Some(SelinuxMode::Permissive), _) => (
                Outcome::Warn,
                "permissive; denials are only logged, so label problems surface once SELinux enforces",
            ),
            (Some(SelinuxMode::Disabled), _) | (None, Some(false)) => (Outcome::Pass, "disabled"),
            (None, Some(true)) => (
                Outcome::Warn,
                "enabled; enforcement mode unknown (remote Podman engine or unreadable /sys/fs/selinux/enforce)",
            ),
            (None, None) => (
                Outcome::Warn,
                "could not determine SELinux status; run podman info on the provider",
            ),
        };
        CheckResult {
            check,
            status,
            detail: detail.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Outcome, RuntimeFacts};

    const RANGE: &str = r#"[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}]"#;
    const SINGLETON: &str = r#"[{"container_id":0,"host_id":1000,"size":1}]"#;

    fn facts(info: &str, enforce: &str) -> RuntimeFacts {
        RuntimeFacts::parse(&format!(
            "connected\nsshpod-fact:begin\nsshpod-runtime:selinux-enforce={enforce}\nsshpod-runtime:info={info}\n"
        ))
    }

    fn statuses(facts: &RuntimeFacts) -> Vec<(&'static str, Outcome)> {
        facts
            .checks(true)
            .into_iter()
            .map(|row| (row.check, row.status))
            .collect()
    }

    #[test]
    fn grades_subordinate_ranges_per_id_kind() {
        let two_singletons = r#"[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":5000,"size":1}]"#;
        for (uids, gids, expected_uids, expected_gids) in [
            (RANGE, RANGE, Outcome::Pass, Outcome::Pass),
            (RANGE, SINGLETON, Outcome::Pass, Outcome::Fail),
            ("[]", RANGE, Outcome::Fail, Outcome::Pass),
            (two_singletons, RANGE, Outcome::Fail, Outcome::Pass),
            (
                r#"[{"container_id":0,"host_id":100000,"size":65536}]"#,
                RANGE,
                Outcome::Pass,
                Outcome::Pass,
            ),
            ("null", RANGE, Outcome::Warn, Outcome::Pass),
            (
                r#"[{"container_id":0,"host_id":1000,"size":0}]"#,
                RANGE,
                Outcome::Warn,
                Outcome::Pass,
            ),
        ] {
            let facts = facts(&format!("[true,false,false,{uids},{gids}]"), "unknown");
            assert_eq!(
                statuses(&facts),
                [
                    ("Rootless", Outcome::Pass),
                    ("Subordinate UIDs", expected_uids),
                    ("Subordinate GIDs", expected_gids),
                    ("SELinux", Outcome::Pass),
                ],
                "{uids} {gids}"
            );
        }
        let omitted = facts("[true,false,false]", "unknown");
        assert_eq!(
            statuses(&omitted).get(1..3),
            Some(
                [
                    ("Subordinate UIDs", Outcome::Warn),
                    ("Subordinate GIDs", Outcome::Warn)
                ]
                .as_slice()
            )
        );
        let unknown = facts(&format!("[true,false,false,{SINGLETON},null]"), "1");
        let details = unknown.checks(true).map(|row| row.detail);
        let [_, uids, gids, _] = &details;
        assert!(
            uids.starts_with("no effective subordinate UID range"),
            "{uids}"
        );
        assert!(uids.contains("/etc/subuid and /etc/subgid"), "{uids}");
        assert!(uids.contains("podman system migrate"), "{uids}");
        assert!(gids.starts_with("could not determine"), "{gids}");
        assert!(!gids.contains("no effective"), "{gids}");
    }

    #[test]
    fn an_unknown_rootless_mode_is_named_as_the_unknown() {
        let facts = facts(&format!("[\"yes\",false,false,{RANGE},null]"), "unknown");
        let [_, uids, gids, _] = facts.checks(true);
        assert_eq!(uids.status, Outcome::Warn);
        assert!(
            uids.detail
                .starts_with("could not determine whether Podman is rootless"),
            "{}",
            uids.detail
        );
        assert_eq!(gids.status, Outcome::Warn);
        assert!(
            gids.detail
                .starts_with("could not determine the subordinate GID range"),
            "{}",
            gids.detail
        );
    }

    #[test]
    fn rootful_warns_and_skips_subordinate_ranges() {
        let rootful = facts("[false,false,false,null,null]", "unknown");
        assert_eq!(
            statuses(&rootful),
            [
                ("Rootless", Outcome::Warn),
                ("Subordinate UIDs", Outcome::Skip),
                ("Subordinate GIDs", Outcome::Skip),
                ("SELinux", Outcome::Pass),
            ]
        );
        assert_eq!(
            rootful.json(),
            serde_json::json!({
                "rootless": false,
                "uid_mappings": null,
                "gid_mappings": null,
                "selinux_enabled": false,
                "selinux_mode": "disabled",
            })
        );
    }

    #[test]
    fn grades_selinux_modes() {
        for (info, enforce, status, mode) in [
            (
                "[true,true,false,null,null]",
                "1",
                Outcome::Pass,
                Some("enforcing"),
            ),
            (
                "[true,true,false,null,null]",
                "0",
                Outcome::Warn,
                Some("permissive"),
            ),
            (
                "[true,true,false,null,null]",
                "unknown",
                Outcome::Warn,
                None,
            ),
            ("[true,true,true,null,null]", "1", Outcome::Warn, None),
            (
                "[true,false,false,null,null]",
                "1",
                Outcome::Pass,
                Some("disabled"),
            ),
            ("[true,null,false,null,null]", "1", Outcome::Warn, None),
        ] {
            let facts = facts(info, enforce);
            let [.., selinux] = facts.checks(true);
            assert_eq!(selinux.status, status, "{info} {enforce}");
            assert_eq!(
                facts
                    .json()
                    .get("selinux_mode")
                    .and_then(serde_json::Value::as_str),
                mode,
                "{info} {enforce}"
            );
        }
    }

    #[test]
    fn unknown_facts_warn_and_an_unready_runtime_skips() {
        let unknown = RuntimeFacts::default();
        assert!(
            unknown
                .checks(true)
                .iter()
                .all(|row| row.status == Outcome::Warn)
        );
        assert!(
            unknown
                .checks(false)
                .iter()
                .all(|row| row.status == Outcome::Skip)
        );
        assert_eq!(
            unknown.json(),
            serde_json::json!({
                "rootless": null,
                "uid_mappings": null,
                "gid_mappings": null,
                "selinux_enabled": null,
                "selinux_mode": null,
            })
        );
    }

    #[test]
    fn json_reports_validated_mappings_and_keeps_empty_lists() {
        let facts = facts(&format!("[true,false,false,{RANGE},[]]"), "unknown");
        let json = facts.json();
        assert_eq!(
            json.get("uid_mappings"),
            Some(&serde_json::from_str::<serde_json::Value>(RANGE).unwrap_or_default())
        );
        assert_eq!(json.get("gid_mappings"), Some(&serde_json::json!([])));
    }
}
