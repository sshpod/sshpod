//! Install Features at build time with the upstream resolver. sshpod owns the
//! workspace lifecycle and passes the resolver a private build-only project.

mod build;
mod diagnostics;
mod inputs;
mod metadata;

pub(super) use inputs::{LOCK_LIMIT, locked_references};

use metadata::MetadataPolicy;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Project, join_path};
use crate::{
    devcontainer::{
        feature_metadata::{
            FeatureManifest, FeatureRuntime, MANIFEST_LIMIT, environment, feature_name,
        },
        image_metadata::ImageMetadata,
    },
    provider::Executor,
};

#[derive(Serialize)]
pub(super) struct FeaturePlan<'a> {
    declarations: IndexMap<&'a str, Value>,
    order: &'a [String],
    remote_user: Option<String>,
    container_user: Option<String>,
    local_inputs: BTreeMap<String, String>,
    lock_digest: Option<String>,

    #[serde(skip)]
    directory: String,
    #[serde(skip)]
    feature_root: String,
    #[serde(skip)]
    lock_path: String,
}

/// The image with Features installed and what its Feature entries request.
pub(super) struct BuiltFeatures {
    pub(super) id: String,
    pub(super) process_user: String,
    pub(super) runtime: FeatureRuntime,
    pub(super) environment_digest: Option<String>,
}

struct StagedInputs {
    locked: BTreeSet<String>,
    local_environment: environment::LocalEnvironments,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildConfig<'a> {
    image: &'a str,
    features: &'a IndexMap<&'a str, Value>,
    override_feature_install_order: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    remote_user: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    container_user: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    customizations: Option<Value>,
}

// A subdirectory can include support scripts in addition to the two required
// files. GNU tar normalizes ownership, dates and traversal order while retaining
// file names, contents and modes. Pass paths as argv even across an SSH shell.
const HASH_TREE: &str = r#"set -eu -o pipefail
test ! -L "$1" && test ! -L "$2" || { echo "symlinked Feature root" >&2; exit 1; }
test -e "$1" || { echo '.devcontainer does not exist' >&2; exit 1; }
test -e "$2" || { echo 'local Feature directory does not exist' >&2; exit 1; }
root=$(realpath -e -- "$1")
dir=$(realpath -e -- "$2")
case "$dir/" in "$root/"?*/) ;; *) echo 'local Feature must be beneath .devcontainer' >&2; exit 1;; esac
cd -- "$dir"
test -f install.sh && test -f devcontainer-feature.json || { echo 'local Feature requires install.sh and devcontainer-feature.json' >&2; exit 1; }
special=$(find . ! -type f ! -type d -print -quit)
test -z "$special" || { echo 'local Feature contains a symlink or special file' >&2; exit 1; }
tar --sort=name --mtime=@0 --numeric-owner --owner=0 --group=0 -cf - . | sha256sum
"#;

// Establish the trap on the provider before reading any option values. It also
// covers the upstream CLI's temporary build contexts. A disconnected client
// can leave the provider process running until its build finishes.
const BUILD_WITH_PRIVATE_CONFIG: &str = r#"set -euC
dir=$1; shift
trap 'rm -rf -- "$dir"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
(umask 077; cat > "$dir/project/.devcontainer/devcontainer.json")
export TMPDIR="$dir"
"$@" </dev/null
"#;

/// Check the upstream CLI and Podman's buildx alias only when building.
pub(super) fn require_builder(executor: &Executor) -> Result<()> {
    let version = executor
        .run("devcontainer", &["--version".into()])
        .context(
            "Feature installation needs stable @devcontainers/cli 0.92.0 or later on this provider",
        )?;
    ensure!(
        supported_cli(&version),
        "Feature installation needs stable @devcontainers/cli 0.92.0 or later on provider {:?}",
        executor.provider_name()
    );
    executor
        .run(
            &executor.provider().podman(),
            &["buildx".into(), "version".into()],
        )
        .context("Feature installation needs Podman's buildx alias on this provider")?;
    Ok(())
}

/// Check the owner's prerequisites before even the planning read that hashes
/// the lockfile. Build-time verification later reads it again by that digest.
fn require_session_tools(executor: &Executor) -> Result<()> {
    let missing = executor.run(
        "sh",
        &[
            "-c".into(),
            "command -v mkfifo >/dev/null || printf 'mkfifo '
command -v setsid >/dev/null || command -v perl >/dev/null || printf 'setsid and perl'"
                .into(),
        ],
    )?;
    ensure!(
        missing.is_empty(),
        "Feature installation needs mkfifo and either setsid or perl on provider {:?}, which lacks: {missing}; provide mkfifo and a session launcher from util-linux or Perl with POSIX",
        executor.provider_name()
    );
    Ok(())
}

fn supported_cli(version: &str) -> bool {
    let mut parts = version.split('.');
    let mut number = || {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.starts_with('0') && part != "0") {
            return None;
        }
        part.parse::<u64>().ok()
    };
    matches!((number(), number(), number()), (Some(major), Some(minor), Some(patch)) if (major, minor, patch) >= (0, 92, 0))
        && parts.next().is_none()
}

impl<'a> FeaturePlan<'a> {
    pub(super) fn resolve(
        executor: &Executor,
        project: &'a Project,
        substitute: impl Fn(&str) -> Result<String>,
    ) -> Result<Option<Self>> {
        let config = project.config();
        if config.features.declarations.is_empty() {
            return Ok(None);
        }
        let directory = project.config_directory()?;
        let workspace = project.root()?;
        let feature_root = join_path(workspace, ".devcontainer");
        let declarations = configured_declarations(config, &substitute)?;
        require_session_tools(executor)?;
        let mut local_inputs = BTreeMap::new();
        for feature in &config.features.declarations {
            let reference = feature.reference.as_str();
            if reference.starts_with("./") {
                let src = join_path(directory, reference);
                let digest = hash_tree(executor, &feature_root, &src)?;
                local_inputs.insert(reference.to_owned(), digest);
            }
        }
        let lock_path = join_path(directory, lock_name(project.config_path()));
        let lock = executor.run("sh", &["-ec".into(),
            r#"if [ -e "$1" ] || [ -L "$1" ]; then test -f "$1" && test ! -L "$1" && sha256sum < "$1"; fi"#.into(),
            "sh".into(), lock_path.clone()])?;
        let lock_digest = if lock.is_empty() {
            None
        } else {
            Some(digest(&lock)?.to_owned())
        };
        let container_user = config
            .environment
            .container_user
            .as_deref()
            .map(&substitute)
            .transpose()?;
        let remote_user = config
            .environment
            .remote_user
            .as_deref()
            .map(&substitute)
            .transpose()?;
        for (field, user) in [
            ("containerUser", container_user.as_deref()),
            ("remoteUser", remote_user.as_deref()),
        ] {
            let Some(user) = user else { continue };
            ensure!(
                !user.is_empty()
                    && !user.starts_with('-')
                    && user.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
                    ),
                "invalid user for Feature installation: {field}"
            );
        }
        Ok(Some(Self {
            declarations,
            order: &config.features.override_install_order,
            remote_user,
            container_user,
            local_inputs,
            lock_digest,
            directory: directory.to_owned(),
            feature_root,
            lock_path,
        }))
    }

    /// Compose's resolved user is data, not another variable expression.
    pub(super) fn compose_user(&mut self, user: Option<&str>) -> Result<()> {
        if self.container_user.is_none()
            && let Some(user) = user
        {
            metadata::validate_user(user, "Compose user")?;
            self.container_user = Some(user.to_owned());
        }
        Ok(())
    }

    /// The Compose fingerprint domain: the base fingerprint and every planned
    /// input that changes what the build installs.
    pub(super) fn fingerprint(&self, base: &str) -> Result<String> {
        super::plan::hex_digest(
            "compose-features-v1:",
            &Sha256::digest(serde_json::to_vec(&(base, self))?),
        )
    }

    /// Build after [`require_builder`] and [`FeaturePlan::verify_inputs`];
    /// the result is named `private_tag` before the build tag is removed.
    pub(super) fn build_compose(
        &self,
        executor: &Executor,
        image: &str,
        base: Option<&str>,
        image_user: &str,
        inputs: &inputs::Verified,
        private_tag: &str,
    ) -> Result<(String, String)> {
        let container = self
            .container_user
            .as_deref()
            .unwrap_or(if image_user.is_empty() {
                "root"
            } else {
                image_user
            });
        metadata::validate_user(container, "containerUser")?;
        let remote = self.remote_user.as_deref().unwrap_or(container);
        metadata::validate_user(remote, "remoteUser")?;
        self.build_with_policy(
            executor,
            image,
            MetadataPolicy {
                image_user,
                inherited: base,
                container_user: container,
                remote_user: remote,
            },
            inputs,
            private_tag,
        )
    }

    pub(super) fn build(
        &self,
        executor: &Executor,
        image: &str,
        base: &ImageMetadata,
    ) -> Result<BuiltFeatures> {
        require_builder(executor)?;
        let dir = executor.run(
            "mktemp",
            &["-d".into(), "/tmp/sshpod-feature.XXXXXXXXXX".into()],
        )?;
        let token = dir
            .strip_prefix("/tmp/sshpod-feature.")
            .filter(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .context("invalid provider temporary directory")?;
        let tag = format!(
            "localhost/sshpod-feature-{}:build",
            token.to_ascii_lowercase()
        );
        let result = self.build_temporary_image(executor, image, base, &dir, &tag);
        let cleaned = executor
            .run("rm", &["-rf".into(), "--".into(), dir])
            .context("remove private Feature build directory");
        match (result, cleaned) {
            (Err(build), Err(cleanup)) => {
                Err(build.context(format!("cleanup also failed: {cleanup:#}")))
            }
            (Ok(image), Ok(_)) => Ok(image),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn build_temporary_image(
        &self,
        executor: &Executor,
        image: &str,
        base: &ImageMetadata,
        dir: &str,
        tag: &str,
    ) -> Result<BuiltFeatures> {
        let podman = executor.provider().podman();
        let exists = || -> Result<bool> {
            let status = executor
                .run_quiet_status(&podman, &["image".into(), "exists".into(), tag.into()])?;
            match status.code() {
                Some(0) => Ok(true),
                Some(1) => Ok(false),
                _ => bail!(
                    "unable to check temporary Feature image on provider {:?} ({status})",
                    executor.provider_name()
                ),
            }
        };
        ensure!(
            !exists()?,
            "temporary Feature image name already in use; retry up"
        );
        let result = self.build_in(executor, image, base, dir, tag);
        // Remove this build's tag even when inspection or metadata validation fails.
        // Supplying it explicitly as the second argument retains other tags on the image.
        let untag = || -> Result<()> {
            if exists()? {
                executor.run(&podman, &["untag".into(), tag.into(), tag.into()])?;
            }
            Ok(())
        };
        match (result, untag()) {
            (Err(build), Err(cleanup)) => Err(build.context(format!(
                "removing temporary Feature tag also failed: {cleanup:#}"
            ))),
            (Ok(id), Ok(())) => Ok(id),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn stage_inputs(&self, executor: &Executor, config_dir: &str) -> Result<StagedInputs> {
        let locked = if let Some(expected) = &self.lock_digest {
            let path = join_path(config_dir, "devcontainer-lock.json");
            executor.run(
                "cp",
                &[
                    "--no-dereference".into(),
                    "--".into(),
                    self.lock_path.clone(),
                    path.clone(),
                ],
            )?;
            executor.run("test", &["!".into(), "-L".into(), path.clone()])?;
            inputs::frozen_references(executor, &path, expected, self.declarations.keys().copied())
                .context("Dev Container Feature build failed while verifying the frozen lockfile")?
        } else {
            BTreeSet::new()
        };
        let mut local_environment = environment::LocalEnvironments::default();
        let declared: Vec<&str> = self.declarations.keys().copied().collect();
        for (reference, expected) in &self.local_inputs {
            let source = join_path(&self.directory, reference);
            let target = join_path(config_dir, reference);
            let parent = Path::new(&target)
                .parent()
                .and_then(Path::to_str)
                .context("invalid local Feature parent")?;
            executor.run("mkdir", &["-p".into(), "--".into(), parent.into()])?;
            executor.run(
                "cp",
                &[
                    "-RT".into(),
                    "--preserve=mode,links".into(),
                    "--no-dereference".into(),
                    "--".into(),
                    source,
                    target.clone(),
                ],
            )?;
            ensure!(
                hash_tree(executor, config_dir, &target)? == *expected,
                "local Feature changed while preparing build"
            );
            let manifest = staged_manifest(executor, reference, &target)?;
            if let Some((_, error)) = manifest
                .undeclared(&declared)
                .find(|(dependency, _)| !locked.contains(*dependency))
            {
                return Err(error.into());
            }
            local_environment.insert(reference, manifest.request.remote_environment)?;
        }
        Ok(StagedInputs {
            locked,
            local_environment,
        })
    }

    fn build_in(
        &self,
        executor: &Executor,
        image: &str,
        base: &ImageMetadata,
        dir: &str,
        tag: &str,
    ) -> Result<BuiltFeatures> {
        let workspace = join_path(dir, "project");
        let config_dir = join_path(&workspace, ".devcontainer");
        executor.run("mkdir", &["-p".into(), "--".into(), config_dir.clone()])?;
        let staged = self.stage_inputs(executor, &config_dir)?;
        let local_environment = staged.local_environment.payload()?;
        let lock_option = if self.lock_digest.is_some() {
            "--frozen-lockfile"
        } else {
            "--no-lockfile"
        };
        let config = BuildConfig {
            image,
            features: &self.declarations,
            override_feature_install_order: self.order,
            remote_user: self.remote_user.as_deref(),
            container_user: self
                .container_user
                .as_deref()
                .or(base.defaults.user.as_deref()),
            customizations: local_environment
                .as_deref()
                .map(environment::customizations),
        };
        let podman = executor.provider().podman().into_owned();
        let (status, tail) = executor.private_diagnostics(
            "sh",
            &[
                "-c".into(),
                BUILD_WITH_PRIVATE_CONFIG.into(),
                "sh".into(),
                dir.into(),
                "devcontainer".into(),
                "build".into(),
                "--docker-path".into(),
                podman.clone(),
                "--workspace-folder".into(),
                workspace,
                "--image-name".into(),
                tag.into(),
                "--oci-auth-hardening".into(),
                lock_option.into(),
            ],
            &serde_json::to_vec(&config)?,
        )?;
        if !status.success() {
            let detail = diagnostics::summarize(&tail, self.declarations.keys().copied());
            crate::progress::record_progress(
                crate::progress::Level::Error,
                format_args!("{detail}"),
            );
            bail!(
                "Dev Container Feature build failed on provider {:?} ({}). {detail}",
                executor.provider_name(),
                status
            );
        }
        let (id, label, process_user) = crate::podman::inspect_image_fields(executor, tag, false)
            .context("Feature image inspection failed")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Feature image ID"
        );
        let label = label.context("missing devcontainer.metadata in Feature image")?;
        let declared: Vec<&str> = self.declarations.keys().copied().collect();
        // A successful frozen build confirms that the CLI generated the same
        // lockfile from the installations it actually resolved.
        let runtime = FeatureRuntime::attribute(
            label.as_bytes(),
            base.label(),
            &declared,
            &staged.locked,
            local_environment.as_deref(),
        )?;
        let environment_digest = runtime
            .has_remote_environment
            .then(|| super::plan::hex_digest("", &Sha256::digest(label.as_bytes())))
            .transpose()?;
        Ok(BuiltFeatures {
            id,
            process_user,
            runtime,
            environment_digest,
        })
    }
}

/// The label omits some properties. Validate the staged copy before installing.
fn staged_manifest(executor: &Executor, reference: &str, staged: &str) -> Result<FeatureManifest> {
    // `head` bounds the read on the provider; one byte past the limit is
    // enough for the parser to reject an oversized manifest.
    let (output, _) = executor.bounded_output(
        "head",
        &[
            "-c".into(),
            (MANIFEST_LIMIT + 1).to_string(),
            "--".into(),
            join_path(staged, "devcontainer-feature.json"),
        ],
        MANIFEST_LIMIT + 1,
    )?;
    ensure!(
        output.status.success(),
        "cannot read the staged devcontainer-feature.json of Feature {} on provider {:?} ({})",
        feature_name(reference),
        executor.provider_name(),
        output.status
    );
    FeatureManifest::parse(reference, &output.stdout).with_context(|| {
        format!(
            "invalid devcontainer-feature.json in Feature {}",
            feature_name(reference)
        )
    })
}

pub(super) fn lock_name(config_path: &str) -> &'static str {
    if Path::new(config_path)
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
    {
        ".devcontainer-lock.json"
    } else {
        "devcontainer-lock.json"
    }
}

/// Configuration-only Feature validation, shared with pre-checkpoint checks.
pub(super) fn configured_declarations<'a>(
    config: &'a crate::devcontainer::NormalizedDevContainer,
    substitute: &impl Fn(&str) -> Result<String>,
) -> Result<IndexMap<&'a str, Value>> {
    config
        .features
        .declarations
        .iter()
        .map(|feature| {
            let reference = feature.reference.as_str();
            validate_reference(reference)?;
            let mut options = feature.options.clone();
            substitute_options(&mut options, substitute)?;
            Ok((reference, options))
        })
        .collect()
}

// Resolve substitutions against the real workspace before handing options to
// the upstream CLI, whose build-only project has a different workspace path.
fn substitute_options(
    value: &mut Value,
    substitute: &impl Fn(&str) -> Result<String>,
) -> Result<()> {
    match value {
        Value::String(text) => {
            *text = substitute(text)?;
            ensure!(
                !text.contains("${"),
                "Feature option expands to another variable expression"
            );
        }
        Value::Object(options) => {
            for value in options.values_mut() {
                substitute_options(value, substitute)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                substitute_options(value, substitute)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn installation_account(user: &str) -> &str {
    user.split_once(':').map_or(user, |(account, _)| account)
}

pub(super) fn validate_reference(reference: &str) -> Result<()> {
    if let Some(path) = reference.strip_prefix("./") {
        ensure!(
            !path.is_empty()
                && path.split('/').all(|part| !part.is_empty()
                    && !matches!(part, "." | "..")
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))),
            "invalid relative Feature path"
        );
    } else {
        ensure!(
            reference
                .split_once('/')
                .is_some_and(|(registry, repo)| registry
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && repo
                        .split('/')
                        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
                    && (registry.contains('.')
                        || registry.contains(':')
                        || registry == "localhost"))
                && !reference.contains("://")
                && reference.bytes().all(|c| c.is_ascii_alphanumeric()
                    || matches!(c, b'.' | b'_' | b'-' | b':' | b'/' | b'@')),
            "Feature reference must be a fully qualified OCI reference or a relative directory beneath .devcontainer"
        );
    }
    Ok(())
}

fn hash_tree(executor: &Executor, root: &str, path: &str) -> Result<String> {
    let output = executor.run(
        "bash",
        &[
            "-c".into(),
            HASH_TREE.into(),
            "bash".into(),
            root.into(),
            path.into(),
        ],
    )?;
    Ok(digest(&output)?.to_owned())
}

fn digest(output: &str) -> Result<&str> {
    output
        .split_whitespace()
        .next()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("invalid Feature input checksum")
}

#[cfg(test)]
mod tests {
    use super::{
        BTreeMap, BUILD_WITH_PRIVATE_CONFIG, FeaturePlan, IndexMap, supported_cli,
        validate_reference,
    };

    /// Changing what a planned Feature build serializes changes every saved
    /// Compose Feature fingerprint, so such a change must be deliberate.
    #[test]
    fn the_compose_feature_fingerprint_domain_is_stable() -> anyhow::Result<()> {
        let order = vec!["ghcr.io/example/tool:1".to_owned()];
        let plan = FeaturePlan {
            declarations: IndexMap::from([(
                "ghcr.io/example/tool:1",
                serde_json::json!({"choice":"x"}),
            )]),
            order: &order,
            remote_user: Some("dev".into()),
            container_user: None,
            local_inputs: BTreeMap::from([("./local".into(), "a".repeat(64))]),
            lock_digest: Some("b".repeat(64)),
            directory: "/excluded/directory".into(),
            feature_root: "/excluded/root".into(),
            lock_path: "/excluded/lock".into(),
        };
        let golden = format!(
            r#"["compose-v3:base",{{"declarations":{{"ghcr.io/example/tool:1":{{"choice":"x"}}}},"order":["ghcr.io/example/tool:1"],"remote_user":"dev","container_user":null,"local_inputs":{{"./local":"{}"}},"lock_digest":"{}"}}]"#,
            "a".repeat(64),
            "b".repeat(64)
        );
        assert_eq!(
            String::from_utf8(serde_json::to_vec(&("compose-v3:base", &plan))?)?,
            golden
        );
        assert_eq!(
            plan.fingerprint("compose-v3:base")?,
            "compose-features-v1:b1a2b1044dff092716a2ef04e0398e50ae7dcf71c94e1dd2868223f459e08be7"
        );
        Ok(())
    }

    #[test]
    fn requires_a_stable_cli_with_oci_auth_hardening_and_frozen_lockfiles() {
        for supported in ["0.92.0", "0.92.1", "0.100.0", "1.0.0"] {
            assert!(supported_cli(supported), "{supported:?}");
        }
        for unsupported in [
            "0.9.2",
            "0.91.999",
            "0.92.0-rc1",
            "0.92",
            "0.092.0",
            "0.92.0.1",
            "+1.0.0",
            "devcontainer 0.92.0",
            "0.92.0\nextra",
        ] {
            assert!(!supported_cli(unsupported), "{unsupported:?}");
        }
    }

    #[test]
    fn removes_staged_feature_options_when_the_build_receives_a_signal() -> anyhow::Result<()> {
        use std::process::Command;
        // The fixture signals the shell that owns the private options while a
        // simulated builder still has its generated build context.
        let run = r#"set -eu
dir=$(mktemp -d)
trap 'rm -rf -- "$dir"' EXIT
mkdir -p "$dir/project/.devcontainer"
set +e
printf private | sh -c "$1" sh "$dir" sh -c '
    test "$(cat "$TMPDIR/project/.devcontainer/devcontainer.json")" = private || exit 2
    test -n "$(find "$TMPDIR/project/.devcontainer/devcontainer.json" -type f -perm 0600 -print)" || exit 2
    mkdir "$TMPDIR/generated"
    kill "-$1" "$PPID"
' sh "$2"
status=$?
set -e
test "$status" = "$3" && test ! -e "$dir"
"#;
        for (signal, status) in [("INT", "130"), ("TERM", "143"), ("HUP", "129")] {
            assert!(
                Command::new("sh")
                    .args(["-c", run, "sh", BUILD_WITH_PRIVATE_CONFIG, signal, status])
                    .status()?
                    .success(),
                "{signal}"
            );
        }
        Ok(())
    }

    #[test]
    fn validates_feature_references() -> anyhow::Result<()> {
        for reference in [
            "./../outside",
            "/tmp/a",
            "https://example.invalid/a.tgz",
            "./local\n",
            "../outside",
            "ghcr.io/x/../feature",
        ] {
            assert!(validate_reference(reference).is_err(), "{reference:?}");
        }
        for reference in [
            "./local",
            "./group/a-feature",
            "localhost:5000/team/tool:1",
            "ghcr.io/group/project/feature:1",
        ] {
            validate_reference(reference)?;
        }
        Ok(())
    }
}
