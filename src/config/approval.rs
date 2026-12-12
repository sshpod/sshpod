//! User-controlled grants. Repository configuration never supplies these.

use std::{collections::BTreeSet, error::Error, fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::devcontainer::capability::{GrantableCapability, forbidden_capability};

pub(crate) type AllowList = BTreeSet<AllowSetting>;

// Declaration order matches canonical identifier order for stable diagnostics.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum AllowSetting {
    ApparmorUnconfined,
    CapAdd(GrantableCapability),
    HostNetwork,
    RawRunArgs,
    SeccompUnconfined,
    SelinuxLabelDisable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AllowEntryError {
    Unknown(String),
    Forbidden(&'static str),
}

impl fmt::Display for AllowEntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(entry) => write!(
                f,
                "unknown allow entry {entry:?}; expected host-network, raw-run-args, selinux-label-disable, seccomp-unconfined, apparmor-unconfined, cap-add:<CAPABILITY>."
            ),
            Self::Forbidden(setting) => write!(
                f,
                "runtime setting {setting:?} is always rejected; approval cannot enable it."
            ),
        }
    }
}

impl Error for AllowEntryError {}

impl FromStr for AllowSetting {
    type Err = AllowEntryError;

    fn from_str(entry: &str) -> Result<Self, Self::Err> {
        if entry.len() <= 64 && entry.is_ascii() {
            match entry {
                "host-network" => return Ok(Self::HostNetwork),
                "selinux-label-disable" => return Ok(Self::SelinuxLabelDisable),
                "seccomp-unconfined" => return Ok(Self::SeccompUnconfined),
                "apparmor-unconfined" => return Ok(Self::ApparmorUnconfined),
                "raw-run-args" => return Ok(Self::RawRunArgs),
                "privileged" => return Err(AllowEntryError::Forbidden("privileged")),
                _ => {}
            }
            if let Some(name) = entry.strip_prefix("cap-add:") {
                if let Some(setting) = forbidden_capability(name) {
                    return Err(AllowEntryError::Forbidden(setting));
                }
                if let Some(capability) = GrantableCapability::parse(name) {
                    return Ok(Self::CapAdd(capability));
                }
            }
        }
        let mut text = crate::devcontainer::redact_runtime_element(entry);
        if text.len() > 64 {
            let mut end = 64;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("...");
        }
        Err(AllowEntryError::Unknown(text))
    }
}

impl fmt::Display for AllowSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::HostNetwork => "host-network",
            Self::RawRunArgs => "raw-run-args",
            Self::SelinuxLabelDisable => "selinux-label-disable",
            Self::SeccompUnconfined => "seccomp-unconfined",
            Self::ApparmorUnconfined => "apparmor-unconfined",
            Self::CapAdd(capability) => return write!(f, "cap-add:{capability}"),
        })
    }
}

impl Serialize for AllowSetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for AllowSetting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

pub(crate) fn parse_allow(entries: &[String]) -> Result<AllowList, AllowEntryError> {
    entries.iter().map(|entry| entry.parse()).collect()
}

pub(super) fn deserialize_allow<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<AllowList, D::Error> {
    struct AllowEntries;

    impl<'de> de::Visitor<'de> for AllowEntries {
        type Value = AllowList;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a sequence of runtime approval identifiers")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut entries = AllowList::new();
            while let Some(entry) = sequence.next_element()? {
                entries.insert(entry);
            }
            Ok(entries)
        }

        fn visit_str<E: de::Error>(self, _value: &str) -> Result<Self::Value, E> {
            // Invalid list shapes must not echo an environment expression.
            Err(E::invalid_type(de::Unexpected::Other("a scalar"), &self))
        }
    }

    deserializer.deserialize_any(AllowEntries)
}

#[cfg(test)]
mod tests;
