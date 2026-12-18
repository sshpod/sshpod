//! Read and update only explicitly marked blocks in a separate OpenSSH file.

mod filesystem;
mod include;

use std::{
    collections::HashSet,
    env,
    ops::Range,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

const MAX_BYTES: usize = 1024 * 1024;
const START: &str = "# sshpod Start";
const END: &str = "# sshpod End";

pub(super) struct RepairOptions<'a> {
    pub(super) user: Option<&'a str>,
    forward_agent: bool,
    mode: &'static str,
}

impl<'a> RepairOptions<'a> {
    pub(super) fn from_entry(entry: &'a str) -> Option<Self> {
        let proxy = entry
            .lines()
            .find_map(|line| line.strip_prefix("  ProxyCommand "))?;
        let mode = if proxy.ends_with(" --sshpod-agent") {
            " --sshpod-agent"
        } else if proxy.ends_with(" --stdio") {
            ""
        } else {
            return None;
        };
        let user = entry.lines().find_map(|line| line.strip_prefix("  User "));
        if user.is_some_and(|user| crate::provider::validate_name(user, "SSH user").is_err()) {
            return None;
        }
        let forward_agent = entry.lines().any(|line| line == "  ForwardAgent yes");
        Some(Self {
            user,
            forward_agent,
            mode,
        })
    }

    pub(super) fn command(&self, workspace: &str, provider: &str) -> String {
        let mut command = format!(
            "sshpod ssh-config {workspace} --provider {provider}{}",
            self.mode
        );
        if let Some(user) = self.user {
            command.push_str(" --user ");
            command.push_str(user);
        }
        if self.forward_agent {
            command.push_str(" --forward-agent");
        }
        command.push_str(" --authorize-agent --check");
        command
    }
}

pub(super) struct Destination {
    path: PathBuf,
    home: Option<PathBuf>,
}

impl Destination {
    pub(super) fn resolve(file: Option<&Path>, configured: Option<&str>) -> Result<Self> {
        let home = env::var("HOME")
            .ok()
            .filter(|home| Path::new(home).is_absolute() && !home.chars().any(char::is_control))
            .map(PathBuf::from);
        let raw = file
            .or_else(|| configured.map(Path::new))
            .unwrap_or_else(|| Path::new("~/.ssh/sshpod"));
        let raw = raw
            .to_str()
            .context("managed SSH config path must be UTF-8")?;
        ensure!(
            !raw.chars().any(char::is_control)
                && !raw.ends_with('/')
                && !raw.ends_with("/.")
                && Path::new(raw).file_name().is_some(),
            "managed SSH config path must name a file without control characters or a trailing slash"
        );
        let path = if let Some(relative) = raw.strip_prefix("~/") {
            let home = home.as_ref().context(
                "set HOME to an absolute path without control characters to resolve a ~/ SSH config path",
            )?;
            // Strip extra separators so ~//file still resolves inside HOME.
            home.join(relative.trim_start_matches('/'))
        } else {
            std::path::absolute(raw)
                .context("resolve managed SSH config path from the current directory")?
        };
        ensure!(
            path.to_str()
                .is_some_and(|path| !path.chars().any(char::is_control)),
            "resolved managed SSH config path must be UTF-8 without control characters"
        );
        Ok(Self { path, home })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn entry(&self, alias: &str) -> Result<Option<String>> {
        let Some(original) = filesystem::read_managed(&self.path)? else {
            return Ok(None);
        };
        Ok(find_block(&original, alias)?.map(|block| original[block].to_owned()))
    }

    /// A missing file or block is a no-op on removal.
    pub(super) fn update(&self, alias: &str, entry: Option<&[u8]>) -> Result<bool> {
        filesystem::update(
            &self.path,
            self.home.as_deref(),
            entry.is_some(),
            |original| edit(original, alias, entry),
        )
        .with_context(|| format!("update managed SSH config {}", self.path.display()))
    }

    pub(super) fn hint(&self, alias: &str) {
        if let Some(home) = &self.home {
            include::hint(home, &self.path, alias);
        }
    }
}

fn edit(original: &str, alias: &str, entry: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
    let block = find_block(original, alias)?;
    let appending = block.is_none();
    let (before, after) = match block {
        Some(range) => original
            .get(..range.start)
            .zip(original.get(range.end..))
            .context("invalid managed SSH config block boundaries")?,
        None if entry.is_none() => return Ok(None),
        None => (original, ""),
    };
    let mut updated = Vec::with_capacity(original.len() + entry.map_or(0, <[u8]>::len));
    updated.extend_from_slice(before.as_bytes());
    if let Some(entry) = entry {
        if !before.is_empty() && !before.ends_with('\n') {
            updated.push(b'\n');
        }
        // An appended block gets a blank separator. Replacement keeps the
        // existing spacing on either side of the markers.
        if !before.is_empty()
            && !before.ends_with("\n\n")
            && !before.ends_with("\r\n\r\n")
            && appending
        {
            updated.push(b'\n');
        }
        updated.extend_from_slice(format!("{START} {alias}\n").as_bytes());
        updated.extend_from_slice(entry);
        updated.extend_from_slice(format!("{END} {alias}\n").as_bytes());
    }
    updated.extend_from_slice(after.as_bytes());
    ensure!(
        updated.len() <= MAX_BYTES,
        "managed SSH config would exceed 1 MiB"
    );
    Ok(Some(updated))
}

fn find_block(original: &str, alias: &str) -> Result<Option<Range<usize>>> {
    let mut seen = HashSet::new();
    let mut open = None;
    let mut found = None;
    let mut offset = 0;
    for (index, raw) in original.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += raw.len();
        let line = raw
            .strip_suffix('\n')
            .map_or(raw, |line| line.strip_suffix('\r').unwrap_or(line));
        let Some((marker, name)) = marker(line) else {
            continue;
        };
        let line_number = index + 1;
        let problem = match (marker, name) {
            (_, None) => "invalid marker syntax",
            (START, Some(_)) if open.is_some() => "nested Start marker",
            (START, Some(name)) if !seen.insert(name) => "duplicate Start marker",
            (START, Some(name)) => {
                open = Some((name, start, line_number));
                continue;
            }
            (_, Some(name)) => match open.take() {
                Some((opened, start, _)) if name == opened => {
                    if name == alias {
                        found = Some(start..offset);
                    }
                    continue;
                }
                Some(_) => "End marker does not match its Start marker",
                None => "stray End marker",
            },
        };
        bail!("{problem} on line {line_number}; repair the sshpod Start/End markers and retry");
    }
    if let Some((_, _, line_number)) = open {
        bail!(
            "unclosed Start marker on line {line_number}; restore its matching sshpod End marker and retry"
        );
    }
    Ok(found)
}

fn marker(line: &str) -> Option<(&'static str, Option<&str>)> {
    [START, END].into_iter().find_map(|prefix| {
        let suffix = line.strip_prefix(prefix)?;
        if !suffix.is_empty() && !suffix.starts_with(char::is_whitespace) {
            return None;
        }
        let name = suffix.strip_prefix(' ').filter(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        });
        Some((prefix, name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_or_removes_only_the_exact_marked_range() -> Result<()> {
        let original = "# preface\r\n# sshpod Start a\r\nold\r\n# sshpod End a\r\n\n# sshpod Start ab\nother\n# sshpod End ab\n\n";
        let replaced = edit(original, "a", Some(b"new\n"))?.context("missing change")?;
        assert_eq!(
            replaced,
            b"# preface\r\n# sshpod Start a\nnew\n# sshpod End a\n\n# sshpod Start ab\nother\n# sshpod End ab\n\n"
        );
        let removed = edit(original, "a", None)?.context("missing change")?;
        assert_eq!(
            removed,
            b"# preface\r\n\n# sshpod Start ab\nother\n# sshpod End ab\n\n"
        );
        assert!(edit(original, "b", None)?.is_none());
        Ok(())
    }

    #[test]
    fn appends_after_content_without_a_final_newline() -> Result<()> {
        assert_eq!(
            edit("# keep", "a", Some(b"new\n"))?.context("missing change")?,
            b"# keep\n\n# sshpod Start a\nnew\n# sshpod End a\n"
        );
        Ok(())
    }
}
