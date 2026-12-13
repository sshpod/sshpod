//! Image primitives and identity checks for Compose Feature builds. The
//! workspace layer reads the Compose model and applies its pull policy.

use std::fmt;

use anyhow::{Context, Result};

use crate::provider::Executor;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ComposeFeatureError {
    Build,
    Platform,
    ImageReference,
    PullPolicy,
    User,
    BaseInspection,
    BaseNeverInspection,
    BuiltInspection,
    TagVerification,
    ImagePull,
    ImageIdentity,
    ImageMismatch,
    Tag,
    ModelChanged,
}

impl fmt::Display for ComposeFeatureError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Build => "Compose Features require an image-backed workspace service without build in the merged model",
            Self::Platform => "Compose Features do not support platform on the workspace service",
            Self::ImageReference => "Compose Features require a valid image reference on the workspace service",
            Self::PullPolicy => "Compose Features support only pull_policy never, always, or missing on the workspace service",
            Self::User => "invalid user for Compose Feature installation",
            Self::BaseInspection => "cannot inspect the Compose Feature base image",
            Self::BaseNeverInspection => "cannot inspect the Compose Feature base image; with pull_policy never, the base image must already exist locally",
            Self::BuiltInspection => "cannot inspect the built Compose Feature image",
            Self::TagVerification => "cannot verify the private Compose Feature image tag",
            Self::ImagePull => "cannot pull the Compose Feature base image",
            Self::ImageIdentity => "cannot read a valid Compose container image ID",
            Self::ImageMismatch => "Compose workspace image differs from the recorded Feature image; no container hooks ran; restore the image or delete the workspace",
            Self::Tag => "cannot restore or remove the private Compose Feature image tag",
            Self::ModelChanged => "Compose model changed during the Feature build; no services were started; retry up",
        })
    }
}

impl std::error::Error for ComposeFeatureError {}

/// A registry image reference that Podman cannot read as a transport, an
/// option, or an image ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ImageReference(String);

impl ImageReference {
    pub(crate) fn parse(reference: &str) -> Result<Self, ComposeFeatureError> {
        if valid_reference(reference) {
            Ok(Self(reference.to_owned()))
        } else {
            Err(ComposeFeatureError::ImageReference)
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn pull_base_image(executor: &Executor, reference: &ImageReference) -> Result<()> {
    let status = executor
        .run_quiet_status(
            &executor.provider().podman(),
            &["pull".into(), "--".into(), reference.0.clone()],
        )
        .context(ComposeFeatureError::ImagePull)?;
    if let Some(error) = executor.connection_lost(status, "Compose base image pull") {
        return Err(anyhow::Error::new(error).context(ComposeFeatureError::ImagePull));
    }
    if !status.success() {
        return Err(ComposeFeatureError::ImagePull.into());
    }
    Ok(())
}

/// The base image's ID, metadata label and process user, or `None` when
/// inspection reports exit status 125, which absence shares with other failures.
pub(crate) fn inspect_base_image(
    executor: &Executor,
    reference: &ImageReference,
) -> Result<Option<(String, Option<String>, String)>> {
    super::image::try_compose_image(executor, &reference.0)
}

/// Registry names, paths, optional tags, and SHA-256 digests; never transports or IDs.
fn valid_reference(reference: &str) -> bool {
    if reference.is_empty()
        || reference.bytes().all(|byte| byte.is_ascii_hexdigit())
        || reference.starts_with('-')
        || reference.contains("://")
        // Podman looks up `sha256:` with any number of digits as an image ID.
        || reference.starts_with("sha256:")
        || reference.split_once(':').is_some_and(|(prefix, _)| {
            // Registered transports in containers/image's alltransports package,
            // including optional and legacy transports accepted by Podman builds.
            // `docker` is absent: its references need `//`, rejected above, so
            // `docker:<tag>` names the Docker Hub image `docker`.
            matches!(
                prefix,
                "docker-archive"
                    | "docker-daemon"
                    | "oci"
                    | "oci-archive"
                    | "dir"
                    | "containers-storage"
                    | "sif"
                    | "ostree"
                    | "atomic"
                    | "tarball"
            )
        })
    {
        return false;
    }
    let (named, digest) = reference
        .split_once('@')
        .map_or((reference, None), |(name, digest)| (name, Some(digest)));
    if digest.is_some_and(|digest| !digest.strip_prefix("sha256:").is_some_and(valid_hex)) {
        return false;
    }
    let (path, tag) = named
        .rsplit_once(':')
        .filter(|(_, suffix)| !suffix.contains('/'))
        .map_or((named, None), |(path, tag)| (path, Some(tag)));
    if tag.is_some_and(|tag| {
        tag.is_empty()
            || tag.len() > 128
            || !tag
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            || !tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    }) {
        return false;
    }
    path.split('/').enumerate().all(|(position, segment)| {
        if position == 0
            && path.contains('/')
            && (segment.contains(['.', ':'])
                || segment == "localhost"
                || segment.bytes().any(|byte| byte.is_ascii_uppercase()))
        {
            if let Some((host, port)) = segment.split_once(':') {
                if !port.bytes().all(|byte| byte.is_ascii_digit())
                    || port.parse::<u16>().ok().is_none_or(|port| port == 0)
                {
                    return false;
                }
                return valid_host(host);
            }
            return valid_host(segment);
        }
        valid_component(segment)
    })
}

fn valid_host(host: &str) -> bool {
    host.split('.').all(|part| {
        part.as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn valid_component(segment: &str) -> bool {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let mut bytes = segment.bytes().peekable();
    if !bytes.next().is_some_and(alphanumeric) {
        return false;
    }
    while let Some(byte) = bytes.next() {
        if alphanumeric(byte) {
            continue;
        }
        match byte {
            b'.' => {}
            b'_' => {
                if bytes.peek() == Some(&b'_') {
                    bytes.next();
                }
            }
            b'-' => {
                while bytes.peek() == Some(&b'-') {
                    bytes.next();
                }
            }
            _ => return false,
        }
        if !bytes.next().is_some_and(alphanumeric) {
            return false;
        }
    }
    true
}

fn valid_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn image_id(value: &str) -> Result<&str, ComposeFeatureError> {
    let id = value.strip_prefix("sha256:").unwrap_or(value);
    if valid_hex(id) {
        Ok(id)
    } else {
        Err(ComposeFeatureError::ImageIdentity)
    }
}

/// Inspect by the container ID after ownership verification, never by a mutable name.
pub(crate) fn container_image(executor: &Executor, container: &str) -> Result<String> {
    image_id(container)?;
    let output = executor
        .timed_private_capture(
            &executor.provider().podman(),
            &[
                "container".into(),
                "inspect".into(),
                "--format".into(),
                "{{json .Image}}".into(),
                "--".into(),
                container.into(),
            ],
            4096,
            super::time_limit(std::time::Duration::from_secs(60)),
            "Compose container image inspection",
        )
        .context(ComposeFeatureError::ImageIdentity)?;
    let crate::provider::probe::ProbeOutput::Completed(status, bytes, _) = output else {
        return Err(ComposeFeatureError::ImageIdentity.into());
    };
    if !status.success() {
        return Err(ComposeFeatureError::ImageIdentity.into());
    }
    let value: String =
        serde_json::from_slice(&bytes).map_err(|_| ComposeFeatureError::ImageIdentity)?;
    Ok(image_id(&value)?.to_owned())
}

pub(crate) fn feature_image_tag(project: &str, fingerprint: &str) -> Result<String> {
    let digest = fingerprint
        .strip_prefix("compose-features-v1:")
        .filter(|digest| valid_hex(digest))
        .ok_or(ComposeFeatureError::Tag)?;
    if !crate::config::ComposeState::valid_project(project) {
        return Err(ComposeFeatureError::Tag.into());
    }
    Ok(format!("localhost/sshpod-compose-{project}:{digest}"))
}

pub(crate) fn tag_feature_image(executor: &Executor, id: &str, tag: &str) -> Result<()> {
    image_id(id)?;
    let status = executor
        .run_quiet_status(
            &executor.provider().podman(),
            &["tag".into(), "--".into(), id.into(), tag.into()],
        )
        .context(ComposeFeatureError::Tag)?;
    if let Some(error) = executor.connection_lost(status, "Compose Feature image tag") {
        return Err(anyhow::Error::new(error).context(ComposeFeatureError::Tag));
    }
    if !status.success() {
        return Err(ComposeFeatureError::Tag.into());
    }
    let (tagged, _, _) = super::inspect_compose_image(executor, tag)
        .context(ComposeFeatureError::TagVerification)?;
    if image_id(&tagged).context(ComposeFeatureError::TagVerification)? != id {
        return Err(ComposeFeatureError::TagVerification.into());
    }
    Ok(())
}

/// Status only: discard both streams and bound the missing-image probe.
pub(crate) fn image_exists(executor: &Executor, reference: &str) -> Result<bool> {
    let status = executor.timed_quiet_status(
        &executor.provider().podman(),
        &[
            "image".into(),
            "exists".into(),
            "--".into(),
            reference.into(),
        ],
        super::time_limit(std::time::Duration::from_secs(60)),
    )?;
    if let Some(error) = executor.connection_lost(status, "image presence probe") {
        return Err(error.into());
    }
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!("cannot probe image presence; backend output withheld"),
    }
}

/// Remove the tag; whether it existed.
pub(crate) fn remove_feature_tag(executor: &Executor, tag: &str) -> Result<bool> {
    if !image_exists(executor, tag).context(ComposeFeatureError::Tag)? {
        return Ok(false);
    }
    let status = executor.run_quiet_status(
        &executor.provider().podman(),
        &["untag".into(), "--".into(), tag.into(), tag.into()],
    )?;
    if let Some(error) = executor.connection_lost(status, "Compose Feature image tag") {
        return Err(anyhow::Error::new(error).context(ComposeFeatureError::Tag));
    }
    if !status.success() {
        return Err(ComposeFeatureError::Tag.into());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_reference_grammar_has_no_transport_or_option_escape() {
        for image in [
            "alpine",
            "docker:27-dind",
            "docker:cli",
            "docker",
            "library/docker:cli",
            "localhost:5000/team/tool:1.2",
            "registry.example/team/a__b-c.d:Tag",
            "registry.example/app@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(valid_reference(image), "{image}");
        }
        for image in [
            "",
            "-x",
            "docker://alpine",
            "docker:/alpine",
            "docker:",
            "dir:/tmp/image",
            "oci:archive",
            "oci-archive:image.tar",
            "docker-archive:image.tar",
            "docker-daemon:alpine:latest",
            "containers-storage:alpine",
            "sif:image.sif",
            "alpine\n",
            "alpine\0",
            "a b",
            "a///b",
            "a/../b",
            "a:bad:tag",
            "a@bad",
            "a..b",
            "a.-b",
            "registry:+12/a",
            "registry:0/a",
            "registry:65536/a",
            "☃",
            "a___b",
        ] {
            assert!(!valid_reference(image), "{image:?}");
        }
        let id = "a".repeat(64);
        assert!(!valid_reference(&id));
        for prefix in ["a", "deadbeef", "123456789abc"] {
            assert!(!valid_reference(prefix));
        }
        // No digest length makes an ID lookup or a short digest acceptable.
        for digest in ["abc", "deadbeef", "123456789abc", &id] {
            assert!(!valid_reference(&format!("sha256:{digest}")), "{digest}");
        }
        for digest in ["abc", "deadbeef", &"a".repeat(63)] {
            assert!(!valid_reference(&format!(
                "registry.example/app@sha256:{digest}"
            )));
        }
    }

    #[test]
    fn image_primitives_keep_typed_sources_when_podman_cannot_start() -> Result<()> {
        let provider = crate::provider::Provider::Local {
            podman: "/nonexistent/sshpod-compose-test-podman".into(),
        };
        let executor = Executor::new("local", &provider);
        let reference = ImageReference::parse("alpine")?;
        let error = pull_base_image(&executor, &reference)
            .err()
            .context("missing executable must fail")?;
        assert_eq!(
            error.downcast_ref::<ComposeFeatureError>(),
            Some(&ComposeFeatureError::ImagePull)
        );
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        let error = tag_feature_image(&executor, &"a".repeat(64), "localhost/private:test")
            .err()
            .context("missing executable must fail")?;
        assert_eq!(
            error.downcast_ref::<ComposeFeatureError>(),
            Some(&ComposeFeatureError::Tag)
        );
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        Ok(())
    }

    #[test]
    fn container_image_tolerates_harmless_stderr_beyond_its_stdout_limit() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let output = std::process::Command::new("mktemp").arg("-d").output()?;
        anyhow::ensure!(output.status.success(), "test directory");
        let root = std::path::PathBuf::from(String::from_utf8(output.stdout)?.trim());
        let podman = root.join("podman");
        let image = "b".repeat(64);
        // A login banner or backend warnings precede the valid JSON.
        std::fs::write(
            &podman,
            format!(
                "#!/bin/sh\nhead -c 4096 /dev/zero | tr '\\0' w >&2\nprintf '\"sha256:%s\"\\n' {image}\n"
            ),
        )?;
        std::fs::set_permissions(&podman, std::fs::Permissions::from_mode(0o755))?;
        let executor = Executor::new("local", &crate::provider::Provider::Local { podman });
        let result = container_image(&executor, &"a".repeat(64));
        std::fs::remove_dir_all(&root)?;
        assert_eq!(result?, image);
        Ok(())
    }

    #[test]
    fn identity_requires_full_hex_and_normalizes_the_algorithm_prefix() -> Result<()> {
        let id = "a".repeat(64);
        assert_eq!(image_id(&id)?, id);
        assert_eq!(image_id(&format!("sha256:{id}"))?, id);
        for invalid in ["", "abc", "--privileged", "sha256:", "sha256:wrong"] {
            assert!(image_id(invalid).is_err());
        }
        Ok(())
    }
}
