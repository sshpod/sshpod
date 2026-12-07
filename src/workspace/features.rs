//! Install Features at build time with the upstream resolver. sshpod owns the
//! workspace lifecycle and passes the resolver a private build-only project.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use super::{Project, join_path};
use crate::provider::Executor;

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
    lock_path: String,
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
}

// A subdirectory can include support scripts in addition to the two required
// files. GNU tar normalizes ownership, dates and traversal order while retaining
// file names, contents and modes. Pass paths as argv even across an SSH shell.
const HASH_TREE: &str = r#"set -eu -o pipefail
test ! -L "$1" && test ! -L "$2" || { echo "symlinked Feature root" >&2; exit 1; }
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
        let directory = project.config_directory();
        let workspace = project.root();
        let feature_root = join_path(&workspace, ".devcontainer");
        let mut declarations = IndexMap::new();
        let mut local_inputs = BTreeMap::new();
        for feature in &config.features.declarations {
            let reference = feature.reference.as_str();
            validate_reference(reference)?;
            if reference.starts_with("./") {
                let src = join_path(&directory, reference);
                let digest = hash_tree(executor, &feature_root, &src)?;
                local_inputs.insert(reference.to_owned(), digest);
            }
            let mut options = feature.options.clone();
            substitute_options(&mut options, &substitute)?;
            declarations.insert(reference, options);
        }
        let lock_name = if Path::new(project.config_path())
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
        {
            ".devcontainer-lock.json"
        } else {
            "devcontainer-lock.json"
        };
        let lock_path = join_path(&directory, lock_name);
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
        for user in [container_user.as_deref(), remote_user.as_deref()]
            .into_iter()
            .flatten()
        {
            ensure!(
                !user.is_empty()
                    && !user.starts_with('-')
                    && user.bytes().all(
                        |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
                    ),
                "invalid user for Feature installation"
            );
        }
        Ok(Some(Self {
            declarations,
            order: &config.features.override_install_order,
            remote_user,
            container_user,
            local_inputs,
            lock_digest,
            directory,
            lock_path,
        }))
    }

    pub(super) fn build(&self, executor: &Executor, image: &str) -> Result<String> {
        let version = executor.run("devcontainer", &["--version".into()])
            .context("Feature installation needs stable @devcontainers/cli 0.92.0 or later on this provider")?;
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
        let result = self.build_temporary_image(executor, image, &dir, &tag);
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
        dir: &str,
        tag: &str,
    ) -> Result<String> {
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
        let result = self.build_in(executor, image, dir, tag);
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

    fn stage_inputs(&self, executor: &Executor, config_dir: &str) -> Result<&'static str> {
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
        }
        let lock_option = if let Some(expected) = &self.lock_digest {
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
            let hash = executor.run(
                "sh",
                &[
                    "-ec".into(),
                    r#"test ! -L "$1" && sha256sum < "$1""#.into(),
                    "sh".into(),
                    path,
                ],
            )?;
            ensure!(
                digest(&hash)? == expected,
                "Feature lockfile changed while preparing build"
            );
            "--frozen-lockfile"
        } else {
            "--no-lockfile"
        };
        Ok(lock_option)
    }

    fn build_in(&self, executor: &Executor, image: &str, dir: &str, tag: &str) -> Result<String> {
        let workspace = join_path(dir, "project");
        let config_dir = join_path(&workspace, ".devcontainer");
        executor.run("mkdir", &["-p".into(), "--".into(), config_dir.clone()])?;
        let lock_option = self.stage_inputs(executor, &config_dir)?;
        let config = BuildConfig {
            image,
            features: &self.declarations,
            override_feature_install_order: self.order,
            remote_user: self.remote_user.as_deref(),
            container_user: self.container_user.as_deref(),
        };
        let podman = executor.provider().podman().into_owned();
        let status = executor.run_quiet_with_input(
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
        // Build logs can contain Feature options and repository-provided output.
        ensure!(
            status.success(),
            "Dev Container Feature build failed on provider {:?} ({}). Check registry access, the Feature options, lockfile and install script",
            executor.provider_name(),
            status
        );
        let inspection = executor.run(
            &podman,
            &[
                "image".into(),
                "inspect".into(),
                "--format".into(),
                r#"[{{json .ID}},{{json (index .Config.Labels "devcontainer.metadata")}}]"#.into(),
                tag.into(),
            ],
        )?;
        let (id, label): (String, String) =
            serde_json::from_str(&inspection).context("invalid Feature image inspection")?;
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid Feature image ID"
        );
        check_metadata(&label)?;
        Ok(id)
    }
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

fn validate_reference(reference: &str) -> Result<()> {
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

fn check_metadata(label: &str) -> Result<()> {
    let entries: Vec<serde_json::Map<String, Value>> =
        serde_json::from_str(label).context("invalid devcontainer.metadata in Feature image")?;
    for entry in entries {
        if entry.contains_key("id") {
            for key in entry.keys() {
                if !matches!(key.as_str(), "id" | "customizations") {
                    bail!("Feature image requires unsupported runtime metadata property {key:?}");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BUILD_WITH_PRIVATE_CONFIG, check_metadata, supported_cli, validate_reference};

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
    fn rejects_host_paths_and_unapplied_feature_runtime_requests() -> anyhow::Result<()> {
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
        check_metadata(r#"[{"id":"./tool","customizations":{}},{"remoteUser":"vscode"}]"#)?;
        for property in [
            "capAdd",
            "postStartCommand",
            "privileged",
            "mounts",
            "entrypoint",
        ] {
            let label = serde_json::json!([{"id":"./tool",property:true}]);
            assert!(check_metadata(&label.to_string()).is_err());
        }
        Ok(())
    }
}
