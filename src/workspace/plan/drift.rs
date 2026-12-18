//! Redacted descriptions of the canonical v1 creation inputs. These records
//! only explain an already detected mismatch and never authorize reuse.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{CreationPlan, hex_digest};
use crate::{
    config::Store,
    diagnostics::bounded_quote,
    podman::CREATION_DETAILS_LIMIT,
    progress::{self, Level},
};

mod mounts;

const MAX_REPORTED_CHANGES: usize = 12;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
/// The longest JSON whose encoded record still fits the container label.
const PLAINTEXT_LIMIT: usize = (CREATION_DETAILS_LIMIT - "v1:".len()) / 4 * 3 - NONCE_LEN - TAG_LEN;
type Inputs = BTreeMap<String, Item>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    literal: Option<String>,
}

impl CreationPlan<'_> {
    pub(super) fn creation_details(&self, store: &Store, fingerprint: &str) -> Option<String> {
        if let Ok(record) = self.record(store, fingerprint) {
            return Some(record);
        }
        progress::emit(
            Level::Warn,
            format_args!("Could not record configuration drift details for the new container"),
        );
        None
    }

    fn record(&self, store: &Store, fingerprint: &str) -> Result<String> {
        let key = store
            .creation_key(true)?
            .context("missing creation details key")?;
        encrypt(&key, fingerprint, &bounded(self.drift_inputs()?)?)
    }

    pub(in crate::workspace) fn drift_changes(
        &self,
        store: &Store,
        fingerprint: &str,
        record: &str,
    ) -> Option<Vec<String>> {
        let key = store.creation_key(false).ok()??;
        let before = decrypt(&key, fingerprint, record).ok()?;
        let after = self.drift_inputs().ok()?;
        let positions: Vec<_> = self
            .runtime
            .raw_run_args()
            .iter()
            .map(crate::devcontainer::RawRunArg::index)
            .collect();
        Some(diff(&before, &after, &positions))
    }

    /// The configured text of a string mount, before substitution. `None`
    /// for the default workspace mount and for object mounts, whose fields
    /// cannot hold a separator.
    fn mount_template(&self, index: usize) -> Option<&str> {
        let workspace = &self.project.config().workspace;
        let Some(listed) = index.checked_sub(1) else {
            return workspace.mount.as_deref();
        };
        match workspace.mounts.get(listed)? {
            crate::devcontainer::Mount::String(template) => Some(template),
            crate::devcontainer::Mount::Object { .. } => None,
        }
    }

    fn describe_mount(&self, index: usize, resolved: &str) -> Option<mounts::Described> {
        self.mount_template(index)
            .is_none_or(|template| mounts::keeps_fields(template, resolved))
            .then(|| mounts::Described::parse(resolved))
            .flatten()
    }

    pub(super) fn private_mount_setting(&self) -> Option<String> {
        self.mounts
            .iter()
            .enumerate()
            .find(|(index, resolved)| {
                self.mount_template(*index)
                    .and_then(|template| template.split_once("${"))
                    .is_some_and(|(_, suffix)| suffix.contains('}'))
                    && self
                        .describe_mount(*index, resolved)
                        .is_none_or(|mount| mount.withholds_options())
            })
            .map(|(index, _)| mounts::Position::resolved(index).to_string())
    }

    fn drift_inputs(&self) -> Result<Inputs> {
        let fields: BTreeMap<String, Value> = serde_json::from_slice(&self.fingerprint_bytes()?)?;
        let mut record = Recorder::default();
        for (field, value) in fields {
            match field.as_str() {
                "image" => record.image(&value)?,
                "environment" => record.named("containerEnv", &value)?,
                "mounts" => record.indexed(&value, |index, mount| {
                    let path = mounts::Position::resolved(index).to_string();
                    let described = mount
                        .as_str()
                        .and_then(|resolved| self.describe_mount(index, resolved))
                        .and_then(|mount| mount.record());
                    (path, described)
                })?,
                "raw_run_args" => record.indexed(&value, |index, _| {
                    let literal = self
                        .runtime
                        .raw_run_args()
                        .get(index)
                        .and_then(|arg| arg.drift_value());
                    (format!("runArgs[{index}]"), literal.map(str::to_owned))
                })?,
                "create_hooks" => record.indexed(&value, |index, _| {
                    let stages = [
                        "onCreateCommand",
                        "updateContentCommand",
                        "postCreateCommand",
                    ];
                    (
                        stages.get(index).map_or_else(
                            || format!("createHooks[{index}]"),
                            |stage| (*stage).to_owned(),
                        ),
                        None,
                    )
                })?,
                _ => record.add(
                    match field.as_str() {
                        "folder" => "workspaceFolder",
                        "user" => "containerUser",
                        "keep_id" => "userNamespace",
                        "mapped_namespace" => "userNamespace.mapping",
                        "user_mapping" => "updateRemoteUserUID",
                        "security_options" => "securityOpt",
                        "cap_add" => "capAdd",
                        "network_mode" => "networkMode",
                        "override_command" => "overrideCommand",
                        "published_ports" => "appPort",
                        field => field,
                    }
                    .to_owned(),
                    &value,
                    None,
                )?,
            }
        }
        Ok(record.inputs)
    }
}

#[derive(Default)]
struct Recorder {
    inputs: Inputs,
}

impl Recorder {
    fn add(&mut self, name: String, value: &Value, literal: Option<String>) -> Result<()> {
        // Field digests let us compare changes without persisting raw
        // values, even within the encrypted record. Only a literal that is
        // safe to print is kept beside its digest.
        let digest = hex_digest("", &Sha256::digest(serde_json::to_vec(value)?))?;
        self.inputs.insert(name, Item { digest, literal });
        Ok(())
    }

    fn named(&mut self, prefix: &str, value: &Value) -> Result<()> {
        let map = value.as_object().context("creation detail is not a map")?;
        for (key, entry) in map {
            let name = if key.len() <= 128
                && !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                format!("{prefix}.{key}")
            } else {
                // Escape full keys for comparison as well as display. A
                // clipped name could collide with another entry.
                format!("{prefix}[{}]", serde_json::to_string(key)?)
            };
            self.add(name, entry, None)?;
        }
        Ok(())
    }

    fn indexed(
        &mut self,
        value: &Value,
        describe: impl Fn(usize, &Value) -> (String, Option<String>),
    ) -> Result<()> {
        for (index, entry) in value
            .as_array()
            .context("creation detail is not a list")?
            .iter()
            .enumerate()
        {
            if !entry.is_null() {
                let (name, literal) = describe(index, entry);
                self.add(name, entry, literal)?;
            }
        }
        Ok(())
    }

    fn image(&mut self, value: &Value) -> Result<()> {
        let Some(build) = value.get("Dockerfile").and_then(Value::as_object) else {
            return self.add("image".into(), value, None);
        };
        for (field, entry) in build {
            let name = match field.as_str() {
                "file" => "build.dockerfile",
                "checksum" => "build.dockerfile contents",
                "cache_from" => "build.cacheFrom",
                "args" => {
                    self.named("build.args", entry)?;
                    continue;
                }
                "context" => "build.context",
                "target" => "build.target",
                "options" => "build.options",
                _ => field,
            };
            self.add(name.into(), entry, None)?;
        }
        Ok(())
    }
}

// The label crosses a process-argument and provider trust boundary. Keep
// even the setting names private and authenticate the record against the
// container's existing fingerprint.
fn encrypt(key: &[u8; 32], fingerprint: &str, inputs: &Inputs) -> Result<String> {
    let mut nonce = [0; NONCE_LEN];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let json = serde_json::to_vec(inputs)?;
    let encrypted = XChaCha20Poly1305::new(key.into())
        .encrypt(
            &nonce.into(),
            Payload {
                msg: &json,
                aad: fingerprint.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("cannot encrypt creation details"))?;
    let mut bytes = nonce.to_vec();
    bytes.extend(encrypted);
    let record = format!("v1:{}", URL_SAFE_NO_PAD.encode(bytes));
    ensure!(
        record.len() <= CREATION_DETAILS_LIMIT,
        "creation details are too large"
    );
    Ok(record)
}

fn decrypt(key: &[u8; 32], fingerprint: &str, record: &str) -> Result<Inputs> {
    ensure!(
        record.len() <= CREATION_DETAILS_LIMIT,
        "creation details are too large"
    );
    let encoded = record
        .strip_prefix("v1:")
        .context("invalid creation details record version")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| anyhow::anyhow!("invalid creation details encoding"))?;
    let (nonce, encrypted) = bytes
        .split_at_checked(NONCE_LEN)
        .context("missing creation details nonce")?;
    let nonce =
        XNonce::try_from(nonce).map_err(|_| anyhow::anyhow!("invalid creation details nonce"))?;
    let json = XChaCha20Poly1305::new(key.into())
        .decrypt(
            &nonce,
            Payload {
                msg: encrypted,
                aad: fingerprint.as_bytes(),
            },
        )
        .map_err(|_| anyhow::anyhow!("cannot authenticate creation details"))?;
    serde_json::from_slice(&json).map_err(|_| anyhow::anyhow!("invalid creation details record"))
}

/// Mount descriptions are the bulky part of a record. Without them a change
/// is still explained by position and digest, as for a 0.8.2 record, which
/// is better than no record at all.
fn bounded(mut inputs: Inputs) -> Result<Inputs> {
    if serde_json::to_vec(&inputs)?.len() > PLAINTEXT_LIMIT {
        for (name, item) in &mut inputs {
            if mounts::Position::named(name).is_some() {
                item.literal = None;
            }
        }
    }
    Ok(inputs)
}

/// `run_args` gives, for each recorded raw option of the current
/// configuration, its position in the `runArgs` array. The record numbers
/// only the options it holds, so a current option is shown by its position in
/// the file and a removed one by its number in the record.
fn diff(before: &Inputs, after: &Inputs, run_args: &[usize]) -> Vec<String> {
    let names: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut changes: Vec<(Cow<'_, str>, String)> = Vec::new();
    for name in names {
        // Mounts are matched by target below, not by their position.
        if mounts::Position::named(name).is_some() {
            continue;
        }
        let detail = match (before.get(name), after.get(name)) {
            (None, Some(_)) => "added".to_owned(),
            (Some(_), None) => "removed".to_owned(),
            (Some(old), Some(new)) if old.digest != new.digest => {
                old.literal.as_ref().zip(new.literal.as_ref()).map_or_else(
                    || "changed".to_owned(),
                    |(from, to)| format!("{from} -> {to}"),
                )
            }
            _ => continue,
        };
        changes.push(match natural_order(name) {
            ("runArgs", Some(recorded)) if after.contains_key(name.as_str()) => (
                run_args.get(recorded).map_or_else(
                    || Cow::Borrowed(name.as_str()),
                    |position| Cow::Owned(format!("runArgs[{position}]")),
                ),
                detail,
            ),
            ("runArgs", Some(recorded)) => (
                Cow::Borrowed("runArgs"),
                format!("removed (option {recorded} of this container's record)"),
            ),
            _ => (Cow::Borrowed(name.as_str()), detail),
        });
    }
    // Stable, so the lines of one setting keep their own order.
    changes.sort_by(|left, right| natural_order(&left.0).cmp(&natural_order(&right.0)));
    // Keep mount changes visible even when many other settings changed.
    let mounts = mounts::changes(&mount_entries(before), &mount_entries(after));
    let hidden = (mounts.len() + changes.len()).saturating_sub(MAX_REPORTED_CHANGES);
    let mut lines: Vec<_> = mounts
        .iter()
        .map(|(name, detail)| (*name, detail))
        .chain(changes.iter().map(|(name, detail)| (name.as_ref(), detail)))
        .take(MAX_REPORTED_CHANGES)
        .map(|(name, detail)| change_line(name, detail))
        .collect();
    if hidden > 0 {
        let plural = if hidden == 1 { "" } else { "s" };
        lines.push(format!("  and {hidden} more change{plural}"));
    }
    lines
}

fn mount_entries(inputs: &Inputs) -> Vec<mounts::Entry<'_>> {
    let mut entries: Vec<_> = inputs
        .iter()
        .filter_map(|(name, item)| {
            Some(mounts::Entry {
                position: mounts::Position::named(name)?,
                digest: &item.digest,
                described: item
                    .literal
                    .as_deref()
                    .and_then(mounts::Described::recorded),
            })
        })
        .collect();
    entries.sort_unstable_by_key(|entry| entry.position);
    entries
}

/// Order `runArgs[2]` before `runArgs[10]`: an index compares as a number.
fn natural_order(name: &str) -> (&str, Option<usize>) {
    name.strip_suffix(']')
        .and_then(|name| name.rsplit_once('['))
        .and_then(|(setting, index)| Some((setting, Some(index.parse().ok()?))))
        .unwrap_or((name, None))
}

fn change_line(name: &str, detail: &str) -> String {
    let name = if name.len() > 160
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        bounded_quote(name).into()
    } else {
        Cow::Borrowed(name)
    };
    format!("  {name}: {detail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypts_setting_names_and_binds_details_to_the_fingerprint() -> Result<()> {
        let key = [42; 32];
        let inputs = Inputs::from([(
            "containerEnv.FIXTURE_TOKEN".into(),
            Item {
                digest: "fixture-digest".into(),
                literal: None,
            },
        )]);
        let first = encrypt(&key, "v1:first", &inputs)?;
        let second = encrypt(&key, "v1:first", &inputs)?;

        assert_ne!(first, second);
        assert!(!first.contains("FIXTURE_TOKEN"));
        assert!(!first.contains("fixture-digest"));
        assert_eq!(
            diff(&inputs, &decrypt(&key, "v1:first", &first)?, &[]),
            Vec::<String>::new()
        );
        assert!(decrypt(&key, "v1:second", &first).is_err());
        assert!(decrypt(&[43; 32], "v1:first", &first).is_err());
        assert!(decrypt(&key, "v1:first", "v1:AAAA").is_err());
        Ok(())
    }

    #[test]
    fn unusual_setting_names_cannot_emit_terminal_controls() {
        let line = change_line("containerEnv.FIXTURE\u{1b}\u{202e}", "changed");
        assert!(line.contains("changed"));
        assert!(!line.contains(['\u{1b}', '\u{202e}']));
    }

    fn item(value: &str, literal: Option<&str>) -> Item {
        Item {
            digest: value.into(),
            literal: literal.map(str::to_owned),
        }
    }

    /// The first mount is the workspace mount, as in the fingerprint.
    fn mount_inputs<S: Serialize>(mounts: &[S], described: bool) -> Inputs {
        let mut recorder = Recorder::default();
        let _ = recorder.indexed(&serde_json::json!(mounts), |index, mount| {
            let name = mounts::Position::resolved(index).to_string();
            let literal = mount
                .as_str()
                .filter(|_| described)
                .and_then(mounts::Described::parse)
                .and_then(|mount| mount.record());
            (name, literal)
        });
        recorder.inputs
    }

    fn numbered(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| format!("type=volume,source=data-{index},target=/data/{index}"))
            .collect()
    }

    #[test]
    fn indexed_settings_sort_by_number() {
        let before: Inputs = (0..12)
            .map(|index| (format!("runArgs[{index}]"), item("old", None)))
            .collect();
        let after: Inputs = (0..12)
            .map(|index| (format!("runArgs[{index}]"), item("new", None)))
            .collect();
        let lines = diff(&before, &after, &[]);
        let expected: Vec<_> = (0..12)
            .map(|index| format!("  runArgs[{index}]: changed"))
            .collect();
        assert_eq!(lines, expected);
    }

    #[test]
    fn run_args_are_shown_by_their_position_in_the_file() {
        // The record numbers only the options it holds: `--init` and a
        // label come first in the file and are not among them.
        let before: Inputs = [
            ("runArgs[0]".to_owned(), item("a", Some("--pids-limit=1"))),
            ("runArgs[1]".to_owned(), item("b", None)),
        ]
        .into();
        let after: Inputs = [("runArgs[0]".to_owned(), item("c", Some("--pids-limit=2")))].into();
        assert_eq!(
            diff(&before, &after, &[2]),
            [
                "  runArgs: removed (option 1 of this container's record)",
                "  runArgs[2]: --pids-limit=1 -> --pids-limit=2",
            ]
        );
        let added: Inputs = [
            ("runArgs[0]".to_owned(), item("a", Some("--pids-limit=1"))),
            ("runArgs[1]".to_owned(), item("b", None)),
            ("runArgs[2]".to_owned(), item("d", None)),
        ]
        .into();
        assert_eq!(diff(&before, &added, &[2, 3, 7]), ["  runArgs[7]: added"]);
    }

    #[test]
    fn one_inserted_mount_cannot_hide_other_changes() {
        let workspace = "type=bind,source=/src,target=/workspace".to_owned();
        let mut old = vec![workspace.clone()];
        old.extend(numbered(14));
        let mut new = vec![
            workspace,
            "type=volume,source=probe,target=/workspaces/probe".to_owned(),
        ];
        new.extend(numbered(14));
        // Records from 0.8.2 hold digests only; newer ones describe mounts.
        for described in [false, true] {
            let mut before = mount_inputs(&old, described);
            let mut after = mount_inputs(&new, true);
            before.insert("containerEnv.FIXTURE".into(), item("old", None));
            after.insert("containerEnv.FIXTURE".into(), item("new", None));
            before.insert("runArgs[0]".into(), item("old", Some("--pids-limit=4096")));
            after.insert("runArgs[0]".into(), item("new", Some("--pids-limit=4097")));
            assert_eq!(
                diff(&before, &after, &[]),
                [
                    "  mounts: + volume probe -> /workspaces/probe",
                    "  containerEnv.FIXTURE: changed",
                    "  runArgs[0]: --pids-limit=4096 -> --pids-limit=4097",
                ],
                "described: {described}"
            );
        }
    }

    #[test]
    fn truncates_after_grouping() {
        let before: Inputs = (0..20)
            .map(|index| {
                (
                    format!("containerEnv.FIXTURE_{index:02}"),
                    item("old", None),
                )
            })
            .collect();
        let mut after = mount_inputs(
            &[
                "type=bind,source=/src,target=/workspace",
                "type=tmpfs,target=/scratch",
            ],
            true,
        );
        after.extend(before.keys().map(|name| (name.clone(), item("new", None))));
        let mut before = before;
        before.extend(mount_inputs(
            &["type=bind,source=/src,target=/workspace"],
            true,
        ));
        let lines = diff(&before, &after, &[]);
        assert_eq!(lines.len(), MAX_REPORTED_CHANGES + 1);
        assert_eq!(
            lines.first().map(String::as_str),
            Some("  mounts: + tmpfs -> /scratch")
        );
        assert_eq!(
            lines.get(1).map(String::as_str),
            Some("  containerEnv.FIXTURE_00: changed")
        );
        assert_eq!(
            lines.get(11).map(String::as_str),
            Some("  containerEnv.FIXTURE_10: changed")
        );
        assert_eq!(
            lines.last().map(String::as_str),
            Some("  and 9 more changes")
        );
        // One line over the limit is one more change, not "1 more changes".
        let over: Vec<_> = before.keys().take(MAX_REPORTED_CHANGES + 1).collect();
        let (mut old, mut new) = (Inputs::new(), Inputs::new());
        for name in over {
            old.insert(name.clone(), item("old", None));
            new.insert(name.clone(), item("new", None));
        }
        assert_eq!(
            diff(&old, &new, &[]).last().map(String::as_str),
            Some("  and 1 more change")
        );
    }

    #[test]
    fn oversized_records_drop_mount_descriptions_first() -> Result<()> {
        let mounts: Vec<String> = (0..40)
            .map(|index| {
                format!(
                    "type=bind,source=/{}/{index},target=/data/{index}",
                    "long".repeat(60)
                )
            })
            .collect();
        let full = mount_inputs(&mounts, true);
        assert!(serde_json::to_vec(&full)?.len() > PLAINTEXT_LIMIT);
        let kept = bounded(mount_inputs(&mounts, true))?;
        assert_eq!(kept.len(), full.len());
        assert!(kept.values().all(|item| item.literal.is_none()));
        let record = encrypt(&[42; 32], "v1:first", &kept)?;
        assert!(record.len() <= CREATION_DETAILS_LIMIT);
        // Digests still match the current configuration.
        assert_eq!(
            diff(&decrypt(&[42; 32], "v1:first", &record)?, &full, &[]),
            Vec::<String>::new()
        );

        let small = mount_inputs(&["type=bind,source=/src,target=/workspace"], true);
        assert!(bounded(small)?.values().all(|item| item.literal.is_some()));
        Ok(())
    }

    #[test]
    fn the_plaintext_limit_fills_the_label_exactly() -> Result<()> {
        let inputs = |padding: usize| -> Inputs {
            Inputs::from([("image".into(), item(&"x".repeat(padding), None))])
        };
        let overhead = serde_json::to_vec(&inputs(0))?.len();
        let record = encrypt(&[42; 32], "v1:first", &inputs(PLAINTEXT_LIMIT - overhead))?;
        assert!(record.len() <= CREATION_DETAILS_LIMIT);
        assert!(record.len() + 4 > CREATION_DETAILS_LIMIT);
        assert!(
            encrypt(
                &[42; 32],
                "v1:first",
                &inputs(PLAINTEXT_LIMIT - overhead + 3)
            )
            .is_err()
        );
        Ok(())
    }
}
