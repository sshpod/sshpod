//! Redacted descriptions of the canonical v1 creation inputs. These records
//! only explain an already detected mismatch and never authorize reuse.

use std::{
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

const MAX_REPORTED_CHANGES: usize = 12;
const NONCE_LEN: usize = 24;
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
        encrypt(&key, fingerprint, &self.drift_inputs()?)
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
        Some(diff(&before, &after))
    }

    fn drift_inputs(&self) -> Result<Inputs> {
        let fields: BTreeMap<String, Value> = serde_json::from_slice(&self.fingerprint_bytes()?)?;
        let mut record = Recorder::default();
        for (field, value) in fields {
            match field.as_str() {
                "image" => record.image(&value)?,
                "environment" => record.named("containerEnv", &value)?,
                "mounts" => record.indexed(&value, |index| {
                    let path = index.checked_sub(1).map_or_else(
                        || "workspaceMount".to_owned(),
                        |index| format!("mounts[{index}]"),
                    );
                    (path, None)
                })?,
                "raw_run_args" => record.indexed(&value, |index| {
                    let literal = self
                        .runtime
                        .raw_run_args()
                        .get(index)
                        .and_then(|arg| arg.drift_value());
                    (format!("runArgs[{index}]"), literal)
                })?,
                "create_hooks" => record.indexed(&value, |index| {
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
    fn add(&mut self, name: String, value: &Value, literal: Option<&str>) -> Result<()> {
        // Field digests let us compare changes without ever persisting raw
        // values, even within the encrypted record.
        let digest = hex_digest("", &Sha256::digest(serde_json::to_vec(value)?))?;
        self.inputs.insert(
            name,
            Item {
                digest,
                literal: literal.map(str::to_owned),
            },
        );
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

    fn indexed<'a>(
        &mut self,
        value: &Value,
        describe: impl Fn(usize) -> (String, Option<&'a str>),
    ) -> Result<()> {
        for (index, entry) in value
            .as_array()
            .context("creation detail is not a list")?
            .iter()
            .enumerate()
        {
            if !entry.is_null() {
                let (name, literal) = describe(index);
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
    ensure!(
        json.len() <= CREATION_DETAILS_LIMIT,
        "creation details are too large"
    );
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

fn diff(before: &Inputs, after: &Inputs) -> Vec<String> {
    let names: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut lines = Vec::new();
    let mut remaining = 0;
    for name in names {
        let difference = match (before.get(name), after.get(name)) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            (Some(old), Some(new)) if old.digest != new.digest => {
                if let Some((from, to)) = old.literal.as_ref().zip(new.literal.as_ref()) {
                    push_change(&mut lines, &mut remaining, name, &format!("{from} -> {to}"));
                    continue;
                }
                "changed"
            }
            _ => continue,
        };
        push_change(&mut lines, &mut remaining, name, difference);
    }
    if remaining > 0 {
        lines.push(format!("  and {remaining} more settings"));
    }
    lines
}

fn push_change(lines: &mut Vec<String>, remaining: &mut usize, name: &str, detail: &str) {
    if lines.len() < MAX_REPORTED_CHANGES {
        let name = if name.len() > 160
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        {
            bounded_quote(name).into()
        } else {
            std::borrow::Cow::Borrowed(name)
        };
        lines.push(format!("  {name}: {detail}"));
    } else {
        *remaining += 1;
    }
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
            diff(&inputs, &decrypt(&key, "v1:first", &first)?),
            Vec::<String>::new()
        );
        assert!(decrypt(&key, "v1:second", &first).is_err());
        assert!(decrypt(&[43; 32], "v1:first", &first).is_err());
        assert!(decrypt(&key, "v1:first", "v1:AAAA").is_err());
        Ok(())
    }

    #[test]
    fn unusual_setting_names_cannot_emit_terminal_controls() {
        let mut lines = Vec::new();
        let mut remaining = 0;
        push_change(
            &mut lines,
            &mut remaining,
            "containerEnv.FIXTURE\u{1b}\u{202e}",
            "changed",
        );
        assert!(lines.iter().any(|line| line.contains("changed")));
        assert!(
            !lines
                .iter()
                .any(|line| line.contains(['\u{1b}', '\u{202e}']))
        );
    }
}
