//! Mount changes for the drift explanation, matched by container target.
//!
//! A position says little about a mount: inserting one entry moves every
//! later one. The target is unique within a container, so it identifies the
//! mount across edits.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::diagnostics::bounded_quote;

const WORKSPACE_MOUNT: &str = "workspaceMount";
const REDACTED: &str = "<redacted>";
const MOUNT_TYPES: [&str; 8] = [
    "artifact", "bind", "devpts", "glob", "image", "ramfs", "tmpfs", "volume",
];

/// The mount options Podman defines, lowercase. A field with any other name
/// is withheld whole: an unquoted comma inside a value splits off the rest
/// of that value as a field of its own, and Podman has not validated the
/// mount when the explanation is printed.
const OPTION_NAMES: [&str; 55] = [
    "bind",
    "bind-nonrecursive",
    "bind-propagation",
    "bind-recursive",
    "chown",
    "consistency",
    "copy",
    "dev",
    "digest",
    "exec",
    "gid",
    "glob",
    "idmap",
    "max",
    "mode",
    "name",
    "newinstance",
    "no-dereference",
    "noatime",
    "nocopy",
    "nodev",
    "noexec",
    "nosuid",
    "noswap",
    "notmpcopyup",
    "o",
    "private",
    "ptmxmode",
    "rbind",
    "readonly",
    "readwrite",
    "relabel",
    "ro",
    "rprivate",
    "rshared",
    "rslave",
    "runbindable",
    "rw",
    "shared",
    "slave",
    "subpath",
    "suid",
    "title",
    "tmpcopyup",
    "tmpfs-mode",
    "tmpfs-size",
    "u",
    "uid",
    "unbindable",
    "volume-driver",
    "volume-label",
    "volume-nocopy",
    "volume-opt",
    "volume-subpath",
    "z",
];

/// Whether an option value is one of the fixed words or numbers its key
/// takes. Anything else is withheld, as is every value of a key not listed
/// here: a driver option can carry credentials, Podman ignores some values
/// altogether, and the explanation runs before Podman validates any of them.
fn value_is_shown(name: &str, value: &str) -> bool {
    const SWITCH: &[&str] = &["true", "false", "1", "0"];
    let words = match name {
        "bind-nonrecursive" | "chown" | "no-dereference" | "notmpcopyup" | "readonly" | "ro"
        | "rw" | "tmpcopyup" | "u" | "volume-nocopy" => SWITCH,
        "bind-propagation" => &[
            "shared",
            "slave",
            "private",
            "unbindable",
            "rshared",
            "rslave",
            "rprivate",
            "runbindable",
        ],
        "bind-recursive" => &[
            "enabled", "disabled", "writable", "readonly", "true", "false",
        ],
        "consistency" => &["cached", "delegated", "consistent", "default"],
        "relabel" => &["shared", "private"],
        "tmpfs-mode" => {
            return (3..=4).contains(&value.len())
                && value.bytes().all(|digit| (b'0'..=b'7').contains(&digit));
        }
        "tmpfs-size" => {
            let digits = value.trim_end_matches(|unit: char| "bkmgtBKMGT%".contains(unit));
            return (1..=16).contains(&digits.len())
                && value.len() - digits.len() <= 1
                && digits.bytes().all(|digit| digit.is_ascii_digit());
        }
        _ => return false,
    };
    words.iter().any(|word| value.eq_ignore_ascii_case(word))
}

/// Whether substitution left the fields of a string mount where the
/// configuration put them. A variable is expanded before the mount is split,
/// so a value holding a comma, or one standing where a field name belongs,
/// could turn private text into a source or a target. Such a mount is not
/// described: it is compared by digest and reported by position.
pub(super) fn keeps_fields(template: &str, resolved: &str) -> bool {
    // The template with each expression reduced to a marker no value holds.
    let mut skeleton = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        skeleton.push_str(&rest[..start]);
        skeleton.push('\0');
        rest = rest[start..]
            .find('}')
            .map_or("", |end| &rest[start + end + 1..]);
    }
    skeleton.push_str(rest);
    let separators = |text: &str| text.bytes().filter(|byte| *byte == b',').count();
    separators(&skeleton) == separators(resolved)
        && skeleton.split(',').all(|field| {
            let name = field.split_once('=').map_or(field, |(name, _)| name);
            !name.contains('\0')
        })
}

/// What a mount is, without option values that may be private. Volume names,
/// targets and types are not secret. A bind source is a path on the provider
/// that `podman inspect` and the project's own configuration already show,
/// and it is the detail that tells two bind mounts apart, so it is kept too.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Described {
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(rename = "s", default, skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(rename = "d")]
    target: String,
    #[serde(rename = "o", default, skip_serializing_if = "Vec::is_empty")]
    options: Vec<String>,
}

impl Described {
    /// Read the fields of a resolved `--mount` value. `None` when the value
    /// is ambiguous (quoted CSV, a repeated or missing field): such a mount
    /// is still compared by digest, and reported by position.
    pub(super) fn parse(mount: &str) -> Option<Self> {
        if mount.contains('"') || mount.chars().any(char::is_control) {
            return None;
        }
        let (mut kind, mut source, mut target) = (None, None, None);
        let mut options = Vec::new();
        for field in mount.split(',') {
            let (key, value) = field
                .split_once('=')
                .map_or((field, None), |(key, value)| (key, Some(value)));
            let name = key.trim().to_ascii_lowercase();
            let slot = match name.as_str() {
                "type" => &mut kind,
                "source" | "src" => &mut source,
                "target" | "dst" | "dest" | "destination" => &mut target,
                _ => {
                    if !field.is_empty() {
                        options.push(option(key, &name, value));
                    }
                    continue;
                }
            };
            if slot.is_some() {
                return None;
            }
            // Podman keeps the value as written, spaces included.
            *slot = Some(value?.to_owned());
        }
        options.sort_unstable();
        options.dedup();
        // A type Podman does not have is no description of the mount either.
        if kind
            .as_deref()
            .is_some_and(|kind| !MOUNT_TYPES.contains(&kind))
        {
            return None;
        }
        Some(Self {
            kind,
            source,
            target: target.filter(|target| !target.is_empty())?,
            options,
        })
    }

    pub(super) fn withholds_options(&self) -> bool {
        self.options.iter().any(|option| option.ends_with(REDACTED))
    }

    pub(super) fn record(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    pub(super) fn recorded(literal: &str) -> Option<Self> {
        serde_json::from_str(literal).ok()
    }

    /// Spellings of one container path compare equal, as after Podman
    /// cleans the destination: repeated and trailing slashes, `.` and `..`.
    fn key(&self) -> PathBuf {
        let mut cleaned = PathBuf::new();
        for component in Path::new(&self.target).components() {
            match component {
                // Above the root is the root. Podman refuses a relative
                // destination, so one is not cleaned further.
                Component::ParentDir => {
                    cleaned.pop();
                }
                other => cleaned.push(other),
            }
        }
        cleaned
    }

    fn options(&self) -> Cow<'_, str> {
        if self.options.is_empty() {
            return "none".into();
        }
        self.options
            .iter()
            .map(|option| shown(option))
            .collect::<Vec<_>>()
            .join(",")
            .into()
    }

    fn changes(&self, now: &Self) -> String {
        let mut changes = Vec::new();
        if self.kind != now.kind {
            changes.push(format!(
                "type {} -> {}",
                optional(self.kind.as_deref()),
                optional(now.kind.as_deref())
            ));
        }
        if self.source != now.source {
            changes.push(format!(
                "source {} -> {}",
                optional(self.source.as_deref()),
                optional(now.source.as_deref())
            ));
        }
        if self.target != now.target {
            changes.push(format!(
                "target {} -> {}",
                shown(&self.target),
                shown(&now.target)
            ));
        }
        if self.options != now.options {
            changes.push(format!("options {} -> {}", self.options(), now.options()));
        }
        if changes.is_empty() {
            // The digests differ, so something outside the printed fields does.
            return "changed in spelling or in an option value sshpod does not print".into();
        }
        changes.join("; ")
    }
}

impl std::fmt::Display for Described {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.kind.as_deref().map_or("mount".into(), shown))?;
        if let Some(source) = &self.source {
            write!(f, " {}", shown(source))?;
        }
        write!(f, " -> {}", shown(&self.target))?;
        if !self.options.is_empty() {
            write!(f, " ({})", self.options())?;
        }
        Ok(())
    }
}

fn option(key: &str, name: &str, value: Option<&str>) -> String {
    if !OPTION_NAMES.contains(&name) {
        return REDACTED.into();
    }
    let key = key.trim();
    match value {
        None => key.to_owned(),
        Some(value) if value_is_shown(name, value) => format!("{key}={value}"),
        Some(_) => format!("{key}={REDACTED}"),
    }
}

fn optional(value: Option<&str>) -> Cow<'_, str> {
    value.map_or("none".into(), shown)
}

/// Configuration text is printed as written only when it cannot alter the
/// terminal or the line's own punctuation.
fn shown(value: &str) -> Cow<'_, str> {
    if !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"')
    {
        Cow::Borrowed(value)
    } else {
        bounded_quote(value).into()
    }
}

/// Where the configuration declares a mount.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Position {
    Workspace,
    Listed(usize),
}

impl Position {
    /// The first resolved mount is always the workspace mount.
    pub(super) fn resolved(index: usize) -> Self {
        index.checked_sub(1).map_or(Self::Workspace, Self::Listed)
    }

    /// The position a recorded setting name refers to, if it names a mount.
    pub(super) fn named(name: &str) -> Option<Self> {
        if name == WORKSPACE_MOUNT {
            return Some(Self::Workspace);
        }
        let index = name.strip_prefix("mounts[")?.strip_suffix(']')?;
        index.parse().ok().map(Self::Listed)
    }
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Workspace => f.write_str(WORKSPACE_MOUNT),
            Self::Listed(index) => write!(f, "mounts[{index}]"),
        }
    }
}

/// One mount of the recorded or the current configuration.
pub(super) struct Entry<'a> {
    pub(super) position: Position,
    pub(super) digest: &'a str,
    /// Absent in records written by sshpod 0.8.2 and for ambiguous values.
    pub(super) described: Option<Described>,
}

impl Entry<'_> {
    fn label(&self) -> String {
        self.described.as_ref().map_or_else(
            || format!("{} (not described: its fields are quoted, repeated, unknown or supplied by a variable)", self.position),
            ToString::to_string,
        )
    }
}

/// The described mounts of one side that share a target.
type Side<'a, 'b> = Vec<(&'a Entry<'b>, &'a Described)>;

/// Lines for the mounts that differ, each mount once. Entries are in
/// configuration order.
pub(super) fn changes(before: &[Entry<'_>], after: &[Entry<'_>]) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    let (old_workspace, old) = split_workspace(before);
    let (new_workspace, new) = split_workspace(after);
    // The workspace mount has a role of its own, so it pairs with itself.
    if let Some((old, new)) = old_workspace.zip(new_workspace)
        && old.digest != new.digest
    {
        let detail = match (&old.described, &new.described) {
            (Some(old), Some(new)) => old.changes(new),
            (None, Some(new)) => format!("changed; now {new} (its earlier value was not recorded)"),
            _ => "changed".into(),
        };
        lines.push((WORKSPACE_MOUNT, detail));
    }
    let (old, new, reordered) = unmatched(&old, &new);
    if reordered {
        lines.push(("mounts", "order changed".into()));
    }
    let mut targets: BTreeMap<PathBuf, (Side<'_, '_>, Side<'_, '_>)> = BTreeMap::new();
    let mut undescribed_old = Vec::new();
    let mut added = Vec::new();
    for entry in old {
        match &entry.described {
            Some(described) => {
                let sides = targets.entry(described.key()).or_default();
                sides.0.push((entry, described));
            }
            None => undescribed_old.push(entry),
        }
    }
    for entry in new {
        match &entry.described {
            Some(described) => {
                let sides = targets.entry(described.key()).or_default();
                sides.1.push((entry, described));
            }
            None => added.push(entry),
        }
    }
    for (old, new) in targets.into_values() {
        if let ([(_, before)], [(_, now)]) = (old.as_slice(), new.as_slice()) {
            lines.push((
                "mounts",
                format!("{}: {}", shown(&now.target), before.changes(now)),
            ));
            continue;
        }
        // A repeated target cannot be paired, so each side is listed.
        lines.extend(old.iter().map(|(_, old)| ("mounts", format!("- {old}"))));
        added.extend(new.into_iter().map(|(entry, _)| entry));
    }
    added.sort_unstable_by_key(|entry| entry.position);
    for new in added {
        // A 0.8.2 record holds positions and digests only. A different
        // mount at the same position is then the closest match there is.
        let replaced = undescribed_old
            .iter()
            .position(|old| old.position == new.position);
        if let Some(replaced) = replaced {
            undescribed_old.remove(replaced);
            // The record cannot show whether the earlier mount at this
            // position had the same target, so the line claims no more than
            // what the position holds now.
            let now = new
                .described
                .as_ref()
                .map_or_else(String::new, |described| format!("; now {described}"));
            lines.push((
                "mounts",
                format!(
                    "{} changed{now} (its earlier value was not recorded)",
                    new.position
                ),
            ));
        } else {
            lines.push(("mounts", format!("+ {}", new.label())));
        }
    }
    lines.extend(undescribed_old.into_iter().map(|old| {
        (
            "mounts",
            format!(
                "- earlier {} (not described in this container's record)",
                old.position
            ),
        )
    }));
    lines
}

fn split_workspace<'a, 'b>(
    entries: &'a [Entry<'b>],
) -> (Option<&'a Entry<'b>>, Vec<&'a Entry<'b>>) {
    (
        entries
            .iter()
            .find(|entry| entry.position == Position::Workspace),
        entries
            .iter()
            .filter(|entry| entry.position != Position::Workspace)
            .collect(),
    )
}

/// Cancel identical mounts wherever they moved. Returns what is left on
/// each side and whether the mounts are the same ones in another order.
fn unmatched<'a, 'b>(
    old: &[&'a Entry<'b>],
    new: &[&'a Entry<'b>],
) -> (Vec<&'a Entry<'b>>, Vec<&'a Entry<'b>>, bool) {
    let mut left: Vec<Option<&Entry<'_>>> = old.iter().copied().map(Some).collect();
    let mut matched = Vec::with_capacity(old.len());
    let mut remaining = Vec::new();
    for entry in new {
        if let Some(twin) = left
            .iter()
            .position(|old| old.is_some_and(|old| old.digest == entry.digest))
            && let Some(slot) = left.get_mut(twin)
        {
            *slot = None;
            matched.push(twin);
        } else {
            remaining.push(*entry);
        }
    }
    let left: Vec<_> = left.into_iter().flatten().collect();
    let reordered = left.is_empty() && remaining.is_empty() && !matched.is_sorted();
    (left, remaining, reordered)
}

#[cfg(test)]
mod tests;
