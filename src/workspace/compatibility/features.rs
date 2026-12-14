//! Report the runtime settings local Features declare, read from their
//! manifests without building. The reference, containment, file-type and
//! dependency rules mirror the provider's staging checks; creation still
//! attributes the built image's metadata.

use std::{
    collections::HashSet,
    error::Error,
    ffi::OsStr,
    fs::File,
    io::Read,
    os::fd::OwnedFd,
    path::{Component, Path},
};

use anyhow::Result;
use rustix::{
    fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, openat, statat},
    io::Errno,
};

use crate::devcontainer::feature_metadata::{
    FeatureManifest, FeatureMetadataError, FeatureRuntime, MANIFEST_LIMIT, feature_name,
};
use crate::workspace::features::{LOCK_LIMIT, lock_name, locked_references, validate_reference};

const BENEATH: &str = "local Feature must be beneath .devcontainer";
const REQUIRED: &str = "local Feature requires install.sh and devcontainer-feature.json";
const SPECIAL: &str = "local Feature contains a symlink or special file";
const UNREADABLE: &str = "cannot read devcontainer-feature.json as a regular file";
const UNLISTABLE: &str = "cannot read the local Feature directory";
const DEPENDENCY_DIAGNOSTIC_LIMIT: usize = 32;

/// Every component below the checkout is opened relative to its parent's
/// descriptor without following a symlink, so a path swapped after an
/// earlier check cannot redirect a later open outside the checkout.
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Default)]
pub(crate) struct FeatureReport {
    /// A quoted Feature id with the settings it requests.
    pub(crate) requests: Vec<(String, String)>,
    /// Quoted Features whose metadata is only known after the build.
    pub(crate) unresolved: Vec<String>,
    pub(super) runtime: FeatureRuntime,
}

pub(super) fn inspect(
    project: &crate::workspace::Project,
    unsupported: &mut Vec<String>,
) -> Result<FeatureReport> {
    let mut report = FeatureReport::default();
    let mut requests = Vec::new();
    let root = project.root()?;
    let directory = project.config_directory()?;
    let declarations = &project.config().features.declarations;
    if declarations.is_empty() {
        return Ok(report);
    }
    let locked = read_lockfile(
        Path::new(root),
        Path::new(directory),
        lock_name(project.config_path()),
    )
    .and_then(|bytes| {
        bytes
            .as_deref()
            .map(|data| locked_references(data, declarations.iter().map(|d| d.reference.as_str())))
            .transpose()
    });
    let locked = match locked {
        Ok(references) => references.unwrap_or_default(),
        Err(error) => {
            unsupported.push(error.to_string());
            std::collections::BTreeSet::new()
        }
    };
    let declared: Vec<&str> = declarations.iter().map(|d| d.reference.as_str()).collect();
    // A dependency shared by several Features is reported once.
    let mut undeclared = HashSet::new();
    let mut unresolved = HashSet::new();
    for reference in &declared {
        let shown = feature_name(reference);
        if let Err(error) = validate_reference(reference) {
            unsupported.push(format!("Feature {shown}: {error}"));
            continue;
        }
        if !reference.starts_with("./") {
            report.unresolved.push(shown);
            continue;
        }
        let manifest = read_manifest(Path::new(root), &Path::new(directory).join(reference))
            .map_err(|reason| format!("Feature {shown}: {reason}"))
            .and_then(|bytes| {
                FeatureManifest::parse(reference, &bytes).map_err(|error| describe(&error, &shown))
            });
        let manifest = match manifest {
            Ok(manifest) => manifest,
            Err(reason) => {
                unsupported.push(reason);
                continue;
            }
        };
        let settings: Vec<String> = manifest.request.settings().map(|s| s.to_string()).collect();
        if !settings.is_empty() {
            report.requests.push((shown.clone(), settings.join(", ")));
        }
        for (dependency, error) in manifest.undeclared(&declared) {
            // The builder also verifies that the frozen set was installed.
            if locked.contains(dependency) {
                if unresolved.len() < DEPENDENCY_DIAGNOSTIC_LIMIT
                    && unresolved.insert(dependency.to_owned())
                {
                    report.unresolved.push(feature_name(dependency));
                }
            } else if undeclared.insert(dependency.to_owned())
                && undeclared.len() <= DEPENDENCY_DIAGNOSTIC_LIMIT
            {
                unsupported.push(describe(&error, &shown));
            }
        }
        requests.push(manifest.request);
    }
    if undeclared.len() > DEPENDENCY_DIAGNOSTIC_LIMIT {
        unsupported.push(format!(
            "and {} more undeclared Feature dependencies",
            undeclared.len() - DEPENDENCY_DIAGNOSTIC_LIMIT
        ));
    }
    report.runtime = FeatureRuntime::new(requests);
    Ok(report)
}

fn read_lockfile(root: &Path, directory: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    use anyhow::{Context, ensure};

    let relative = directory
        .strip_prefix(root)
        .context("Feature lockfile directory is outside the checkout")?;
    let mut fd = openat(CWD, root, DIRECTORY, Mode::empty())?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid Feature lockfile directory");
        };
        fd = openat(&fd, name, DIRECTORY, Mode::empty())?;
    }
    let file = match openat(
        &fd,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error).context("cannot open Feature lockfile"),
    };
    ensure!(
        file.metadata()?.is_file(),
        "Feature lockfile must be a regular file"
    );
    let mut bytes = Vec::new();
    file.take(u64::try_from(LOCK_LIMIT + 1)?)
        .read_to_end(&mut bytes)
        .context("cannot read Feature lockfile")?;
    Ok(Some(bytes))
}

/// One line with the typed causes, which the error itself does not repeat.
fn describe(error: &FeatureMetadataError, shown: &str) -> String {
    let mut text = match error {
        FeatureMetadataError::Unsupported { .. }
        | FeatureMetadataError::InvalidType { .. }
        | FeatureMetadataError::InvalidValue { .. }
        | FeatureMetadataError::RemoteEnvironment { .. }
        | FeatureMetadataError::UndeclaredDependency { .. } => error.to_string(),
        _ => format!("Feature {shown}: {error}"),
    };
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn read_manifest(checkout: &Path, feature: &Path) -> Result<Vec<u8>, &'static str> {
    read_opened(&open_feature(checkout, feature)?)
}

/// Open a local Feature directory from the checkout, one component at a
/// time. The first component must be `.devcontainer` and the Feature lies
/// strictly beneath it.
fn open_feature(checkout: &Path, feature: &Path) -> Result<OwnedFd, &'static str> {
    let mut components = Vec::new();
    for component in feature
        .strip_prefix(checkout)
        .map_err(|_| BENEATH)?
        .components()
    {
        match component {
            Component::Normal(name) => components.push(name),
            Component::CurDir => {}
            _ => return Err(BENEATH),
        }
    }
    if components.len() < 2 || components.first().copied() != Some(OsStr::new(".devcontainer")) {
        return Err(BENEATH);
    }
    let last = components.len() - 1;
    let mut directory = openat(
        CWD,
        checkout,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| "cannot open the project checkout")?;
    for (index, name) in components.into_iter().enumerate() {
        directory = match openat(&directory, name, DIRECTORY, Mode::empty()) {
            Ok(next) => next,
            Err(errno) => return Err(refusal(&directory, name, errno, index, last)),
        };
    }
    Ok(directory)
}

/// Name why a component did not open, with the staging check's wording
/// where one applies. The descriptor already refused it; the follow-up
/// `stat` only chooses the message.
fn refusal(
    parent: &OwnedFd,
    name: &OsStr,
    errno: Errno,
    index: usize,
    last: usize,
) -> &'static str {
    if errno == Errno::NOENT {
        return if index == 0 {
            ".devcontainer does not exist"
        } else {
            "local Feature directory does not exist"
        };
    }
    let symlink = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Symlink);
    match (symlink, index == 0 || index == last) {
        (true, true) => "symlinked Feature root",
        (true, false) => BENEATH,
        (false, _) if errno == Errno::NOTDIR => "local Feature path is not a directory",
        (false, _) => "cannot open the local Feature directory",
    }
}

/// Apply the staging checks to an opened Feature directory, then read the
/// manifest through its own descriptor.
fn read_opened(feature: &OwnedFd) -> Result<Vec<u8>, &'static str> {
    // Like staging's `test -f`, presence follows a symlink; the walk then
    // refuses one, so only the message differs.
    let present = |name: &str| {
        statat(feature, name, AtFlags::empty())
            .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
    };
    if !present("install.sh") || !present("devcontainer-feature.json") {
        return Err(REQUIRED);
    }
    refuse_special_files(feature)?;
    // The tree can still change after the walk: a symlink fails to open and
    // a FIFO opens without blocking, then fails the type check.
    let file = File::from(
        openat(
            feature,
            "devcontainer-feature.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| UNREADABLE)?,
    );
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(UNREADABLE);
    }
    let mut bytes = Vec::new();
    file.take(u64::try_from(MANIFEST_LIMIT + 1).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    Ok(bytes)
}

/// Staging copies only directories and regular files, so the same tree
/// fails here. Directories are kept on an explicit stack: a hostile tree's
/// depth must not exhaust the call stack.
fn refuse_special_files(feature: &OwnedFd) -> Result<(), &'static str> {
    let mut pending = vec![feature.try_clone().map_err(|_| UNLISTABLE)?];
    while let Some(directory) = pending.pop() {
        for entry in Dir::read_from(&directory).map_err(|_| UNLISTABLE)? {
            let entry = entry.map_err(|_| UNLISTABLE)?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let stat =
                statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| UNLISTABLE)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::RegularFile => {}
                FileType::Directory => pending
                    .push(openat(&directory, name, DIRECTORY, Mode::empty()).map_err(|_| SPECIAL)?),
                _ => return Err(SPECIAL),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::symlink,
        path::{Path, PathBuf},
    };

    use anyhow::{Error, Result};

    use super::{open_feature, read_manifest, read_opened};
    use crate::config::TempDir;

    const INSIDE: &[u8] = br#"{"init":true}"#;

    fn feature(parent: &Path, manifest: &[u8]) -> Result<PathBuf> {
        let tool = parent.join("tool");
        fs::create_dir_all(&tool)?;
        fs::write(tool.join("install.sh"), "#!/bin/sh\n")?;
        fs::write(tool.join("devcontainer-feature.json"), manifest)?;
        Ok(tool)
    }

    /// A checkout with `.devcontainer/tool` and an outside `tool` whose
    /// manifest must never be read.
    fn checkout(temp: &TempDir) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let checkout = temp.path().join("checkout");
        let inside = feature(&checkout.join(".devcontainer"), INSIDE)?;
        let outside = feature(&temp.path().join("outside"), br#"{"capAdd":["NET_RAW"]}"#)?;
        Ok((checkout, inside, outside))
    }

    #[test]
    fn a_feature_directory_swapped_for_a_symlink_after_opening_is_never_followed() -> Result<()> {
        let temp = TempDir::new()?;
        let (checkout, inside, outside) = checkout(&temp)?;
        let opened = open_feature(&checkout, &inside).map_err(Error::msg)?;
        // The swap lands between validation and the manifest open.
        fs::rename(&inside, checkout.join(".devcontainer/moved"))?;
        symlink(&outside, &inside)?;
        assert_eq!(read_opened(&opened).map_err(Error::msg)?, INSIDE);
        assert_eq!(
            read_manifest(&checkout, &inside),
            Err("symlinked Feature root")
        );
        Ok(())
    }

    #[test]
    fn a_devcontainer_directory_swapped_for_a_symlink_is_never_followed() -> Result<()> {
        let temp = TempDir::new()?;
        let (checkout, inside, outside) = checkout(&temp)?;
        let opened = open_feature(&checkout, &inside).map_err(Error::msg)?;
        let devcontainer = checkout.join(".devcontainer");
        fs::rename(&devcontainer, checkout.join("moved"))?;
        symlink(outside.parent().unwrap_or(&outside), &devcontainer)?;
        assert_eq!(read_opened(&opened).map_err(Error::msg)?, INSIDE);
        assert_eq!(
            read_manifest(&checkout, &inside),
            Err("symlinked Feature root")
        );
        Ok(())
    }

    #[test]
    fn a_symlinked_intermediate_directory_is_refused() -> Result<()> {
        let temp = TempDir::new()?;
        let (checkout, _, outside) = checkout(&temp)?;
        let link = checkout.join(".devcontainer/link");
        symlink(outside.parent().unwrap_or(&outside), &link)?;
        assert_eq!(
            read_manifest(&checkout, &link.join("tool")),
            Err("local Feature must be beneath .devcontainer")
        );
        Ok(())
    }

    #[test]
    fn missing_directories_are_reported_as_absent() -> Result<()> {
        let temp = TempDir::new()?;
        let (checkout, inside, _) = checkout(&temp)?;
        let devcontainer = checkout.join(".devcontainer");
        assert_eq!(
            read_manifest(&checkout, &devcontainer.join("other")),
            Err("local Feature directory does not exist")
        );
        fs::remove_dir_all(&devcontainer)?;
        assert_eq!(
            read_manifest(&checkout, &inside),
            Err(".devcontainer does not exist")
        );
        for outside in [checkout.clone(), checkout.join("other/tool")] {
            assert_eq!(
                read_manifest(&checkout, &outside),
                Err("local Feature must be beneath .devcontainer")
            );
        }
        Ok(())
    }

    #[test]
    fn a_nested_symlink_or_special_file_is_refused_like_staging() -> Result<()> {
        let temp = TempDir::new()?;
        let (checkout, inside, outside) = checkout(&temp)?;
        let nested = inside.join("lib/deep");
        fs::create_dir_all(&nested)?;
        fs::write(nested.join("helper.sh"), "")?;
        assert_eq!(
            read_manifest(&checkout, &inside).map_err(Error::msg)?,
            INSIDE
        );
        symlink(outside.join("install.sh"), nested.join("link.sh"))?;
        assert_eq!(
            read_manifest(&checkout, &inside),
            Err("local Feature contains a symlink or special file")
        );
        Ok(())
    }
}
