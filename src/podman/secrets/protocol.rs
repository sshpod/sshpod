//! Untrusted mount evidence and metadata never enter diagnostics.
use std::{collections::HashSet, path::Path};

use crate::file_manifest::{MAX_BYTES, MAX_FILES, absolute, basename, target};

use super::{Inventory, Observation, SecretRuntimeError as Error};

pub(super) const LIMIT: usize = 64 * 1024;

// Project only destinations, including engines that expose tmpfs in Mounts.
// The final null avoids a trailing comma even for an empty map.
pub(crate) const DESTINATIONS: &str = r#"[{{range $path, $_ := .HostConfig.Tmpfs}}{{json $path}},{{end}}{{range .Mounts}}{{if eq .Type "tmpfs"}}{{json .Destination}},{{end}}{{end}}null]"#;

pub(crate) fn destinations(value: &serde_json::Value) -> Option<Vec<String>> {
    let (end, values) = value.as_array()?.split_last()?;
    if !end.is_null() {
        return None;
    }
    let mut paths = Vec::with_capacity(values.len());
    for value in values {
        let path = value.as_str()?;
        if path.len() >= 4096
            || path.contains('\0')
            || !path.strip_prefix('/').is_some_and(|rest| {
                rest.is_empty()
                    || rest
                        .split('/')
                        .all(|part| !matches!(part, "" | "." | "..") && part.len() <= 255)
            })
        {
            return None;
        }
        paths.push(path.to_owned());
    }
    paths.sort_unstable();
    paths.dedup();
    Some(paths)
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || text.starts_with('+') || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

fn unescape(field: &str) -> Option<String> {
    let mut parts = field.split('\\');
    let mut result = parts.next()?.to_owned();
    for part in parts {
        let (code, rest) = part.split_at_checked(3)?;
        result.push(match code {
            "040" => ' ',
            "011" => '\t',
            "012" => '\n',
            "134" => '\\',
            _ => return None,
        });
        result.push_str(rest);
    }
    Some(result)
}

pub(super) struct Mount {
    pub(super) id: u64,
    pub(super) path: String,
    tmpfs: bool,
}

fn mount(line: &str) -> Option<Mount> {
    if line.chars().any(char::is_control) || line.contains("  ") {
        return None;
    }
    let (left, right) = line.split_once(" - ")?;
    let mut fields = left.split(' ');
    let id = number(fields.next()?).filter(|n| *n > 0)?;
    number(fields.next()?)?;
    let (major, minor) = fields.next()?.split_once(':')?;
    number(major)?;
    number(minor)?;
    let root = unescape(fields.next()?)?;
    let path = unescape(fields.next()?)?;
    if !root.starts_with('/')
        || !path.starts_with('/')
        || path
            .split('/')
            .skip(1)
            .any(|part| matches!(part, "." | "..") || (part.is_empty() && path != "/"))
        || fields.next()?.is_empty()
        || fields.any(str::is_empty)
    {
        return None;
    }
    let mut tail = right.split(' ');
    let kind = tail.next()?;
    if kind.is_empty()
        || tail.next()?.is_empty()
        || tail.next()?.is_empty()
        || tail.next().is_some()
    {
        return None;
    }
    Some(Mount {
        id,
        path,
        tmpfs: kind == "tmpfs" && root == "/",
    })
}

pub(super) fn verify(
    parent: &str,
    evidence: &str,
    recorded: &[String],
    dedicated: bool,
) -> Result<Mount, Error> {
    if evidence.len() > LIMIT || !evidence.ends_with('\n') {
        return Err(Error::Storage);
    }
    let mut ids = HashSet::new();
    let mut mounts = Vec::new();
    let mut covering = None;
    for line in evidence.split_terminator('\n') {
        let entry = mount(line).ok_or(Error::Storage)?;
        if !ids.insert(entry.id) {
            return Err(Error::Storage);
        }
        if Path::new(parent).starts_with(&entry.path)
            && covering
                .as_ref()
                .is_none_or(|m: &Mount| m.path.len() < entry.path.len())
        {
            if let Some(old) = covering.replace(entry) {
                mounts.push(old);
            }
        } else {
            mounts.push(entry);
        }
    }
    let selected = covering.ok_or(Error::Storage)?;
    // A different recorded tmpfs covering the reserved directory cannot
    // substitute for its own mount, even after the ownership check.
    if dedicated && selected.path != parent {
        return Err(Error::Storage);
    }
    if !absolute(&selected.path) || !selected.tmpfs || !recorded.contains(&selected.path) {
        return Err(Error::Storage);
    }
    for other in mounts {
        if other.path == selected.path
            || (dedicated && Path::new(&other.path).starts_with(parent))
            || Path::new(&other.path)
                .strip_prefix(&selected.path)
                .is_ok_and(|rest| rest.as_os_str().as_encoded_bytes().starts_with(b".sshpod-"))
        {
            return Err(Error::Storage);
        }
    }
    Ok(selected)
}

fn entries(fields: std::str::Split<'_, char>) -> Option<Vec<String>> {
    let mut remaining = MAX_BYTES;
    let mut entries = Vec::new();
    for pair in fields {
        let (name, size) = pair.split_once(':')?;
        if !basename(name) || entries.len() == MAX_FILES || entries.iter().any(|e| e == name) {
            return None;
        }
        remaining = remaining.checked_sub(usize::try_from(number(size)?).ok()?)?;
        entries.push(name.to_owned());
    }
    (!entries.is_empty()).then_some(entries)
}

pub(super) fn status(bytes: &[u8], recorded: &[String], now: i64) -> Option<Inventory> {
    if bytes.len() > LIMIT {
        return None;
    }
    let body = std::str::from_utf8(bytes)
        .ok()?
        .strip_prefix("secrets-v1\n")?
        .strip_suffix("end\n")?;
    let mut skipped = body.ends_with("skipped\n");
    let body = body.strip_suffix("skipped\n").unwrap_or(body);
    let incomplete = body.ends_with("incomplete\n");
    let body = body.strip_suffix("incomplete\n").unwrap_or(body);
    if !body.is_empty() && !body.ends_with('\n') {
        return None;
    }
    let mut observations = Vec::new();
    let mut seen = HashSet::new();
    let mut active = HashSet::new();
    for line in body.split_terminator('\n') {
        let mut fields = line.split(' ');
        let root = fields.next()?;
        let path = fields.next()?;
        let nonce = fields.next()?;
        let stamp = fields.next()?;
        let current = match fields.next()? {
            "current" => true,
            "inactive" => false,
            _ => return None,
        };
        if !recorded.iter().any(|r| r == root) || !fields.clone().any(|field| field.contains(':')) {
            return None;
        }
        let timestamp = number(stamp)
            .and_then(|s| i64::try_from(s).ok())
            .filter(|&s| s > 0 && jiff::Timestamp::from_second(s).is_ok());
        let (Some(published_at), Some(entries)) = (timestamp, entries(fields)) else {
            skipped = true;
            continue;
        };
        if !target(path)
            || path == root
            || !Path::new(path).starts_with(root)
            || nonce.len() != 32
            || !nonce.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
        {
            skipped = true;
            continue;
        }
        if !seen.insert((root, nonce)) || (current && !active.insert(path)) {
            return None;
        }
        observations.push(Observation {
            path: path.into(),
            entries,
            current,
            published_at,
            age_seconds: now.saturating_sub(published_at).max(0),
        });
    }
    Some(Inventory {
        observations,
        skipped,
        incomplete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BASE: &str = "1 0 0:3 / / rw - overlay overlay rw\n2 1 0:42 / /run/s rw,nosuid shared:3 - tmpfs tmpfs rw\n";

    #[test]
    fn mapped_files_require_an_exact_unshadowed_tmpfs() {
        let root = crate::file_manifest::MOUNT;
        let recorded = ["/run".into(), root.into()];
        let covering = BASE.replace("/run/s", "/run");
        assert!(verify(root, &covering, &recorded, false).is_ok());
        assert!(verify(root, &covering, &recorded, true).is_err());
        let exact = format!("{covering}3 2 0:4 / {root} rw - tmpfs tmpfs rw\n");
        assert!(verify(root, &exact, &recorded, true).is_ok());
        let nested = format!("{exact}4 3 0:5 / {root}/files rw - tmpfs tmpfs rw\n");
        assert!(verify(root, &nested, &recorded, true).is_err());
    }

    #[test]
    fn requires_unambiguous_managed_mount_and_decodes_mountinfo() -> anyhow::Result<()> {
        let verify = |parent: &str, evidence: &str, recorded: &[String]| {
            super::verify(parent, evidence, recorded, false)
        };
        let recorded = destinations(&json!(["/run/s", "/run/s", null])).ok_or(Error::Storage)?;
        assert_eq!(recorded, ["/run/s"]);
        for malformed in [
            json!(["/s"]),
            json!(["/a/../s", null]),
            json!([null, null]),
            json!({}),
        ] {
            assert!(destinations(&malformed).is_none());
        }
        assert_eq!(
            unescape(r"/a\040b\011c\012d\134e").as_deref(),
            Some("/a b\tc\nd\\e")
        );
        let extra = format!("{BASE}3 2 0:23 / /run/s/other\\040path rw - ext4 dev rw\n");
        assert_eq!(verify("/run/s/app", &extra, &recorded)?.id, 2);
        assert!(verify("/run/s", BASE, &[]).is_err());
        assert!(verify("/run/suffix", BASE, &recorded).is_err());
        for nested in [
            "/run/s",
            "/run/s/app",
            "/run/s/.sshpod-secret-v1-lock/nested",
            "/run/s/.sshpod-secret-v1.lock",
            "/bad\\123name",
            "/bad/../name",
        ] {
            let evidence = format!("{BASE}3 2 0:4 / {nested} rw - tmpfs tmpfs rw\n");
            assert!(
                verify("/run/s/app", &evidence, &recorded).is_err(),
                "{nested}"
            );
        }
        for bad in [
            "garbage\n",
            "2 0 0:4 / /else rw - tmpfs tmpfs rw\n",
            "3 2 0:4 / /path rw - ext4 dev rw",
        ] {
            assert!(verify("/run/s", &format!("{BASE}{bad}"), &recorded).is_err());
        }
        assert!(verify("/run/s", &BASE.replace("0:42 / ", "0:42 /bind "), &recorded).is_err());
        assert!(verify("/run/s", &BASE.repeat(LIMIT / BASE.len() + 1), &recorded).is_err());
        Ok(())
    }

    #[test]
    fn only_complete_bounded_metadata_is_displayable() -> anyhow::Result<()> {
        let mounts = ["/s".into()];
        let row = format!("/s /s/t {} 100 current f:12 .g:0\n", "a".repeat(32));
        let good = format!("secrets-v1\n{row}end\n");
        let parsed = status(good.as_bytes(), &mounts, 90).ok_or(Error::Protocol)?;
        let item = parsed.observations.first().ok_or(Error::Protocol)?;
        assert_eq!(item.entries, ["f", ".g"]);
        assert_eq!(item.age_seconds, 0);
        for invalid in [
            row.replace("100", "-1"),
            row.replace("100", "999999999999"),
            row.replace("/s/t", "/s/../t"),
            row.replace("/s/t", "/other/t"),
            row.replace("/s/t", &format!("/s/{}", "t".repeat(211))),
            row.replace("f:12", ".g:0"),
            row.replace("f:12", "f:1048577"),
            row.replace("f:12", "\x1b:1"),
        ] {
            let mixed = format!("secrets-v1\n{invalid}{row}end\n");
            let parsed = status(mixed.as_bytes(), &mounts, 101).ok_or(Error::Protocol)?;
            assert!(parsed.skipped && parsed.observations.len() == 1);
        }
        for bad in [
            good.replace("current", "pending"),
            good.replace("end\n", ""),
            format!("{good}extra\n"),
            good.replace(&row, &row.repeat(2)),
            good.replace("f:12", "foo:1\nbar:1"),
            good.replace("f:12", &"x".repeat(LIMIT)),
        ] {
            assert!(status(bad.as_bytes(), &mounts, 101).is_none());
        }
        assert!(status(b"\xff", &mounts, 101).is_none());
        assert!(
            status(b"secrets-v1\nend\n", &mounts, 101).is_some_and(|s| s.observations.is_empty())
        );
        Ok(())
    }
}
