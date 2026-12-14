//! Verify the frozen installation inventory without resolving mutable references.
use super::{FeaturePlan, metadata, validate_reference};
use crate::{
    diagnostics::bounded_quote,
    provider::{Executor, probe::ProbeOutput},
    workspace::{join_path, plan::hex_digest},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type InstalledInputs = Vec<BTreeSet<String>>;
pub(in crate::workspace) struct Verified {
    pub(super) installed: InstalledInputs,
    pub(super) manifests: BTreeMap<String, String>,
}
const GUIDANCE: &str = "Compose Features require a complete frozen lockfile; generate and commit the lockfile, then retry";
const INVALID_LOCK: &str =
    "Feature lockfile must pin OCI references and include records for their dependencies";
pub(in crate::workspace) const LOCK_LIMIT: usize = 256 * 1024;
#[derive(Deserialize)]
struct Lock {
    features: BTreeMap<String, Locked>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Locked {
    resolved: String,
    integrity: String,
    #[serde(default)]
    depends_on: BTreeSet<String>,
}
impl Lock {
    fn validate<'a>(&self, direct: impl IntoIterator<Item = &'a str>) -> Result<()> {
        for (id, entry) in &self.features {
            validate_reference(id)?;
            let (repo, hash) = entry.resolved.rsplit_once('@').context(INVALID_LOCK)?;
            let (name, pin) = id
                .split_once('@')
                .map_or((id.as_str(), None), |(name, pin)| (name, Some(pin)));
            let repo_name = name
                .rsplit_once(':')
                .filter(|(_, tag)| !tag.contains('/'))
                .map_or(name, |(name, _)| name);
            // Keys keep the declared spelling while the CLI lowercases the
            // repository it resolves; registry hosts are case-insensitive too.
            ensure!(
                !id.starts_with("./")
                    && repo_name.eq_ignore_ascii_case(repo)
                    && hash == entry.integrity
                    && pin.is_none_or(|pin| pin == hash),
                INVALID_LOCK
            );
            validate_digest(hash).context(INVALID_LOCK)?;
            for child in &entry.depends_on {
                ensure!(self.features.contains_key(child), INVALID_LOCK);
            }
        }
        for id in direct.into_iter().filter(|id| !id.starts_with("./")) {
            ensure!(
                self.features.contains_key(id),
                "frozen Feature lockfile has no entry for direct OCI Feature {}",
                bounded_quote(id)
            );
        }
        Ok(())
    }
}
impl FeaturePlan<'_> {
    pub(in crate::workspace) fn verify_inputs(&self, executor: &Executor) -> Result<Verified> {
        for options in self.declarations.values() {
            metadata::check_supplied(options)?;
        }
        let hash = self.lock_digest.as_deref().context(GUIDANCE)?;
        let bytes = read_file(executor, &self.lock_path).context(GUIDANCE)?;
        ensure!(hex_digest("", &Sha256::digest(&bytes))? == hash, GUIDANCE);
        let lock: Lock = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!(GUIDANCE))?;
        lock.validate(self.declarations.keys().copied())
            .context(GUIDANCE)?;
        let mut verified = Verified {
            installed: Vec::new(),
            manifests: BTreeMap::new(),
        };
        let mut manifests = BTreeMap::new();
        for id in self.local_inputs.keys() {
            let data = read_file(
                executor,
                &join_path(&join_path(&self.directory, id), "devcontainer-feature.json"),
            )?;
            let obj = metadata::local_manifest(&data, true)?;
            let mut deps = Vec::new();
            dependencies(&obj, &mut deps)?;
            for (dep, _) in deps {
                ensure!(
                    self.local_inputs.contains_key(&dep) || lock.features.contains_key(&dep),
                    GUIDANCE
                );
            }
            verified
                .manifests
                .insert(id.clone(), hex_digest("", &Sha256::digest(&data))?);
            manifests.insert(id.clone(), obj);
        }
        let mut pending = self
            .declarations
            .iter()
            .map(|(id, opt)| ((*id).to_owned(), opt.clone()))
            .collect::<Vec<_>>();
        let mut seen = Vec::new();
        let mut identities = Vec::new();
        while let Some((id, options)) = pending.pop() {
            if seen.contains(&(id.clone(), options.clone())) {
                continue;
            }
            ensure!(
                seen.len() < 256,
                "Feature dependency graph exceeds 256 inputs"
            );
            seen.push((id.clone(), options.clone()));
            let locked = lock.features.get(&id);
            let key = locked.map_or(id.as_str(), |entry| entry.resolved.as_str());
            if !manifests.contains_key(key) {
                let entry = locked.context(GUIDANCE)?;
                manifests.insert(key.to_owned(), fetch_manifest(executor, &id, entry)?);
            }
            let manifest = manifests.get(key).context(GUIDANCE)?;
            metadata::check_options(manifest, &options)?;
            let mut deps = Vec::new();
            dependencies(manifest, &mut deps)?;
            if let Some(entry) = locked {
                ensure!(
                    deps.iter()
                        .map(|(id, _)| id.clone())
                        .collect::<BTreeSet<_>>()
                        == entry.depends_on,
                    GUIDANCE
                );
            }
            pending.extend(deps);
            let identity = (key.to_owned(), options);
            if let Some(i) = identities.iter().position(|other| other == &identity) {
                verified.installed.get_mut(i).context(GUIDANCE)?.insert(id);
            } else {
                identities.push(identity);
                verified.installed.push(BTreeSet::from([id]));
            }
        }
        Ok(verified)
    }
}
pub(super) fn frozen_references<'a>(
    executor: &Executor,
    path: &str,
    expected: &str,
    direct: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeSet<String>> {
    let bytes = read_file(executor, path)?;
    ensure!(
        hex_digest("", &Sha256::digest(&bytes))? == expected,
        "Feature lockfile changed while preparing build"
    );
    locked_references(&bytes, direct)
}

pub(in crate::workspace) fn locked_references<'a>(
    bytes: &[u8],
    direct: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeSet<String>> {
    ensure!(
        bytes.len() <= LOCK_LIMIT,
        "Feature lockfile exceeds its size limit"
    );
    let lock: Lock = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid frozen Feature lockfile"))?;
    lock.validate(direct)?;
    Ok(lock.features.into_keys().collect())
}

fn read_file(executor: &Executor, path: &str) -> Result<Vec<u8>> {
    capture(
        executor,
        "cat",
        &["--".into(), path.into()],
        "Feature input",
    )
}
fn capture(
    executor: &Executor,
    program: &str,
    args: &[String],
    operation: &str,
) -> Result<Vec<u8>> {
    match executor.timed_capture_in(
        None,
        program,
        args,
        LOCK_LIMIT,
        std::time::Duration::from_secs(60),
        operation,
    )? {
        ProbeOutput::Completed(status, bytes, _) if status.success() => Ok(bytes),
        _ => anyhow::bail!("cannot read {operation}; output withheld"),
    }
}
fn fetch_manifest(executor: &Executor, id: &str, entry: &Locked) -> Result<Map<String, Value>> {
    let bytes = capture(
        executor,
        "devcontainer",
        &[
            "features".into(),
            "info".into(),
            "manifest".into(),
            entry.resolved.clone(),
            "--output-format".into(),
            "json".into(),
            "--oci-auth-hardening".into(),
        ],
        "locked Feature manifest",
    )?;
    let result: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid locked Feature manifest"))?;
    ensure!(
        result.get("canonicalId").and_then(Value::as_str) == Some(&entry.resolved),
        "resolved Feature does not match lockfile"
    );
    // The annotation is the only pre-build source of options and dependsOn,
    // which the frozen lockfile graph check needs; without it, fail closed.
    let data = result
        .pointer("/manifest/annotations/dev.containers.metadata")
        .and_then(Value::as_str)
        .with_context(|| {
            format!(
                "Feature {} is published without the dev.containers.metadata manifest annotation, \
                 so a Compose Feature build cannot verify its options and dependencies; pin a \
                 Feature version published with that annotation, or use the Feature through an \
                 image or Dockerfile configuration",
                bounded_quote(id)
            )
        })?;
    metadata::local_manifest(data.as_bytes(), true)
}
fn validate_digest(digest: &str) -> Result<()> {
    ensure!(
        digest
            .strip_prefix("sha256:")
            .is_some_and(|hex| hex.len() == 64
                && hex
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))),
        "invalid resolved Feature digest"
    );
    Ok(())
}

fn dependencies(manifest: &Map<String, Value>, pending: &mut Vec<(String, Value)>) -> Result<()> {
    if let Some(value) = manifest.get("dependsOn") {
        let entries = value
            .as_object()
            .context("invalid Feature dependency options")?;
        pending.extend(
            entries
                .iter()
                .map(|(id, value)| (id.clone(), value.clone())),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "ghcr.io/codspace/dependson/A:2";
    const E: &str = "ghcr.io/codspace/dependson/E";

    fn digest(digit: char) -> String {
        format!("sha256:{}", digit.to_string().repeat(64))
    }

    fn entry(resolved: &str, integrity: &str, depends_on: &[&str]) -> Value {
        json!({"version":"2.0.0","resolved":resolved,"integrity":integrity,"dependsOn":depends_on})
    }

    fn validate(features: &Value, direct: &[&str]) -> Result<()> {
        let lock: Lock = serde_json::from_value(json!({ "features": features }))?;
        lock.validate(direct.iter().copied())
    }

    fn replaced(mut features: Value, id: &str, value: Value) -> Result<Value> {
        features
            .as_object_mut()
            .context("lockfile features")?
            .insert(id.into(), value);
        Ok(features)
    }

    /// The CLI's own fixture: keys as declared, resolved repositories lowercased.
    fn upstream() -> Value {
        json!({
            A: entry(&format!("ghcr.io/codspace/dependson/a@{}", digest('1')), &digest('1'), &[E]),
            E: entry(&format!("ghcr.io/codspace/dependson/e@{}", digest('2')), &digest('2'), &[]),
        })
    }

    #[test]
    fn resolved_repositories_match_declared_ids_case_insensitively() -> Result<()> {
        validate(&upstream(), &[A])?;
        let registry = replaced(
            upstream(),
            A,
            entry(
                &format!("GHCR.io/codspace/dependson/a@{}", digest('1')),
                &digest('1'),
                &[E],
            ),
        )?;
        validate(&registry, &[A])
    }

    #[test]
    fn any_other_resolved_difference_is_rejected() -> Result<()> {
        let other_repository = format!("ghcr.io/codspace/dependson/b@{}", digest('1'));
        let tagged = format!("ghcr.io/codspace/dependson/a:2@{}", digest('1'));
        let resolved = format!("ghcr.io/codspace/dependson/a@{}", digest('1'));
        let uppercase_hex = format!("ghcr.io/codspace/dependson/a@sha256:{}", "A".repeat(64));
        for (resolved, integrity) in [
            (other_repository.as_str(), digest('1')),
            (tagged.as_str(), digest('1')),
            (resolved.as_str(), digest('3')),
            ("ghcr.io/codspace/dependson/a", digest('1')),
            (uppercase_hex.as_str(), format!("sha256:{}", "A".repeat(64))),
        ] {
            let features = replaced(upstream(), A, entry(resolved, &integrity, &[E]))?;
            assert!(validate(&features, &[A]).is_err(), "{resolved} {integrity}");
        }
        Ok(())
    }

    #[test]
    fn short_digests_and_pins_never_select_by_prefix() {
        for short in ["abc", "deadbeef", &"1".repeat(63)] {
            let features = json!({
                "ghcr.io/example/tool:1": entry(&format!("ghcr.io/example/tool@sha256:{short}"), &format!("sha256:{short}"), &[]),
            });
            assert!(
                validate(&features, &["ghcr.io/example/tool:1"]).is_err(),
                "{short}"
            );
            let pinned = format!("ghcr.io/example/tool@sha256:{short}");
            let features = json!({
                pinned.as_str(): entry(&format!("ghcr.io/example/tool@{}", digest('1')), &digest('1'), &[]),
            });
            assert!(validate(&features, &[&pinned]).is_err(), "{short}");
        }
    }

    #[test]
    fn digest_pinned_direct_ids_must_name_the_locked_digest() -> Result<()> {
        let pinned = format!("ghcr.io/example/tool@{}", digest('1'));
        let features = json!({ pinned.as_str(): entry(&pinned, &digest('1'), &[]) });
        validate(&features, &[&pinned])?;
        let features = json!({
            pinned.as_str(): entry(&format!("ghcr.io/example/tool@{}", digest('2')), &digest('2'), &[]),
        });
        assert!(validate(&features, &[&pinned]).is_err());
        Ok(())
    }

    #[test]
    fn every_direct_and_dependency_id_needs_an_entry() -> Result<()> {
        let mut missing_dependency = upstream();
        if let Some(features) = missing_dependency.as_object_mut() {
            features.remove(E);
        }
        assert!(validate(&missing_dependency, &[A]).is_err());
        assert!(validate(&upstream(), &[A, "ghcr.io/example/other:1"]).is_err());
        // Local Features need no entry, but a local key is never a locked entry.
        assert!(validate(&upstream(), &[A, "./local"]).is_ok());
        let local = replaced(
            upstream(),
            "./local",
            entry(
                &format!("ghcr.io/x/local@{}", digest('3')),
                &digest('3'),
                &[],
            ),
        )?;
        assert!(validate(&local, &[A]).is_err());
        Ok(())
    }
}
