//! Decode the runtime facts that the provider readiness probe projects from
//! its single `podman info` call. Engine output is untrusted: each position is
//! validated on its own, and anything malformed is unknown rather than an
//! error, because these facts only grade advisory checks.

use std::{fmt, num::NonZeroU32};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};

use crate::provider::facts::SelinuxMode;

/// A fixed-order JSON array. Podman rejects an unknown template field with
/// exit status 125, so the probe treats a failed projection as unknown facts
/// and checks readiness with a bare `info` instead.
pub(crate) const FORMAT: &str = "[{{json .Host.Security.Rootless}},{{json .Host.Security.SELinuxEnabled}},{{json .Host.ServiceIsRemote}},{{json .Host.IDMappings.UIDMap}},{{json .Host.IDMappings.GIDMap}}]";

/// One user-namespace mapping range as Podman reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct IdMapping {
    container_id: u32,
    host_id: u32,
    size: NonZeroU32,
}

impl IdMapping {
    pub(crate) const fn size(self) -> NonZeroU32 {
        self.size
    }

    /// Both ranges must stay inside the 32-bit ID space.
    fn fits(self) -> bool {
        self.container_id.checked_add(self.size.get()).is_some()
            && self.host_id.checked_add(self.size.get()).is_some()
    }
}

/// Podman reports each entry as an object; derived structs would also accept
/// a positional array, so only maps reach the derived field checks, which
/// reject duplicate fields.
impl<'de> Deserialize<'de> for IdMapping {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            container_id: u32,
            host_id: u32,
            size: NonZeroU32,
        }

        struct Entry;

        impl<'de> Visitor<'de> for Entry {
            type Value = IdMapping;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("an ID mapping object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<IdMapping, A::Error> {
                let Fields {
                    container_id,
                    host_id,
                    size,
                } = Fields::deserialize(MapAccessDeserializer::new(map))?;
                Ok(IdMapping {
                    container_id,
                    host_id,
                    size,
                })
            }
        }

        deserializer.deserialize_map(Entry)
    }
}

/// The engine's effective ID mappings for one ID kind.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum Mappings {
    /// Missing or malformed.
    #[default]
    Unknown,
    /// Reported as `null`, as rootful engines do.
    Absent,
    /// Reported as a list, possibly empty.
    Listed(Vec<IdMapping>),
}

impl Mappings {
    pub(crate) fn listed(&self) -> Option<&[IdMapping]> {
        match self {
            Self::Listed(list) => Some(list),
            Self::Unknown | Self::Absent => None,
        }
    }
}

/// Runtime facts from the projection. `None` means unknown.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RuntimeInfo {
    pub(crate) rootless: Option<bool>,
    pub(crate) selinux_enabled: Option<bool>,
    service_is_remote: Option<bool>,
    pub(crate) uid_mappings: Mappings,
    pub(crate) gid_mappings: Mappings,
}

impl RuntimeInfo {
    /// Decode one projected line. A payload that is not a JSON array of at
    /// most five positions leaves every fact unknown.
    pub(crate) fn decode(payload: &str) -> Self {
        serde_json::from_str(payload).unwrap_or_default()
    }

    pub(crate) const fn local_rootless(&self) -> Option<bool> {
        match self.service_is_remote {
            Some(false) => self.rootless,
            _ => None,
        }
    }

    /// Disabled comes from the engine. Otherwise the provider's enforcement file speaks for the engine only when the engine
    /// is local to the provider; a remote engine's mode is unknown.
    pub(crate) fn selinux_mode(&self, enforcement: Option<SelinuxMode>) -> Option<SelinuxMode> {
        if !self.selinux_enabled? {
            return Some(SelinuxMode::Disabled);
        }
        match self.service_is_remote {
            Some(false) => enforcement.filter(|mode| *mode != SelinuxMode::Disabled),
            Some(true) | None => None,
        }
    }
}

/// One position that is kept when it has the expected shape and is otherwise
/// unknown without invalidating its siblings.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
    Valid(T),
    Invalid(IgnoredAny),
}

impl<T> Lenient<T> {
    fn valid(field: Option<Self>) -> Option<T> {
        match field? {
            Self::Valid(value) => Some(value),
            Self::Invalid(_) => None,
        }
    }
}

fn mappings(field: Option<Lenient<Option<Vec<IdMapping>>>>) -> Mappings {
    match Lenient::valid(field) {
        Some(None) => Mappings::Absent,
        Some(Some(list)) if list.iter().copied().all(IdMapping::fits) => Mappings::Listed(list),
        None | Some(Some(_)) => Mappings::Unknown,
    }
}

impl<'de> Deserialize<'de> for RuntimeInfo {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(Projection)
    }
}

struct Projection;

impl<'de> Visitor<'de> for Projection {
    type Value = RuntimeInfo;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("the projected podman info array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<RuntimeInfo, A::Error> {
        let rootless = Lenient::valid(seq.next_element()?);
        let selinux_enabled = Lenient::valid(seq.next_element()?);
        let service_is_remote = Lenient::valid(seq.next_element()?);
        let uid_mappings = mappings(seq.next_element()?);
        let gid_mappings = mappings(seq.next_element()?);
        if seq.next_element::<IgnoredAny>()?.is_some() {
            return Err(de::Error::invalid_length(6, &self));
        }
        Ok(RuntimeInfo {
            rootless,
            selinux_enabled,
            service_is_remote,
            uid_mappings,
            gid_mappings,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::{IdMapping, Mappings, RuntimeInfo, SelinuxMode};

    const ROOTLESS: &str = r#"[true,false,false,[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}],[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}]]"#;

    fn mapping(container_id: u32, host_id: u32, size: u32) -> Option<IdMapping> {
        Some(IdMapping {
            container_id,
            host_id,
            size: NonZeroU32::new(size)?,
        })
    }

    fn listed(entries: &[(u32, u32, u32)]) -> Option<Mappings> {
        entries
            .iter()
            .map(|&(container, host, size)| mapping(container, host, size))
            .collect::<Option<Vec<_>>>()
            .map(Mappings::Listed)
    }

    #[test]
    fn decodes_a_rootless_projection() {
        let info = RuntimeInfo::decode(ROOTLESS);
        let expected = listed(&[(0, 1000, 1), (1, 100_000, 65536)]);
        assert_eq!(info.rootless, Some(true));
        assert_eq!(info.selinux_enabled, Some(false));
        assert_eq!(info.service_is_remote, Some(false));
        assert_eq!(Some(&info.uid_mappings), expected.as_ref());
        assert_eq!(Some(&info.gid_mappings), expected.as_ref());
    }

    #[test]
    fn keeps_null_and_empty_mappings_distinct() {
        let info = RuntimeInfo::decode("[false,true,false,null,[]]");
        assert_eq!(info.rootless, Some(false));
        assert_eq!(info.uid_mappings, Mappings::Absent);
        assert_eq!(info.gid_mappings, Mappings::Listed(Vec::new()));
        // Omitted positions are unknown, never null or empty.
        let short = RuntimeInfo::decode("[true,false,false]");
        assert_eq!(short.rootless, Some(true));
        assert_eq!(short.uid_mappings, Mappings::Unknown);
        assert_eq!(short.gid_mappings, Mappings::Unknown);
    }

    #[test]
    fn a_malformed_mapping_is_unknown_without_hiding_its_siblings() {
        let valid = r#"[{"container_id":0,"host_id":1000,"size":1},{"container_id":1,"host_id":100000,"size":65536}]"#;
        for malformed in [
            r#"[{"container_id":0,"host_id":1000,"size":0}]"#,
            r#"[{"container_id":0,"host_id":4294967295,"size":2}]"#,
            r#"[{"container_id":4294967295,"host_id":1,"size":2}]"#,
            r#"[{"container_id":0,"host_id":1000,"size":1.5}]"#,
            r#"[{"container_id":-1,"host_id":1000,"size":1}]"#,
            r#"[{"container_id":0,"host_id":4294967296,"size":1}]"#,
            r#"[{"container_id":0,"host_id":"1000","size":1}]"#,
            r#"[{"container_id":0,"container_id":0,"host_id":1000,"size":1}]"#,
            r#"[{"container_id":0,"host_id":1000}]"#,
            "[[0,1000,1]]",
            r#""none""#,
            "{}",
        ] {
            let info = RuntimeInfo::decode(&format!("[true,false,false,{malformed},{valid}]"));
            assert_eq!(info.uid_mappings, Mappings::Unknown, "{malformed}");
            assert_eq!(info.rootless, Some(true), "{malformed}");
            assert!(info.gid_mappings.listed().is_some(), "{malformed}");
        }
    }

    #[test]
    fn malformed_flags_and_payloads_are_unknown() {
        let info = RuntimeInfo::decode(r#"["true",1,null,null,null]"#);
        assert_eq!(info.rootless, None);
        assert_eq!(info.selinux_enabled, None);
        assert_eq!(info.service_is_remote, None);
        assert_eq!(info.uid_mappings, Mappings::Absent);
        for payload in [
            "",
            "unknown",
            "{}",
            "[true,false,false,null,null,null]",
            "[true,false,false,null,null",
            r#"{"rootless":true}"#,
        ] {
            assert_eq!(
                RuntimeInfo::decode(payload),
                RuntimeInfo::default(),
                "{payload}"
            );
        }
    }

    #[test]
    fn selinux_mode_trusts_the_enforcement_file_only_for_a_local_engine() {
        let local = RuntimeInfo::decode("[true,true,false,null,null]");
        assert_eq!(
            local.selinux_mode(Some(SelinuxMode::Enforcing)),
            Some(SelinuxMode::Enforcing)
        );
        assert_eq!(
            local.selinux_mode(Some(SelinuxMode::Permissive)),
            Some(SelinuxMode::Permissive)
        );
        assert_eq!(local.selinux_mode(None), None);
        let remote = RuntimeInfo::decode("[true,true,true,null,null]");
        assert_eq!(remote.selinux_mode(Some(SelinuxMode::Enforcing)), None);
        let unknown_location = RuntimeInfo::decode("[true,true,null,null,null]");
        assert_eq!(
            unknown_location.selinux_mode(Some(SelinuxMode::Enforcing)),
            None
        );
        for payload in ["[true,false,true,null,null]", "[true,false,null,null,null]"] {
            assert_eq!(
                RuntimeInfo::decode(payload).selinux_mode(Some(SelinuxMode::Enforcing)),
                Some(SelinuxMode::Disabled),
                "{payload}"
            );
        }
        assert_eq!(RuntimeInfo::default().selinux_mode(None), None);
    }
}
