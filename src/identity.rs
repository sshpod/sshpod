//! Standalone workspace identity, independent of provider and image transport.
use std::fmt;

use serde::Serialize;

pub(crate) mod accounts;
pub(crate) use accounts::{Ids, Selector};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Origin {
    RemoteUser,
    ImageMetadata,
    ContainerUser,
    ImageUser,
    Default,
}

impl Origin {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::RemoteUser => "remoteUser",
            Self::ImageMetadata => "imageMetadata",
            Self::ContainerUser => "containerUser",
            Self::ImageUser => "imageUser",
            Self::Default => "default",
        }
    }

    fn parse(key: &str) -> Option<Self> {
        [
            Self::RemoteUser,
            Self::ImageMetadata,
            Self::ContainerUser,
            Self::ImageUser,
            Self::Default,
        ]
        .into_iter()
        .find(|source| source.key() == key)
    }
}

pub(crate) fn session_selector<'a>(
    remote: Option<&'a str>,
    metadata: Option<&'a str>,
    process: Option<&'a str>,
    image: Option<&'a str>,
) -> (Origin, &'a str) {
    [
        (Origin::RemoteUser, remote),
        (Origin::ImageMetadata, metadata.filter(|s| !s.is_empty())),
        (Origin::ContainerUser, process),
        (Origin::ImageUser, image.filter(|s| !s.is_empty())),
    ]
    .into_iter()
    .find_map(|(source, value)| Some((source, value?)))
    .unwrap_or((Origin::Default, "0:0"))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Automatic {
    pub(crate) session: Ids,
    pub(crate) process: Ids,
    pub(crate) origin: Origin,
    pub(crate) selector: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub(crate) enum Mapping {
    Auto(Automatic),
    Explicit,
    Disabled,
    Root,
    Rootful,
}

impl Mapping {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Auto(auto) => format!("automatic {} -> {}", auto.selector, auto.session),
            Self::Explicit => "explicit --userns from runArgs".into(),
            Self::Disabled => "disabled by updateRemoteUserUID".into(),
            Self::Root => "not needed for root session user".into(),
            Self::Rootful => "not needed on rootful provider".into(),
        }
    }

    pub(crate) fn mismatch(&self, observed: &str) -> Option<bool> {
        if observed == "unknown" {
            return None;
        }
        let keep_id = observed == "keep-id" || observed.starts_with("keep-id:");
        match self {
            Self::Auto(_) if observed == "keep-id" => None, // Mode only; IDs not observed.
            Self::Auto(auto) => Some(
                observed != format!("keep-id:uid={},gid={}", auto.session.uid, auto.session.gid),
            ),
            Self::Explicit => Some(!keep_id),
            Self::Root | Self::Rootful | Self::Disabled => Some(keep_id),
        }
    }
    pub(crate) fn skip(explicit: bool, update: Option<bool>) -> Option<Self> {
        if explicit {
            Some(Self::Explicit)
        } else if update == Some(false) {
            Some(Self::Disabled)
        } else {
            None
        }
    }

    pub(crate) fn automatic(&self) -> Option<&Automatic> {
        if let Self::Auto(auto) = self {
            Some(auto)
        } else {
            None
        }
    }

    pub(crate) fn recorded(value: &str, fingerprint: &str) -> Option<Self> {
        if value.len() > 512 || fingerprint.is_empty() || value.chars().any(char::is_control) {
            return None;
        }
        let state = value
            .strip_prefix("v1:")?
            .strip_prefix(fingerprint)?
            .strip_prefix(':')?;
        Some(match state {
            "explicit" => Self::Explicit,
            "disabled" => Self::Disabled,
            "root" => Self::Root,
            "rootful" => Self::Rootful,
            _ => {
                let mut fields = state.strip_prefix("auto:")?.splitn(5, ':');
                let mut ids = || {
                    Some(Ids {
                        uid: accounts::decimal(fields.next()?.as_bytes())?,
                        gid: accounts::decimal(fields.next()?.as_bytes())?,
                    })
                };
                let session = ids()?;
                let process = ids()?;
                let (source, selector) = fields.next()?.split_once('=')?;
                let parsed = Selector::parse(selector).ok()?;
                let origin = Origin::parse(source)?;
                if session.uid == 0
                    || parsed.literal_root()
                    || parsed.contradicts(session)
                    || origin == Origin::Default
                    || (matches!(origin, Origin::ContainerUser | Origin::ImageUser)
                        && session != process)
                {
                    return None;
                }
                Self::Auto(Automatic {
                    session,
                    process,
                    origin,
                    selector: selector.to_owned(),
                })
            }
        })
    }
}

impl fmt::Display for Mapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto(a) => write!(
                f,
                "auto:{}:{}:{}={}",
                a.session,
                a.process,
                a.origin.key(),
                a.selector
            ),
            Self::Explicit => f.write_str("explicit"),
            Self::Disabled => f.write_str("disabled"),
            Self::Root => f.write_str("root"),
            Self::Rootful => f.write_str("rootful"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precedence_and_opt_out() {
        let mut users = [
            Some("project"),
            Some("metadata"),
            Some("container"),
            Some("image"),
        ];
        for expected in [
            Origin::RemoteUser,
            Origin::ImageMetadata,
            Origin::ContainerUser,
            Origin::ImageUser,
            Origin::Default,
        ] {
            let [remote, metadata, process, image] = users;
            assert_eq!(
                session_selector(remote, metadata, process, image).0,
                expected
            );
            if let Some(first) = users.iter_mut().find(|s| s.is_some()) {
                *first = None;
            }
        }
        for update in [Some(true), None, Some(false)] {
            assert_eq!(Mapping::skip(true, update), Some(Mapping::Explicit));
            assert_eq!(
                Mapping::skip(false, update),
                (update == Some(false)).then_some(Mapping::Disabled)
            );
        }
    }

    #[test]
    fn mismatch_distinguishes_unobserved_ids_from_changed_ids() {
        let auto = Mapping::Auto(Automatic {
            session: Ids { uid: 12, gid: 34 },
            process: Ids { uid: 0, gid: 0 },
            origin: Origin::RemoteUser,
            selector: "dev".into(),
        });
        for (observed, expected) in [
            ("unknown", None),
            ("keep-id", None),
            ("keep-id:uid=12,gid=34", Some(false)),
            ("keep-id:uid=12,gid=35", Some(true)),
            ("host", Some(true)),
        ] {
            assert_eq!(auto.mismatch(observed), expected, "{observed}");
        }
        for mapping in [
            Mapping::Explicit,
            Mapping::Disabled,
            Mapping::Root,
            Mapping::Rootful,
        ] {
            let explicit = mapping == Mapping::Explicit;
            assert_eq!(mapping.mismatch("unknown"), None, "{mapping}");
            assert_eq!(mapping.mismatch("host"), Some(explicit), "{mapping}");
            for keep_id in ["keep-id", "keep-id:uid=12,gid=34"] {
                assert_eq!(mapping.mismatch(keep_id), Some(!explicit), "{mapping}");
            }
        }
    }

    #[test]
    fn record_authentication_and_framing() -> anyhow::Result<()> {
        let state = "auto:1001:1002:0:0:remoteUser=dev:staff";
        let value = format!("v1:v1:abc:{state}");
        let record = Mapping::recorded(&value, "v1:abc")
            .ok_or_else(|| anyhow::anyhow!("valid record rejected"))?;
        assert_eq!(record.to_string(), state);
        assert_eq!(
            record.automatic().map(|a| a.selector.as_str()),
            Some("dev:staff")
        );
        assert_eq!(Mapping::recorded(&value, "v1:ab"), None);
        for origin in ["containerUser", "imageUser"] {
            assert!(
                Mapping::recorded(&format!("v1:v1:abc:auto:1:2:1:2:{origin}=dev"), "v1:abc")
                    .is_some()
            );
        }
        for consistent in ["1", "1:2", "1:staff", "dev:2"] {
            let value = format!("v1:v1:abc:auto:1:2:3:4:remoteUser={consistent}");
            assert!(
                Mapping::recorded(&value, "v1:abc").is_some(),
                "{consistent}"
            );
        }
        for (len, expected) in [(512, Some(Mapping::Root)), (513, None)] {
            let fingerprint = "x".repeat(len - "v1::root".len());
            assert_eq!(
                Mapping::recorded(&format!("v1:{fingerprint}:root"), &fingerprint),
                expected
            );
        }
        for bad in [
            "root\n",
            "auto:1:2:3:4:containerUser=dev",
            "auto:1:2:3:4:imageUser=dev",
            "auto:1:2:3:4:unknown=a",
            "auto:1:2:3:4:default=a",
            "auto:1:2:00:4:remoteUser=a",
            "auto:0:2:3:4:remoteUser=a",
            "auto:1:2:3:4:remoteUser=a:b:c",
            "auto:1:2:3:4:remoteUser=1:3",
            "auto:1:2:3:4:remoteUser=5",
            "auto:1:2:3:4:remoteUser=5:2",
            "auto:1:2:3:4:remoteUser=dev:3",
        ] {
            assert_eq!(
                Mapping::recorded(&format!("v1:v1:abc:{bad}"), "v1:abc"),
                None
            );
        }
        Ok(())
    }
}
