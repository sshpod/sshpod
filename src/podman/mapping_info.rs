use crate::provider::Executor;
use anyhow::{Context, Result};

pub(crate) struct MappingFacts {
    pub(crate) rootless: bool,
    pub(crate) supports_mapping: bool,
}

pub(crate) fn mapping_facts(executor: &Executor) -> Result<MappingFacts> {
    let bytes = executor
        .run_bytes(
            &executor.provider().podman(),
            &[
                "info".into(),
                "--format".into(),
                "[{{json .Host.Security.Rootless}},{{json .Version.Version}}]".into(),
            ],
        )
        .context("read user mapping facts from podman info")?;
    let (rootless, version): (bool, String) = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid user mapping facts in podman info"))?;
    let triple = version_triple(&version).context("invalid version in podman info")?;
    Ok(MappingFacts {
        rootless,
        supports_mapping: triple >= (4, 3, 0),
    })
}

pub(crate) fn version_triple(text: &str) -> Option<(u32, u32, u32)> {
    let release = if let Some((release, suffix)) = text.split_once(['-', '+']) {
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-' | b'~'))
        {
            return None;
        }
        release
    } else {
        text
    };
    let mut parts = release.split('.');
    let mut number = || {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let triple = (number()?, number()?, number()?);
    parts.next().is_none().then_some(triple)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_distribution_and_development_versions() {
        for (value, expected) in [
            ("4.2.9", Some((4, 2, 9))),
            ("5.6.0-dev", Some((5, 6, 0))),
            ("4.3.1+ds1", Some((4, 3, 1))),
            ("missing", None),
            ("4.3", None),
            ("4.x.0", None),
            ("4.3.0-", None),
        ] {
            assert_eq!(version_triple(value), expected);
        }
    }
}
