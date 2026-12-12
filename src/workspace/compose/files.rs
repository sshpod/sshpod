//! Locate and read the provider-side Compose files a configuration lists.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rustix::fs::OFlags;
use sha2::{Digest, Sha256};

use crate::{
    podman::compose_deadline,
    provider::{Executor, Provider, probe::ProbeOutput},
};

use super::{
    super::join_path,
    document::{self, Declared},
};

pub(super) const MAX_FILES: usize = 16;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 4 * MAX_FILE_BYTES;
/// The checkout record and one record per entry, each path up to the 4096
/// bytes of a Linux `PATH_MAX`, with room for the kind, size, and separators.
const RESOLUTION_LIMIT: usize = (MAX_FILES + 1) * (4096 + 64);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(60);

/// The listed files in merge order. Duplicates keep their positions, and each
/// canonical path is read and validated once.
pub(super) struct ComposeFiles {
    root: String,
    entries: Vec<Entry>,
    documents: Vec<Document>,
}

struct Entry {
    path: String,
    document: usize,
}

struct Document {
    contents: String,
    digest: [u8; 32],
    declared: Declared,
}

#[derive(Debug, Eq, PartialEq)]
enum Located {
    Missing,
    Unresolved,
    Other(String),
    File(String, u64),
}

impl ComposeFiles {
    /// Entries are relative to the configuration `directory` and must resolve
    /// within the checkout `root`. Count and size limits apply to every
    /// occurrence: the reported sizes are checked before any file is read, and
    /// the bytes actually read are checked again as they arrive.
    pub(super) fn read(
        executor: &Executor,
        root: &str,
        directory: &str,
        listed: &[String],
    ) -> Result<Self> {
        if let Some(problem) = super::file_count_problem(listed.len()) {
            bail!("{problem}");
        }
        let labels = listed
            .iter()
            .enumerate()
            .map(|(index, entry)| format!("dockerComposeFile[{index}] {entry:?}"))
            .collect::<Vec<_>>();
        // A NUL cannot reach a process argument, and other control characters
        // would reach provider commands; both fail here with the escaped entry.
        for (label, entry) in labels.iter().zip(listed) {
            ensure!(
                !entry.chars().any(char::is_control),
                "{label}: contains control characters"
            );
        }
        let paths = listed
            .iter()
            .map(|entry| join_path(directory, entry))
            .collect::<Vec<_>>();
        let (root, located) = match executor.provider() {
            Provider::Local { .. } => locate_local(root, &paths, &labels)?,
            Provider::Ssh { .. } => locate_remote(executor, root, &paths, &labels)?,
        };
        let accepted = accept(&root, labels.iter().zip(located))?;
        let mut files = Self::new(root, accepted.len());
        let mut remaining = MAX_TOTAL_BYTES;
        for (label, path) in accepted {
            files.load(label, path, &mut remaining, |path, limit| {
                read_file(executor, path, limit)
            })?;
        }
        Ok(files)
    }

    fn new(root: String, entries: usize) -> Self {
        Self {
            root,
            entries: Vec::with_capacity(entries),
            documents: Vec::new(),
        }
    }

    /// Append one occurrence, reading its file unless an earlier entry did.
    /// Every occurrence is charged against `remaining`, and a read stops one
    /// byte past what the per-file or aggregate limit allows.
    fn load(
        &mut self,
        label: &str,
        path: String,
        remaining: &mut usize,
        read: impl FnOnce(&str, usize) -> Result<Vec<u8>>,
    ) -> Result<()> {
        if let Some(seen) = self.entries.iter().find(|entry| entry.path == path) {
            let document = seen.document;
            let size = self
                .documents
                .get(document)
                .context("missing Compose document")?
                .contents
                .len();
            charge(remaining, size, label)?;
            self.entries.push(Entry { path, document });
            return Ok(());
        }
        let bytes = read(&path, MAX_FILE_BYTES.min(*remaining) + 1)
            .with_context(|| format!("{label}: could not read the file"))?;
        ensure!(
            bytes.len() <= MAX_FILE_BYTES,
            "{label}: exceeds the 1 MiB limit"
        );
        charge(remaining, bytes.len(), label)?;
        let contents =
            String::from_utf8(bytes).map_err(|_| anyhow!("{label}: file is not valid UTF-8"))?;
        let declared =
            document::validate(&contents).map_err(|problem| anyhow!("{label}: {problem}"))?;
        self.documents.push(Document {
            digest: Sha256::digest(&contents).into(),
            contents,
            declared,
        });
        self.entries.push(Entry {
            path,
            document: self.documents.len() - 1,
        });
        Ok(())
    }

    /// Canonical paths in merge order.
    pub(super) fn paths(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// The contents and declared services of the only entry, which keep the
    /// single-file fingerprint.
    pub(super) fn single(&self) -> Option<(&str, &Declared)> {
        match self.entries.as_slice() {
            [entry] => self
                .documents
                .get(entry.document)
                .map(|document| (document.contents.as_str(), &document.declared)),
            _ => None,
        }
    }

    /// Position, path relative to the checkout, and content digest of every entry.
    pub(super) fn fingerprint_entries(&self) -> Result<Vec<(usize, &str, [u8; 32])>> {
        self.entries
            .iter()
            .enumerate()
            .map(|(position, entry)| {
                let relative = Path::new(&entry.path)
                    .strip_prefix(&self.root)
                    .ok()
                    .and_then(Path::to_str)
                    .context("Compose file left the workspace checkout")?;
                let document = self
                    .documents
                    .get(entry.document)
                    .context("missing Compose document")?;
                Ok((position, relative, document.digest))
            })
            .collect()
    }
}

fn accept<'a>(
    root: &str,
    located: impl Iterator<Item = (&'a String, Located)>,
) -> Result<Vec<(&'a str, String)>> {
    let mut remaining = MAX_TOTAL_BYTES;
    let mut accepted = Vec::new();
    for (label, located) in located {
        let (path, size) = match located {
            Located::Missing => bail!("{label}: file does not exist"),
            Located::Unresolved => bail!("{label}: could not resolve the path on the provider"),
            Located::Other(path) => (path, None),
            Located::File(path, size) => (path, Some(size)),
        };
        ensure!(
            !path.chars().any(char::is_control),
            "{label}: resolved path contains control characters"
        );
        ensure!(
            contained(root, &path),
            "{label}: must resolve to a file within the workspace checkout"
        );
        let size = size.with_context(|| format!("{label}: must be a regular file"))?;
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        ensure!(size <= MAX_FILE_BYTES, "{label}: exceeds the 1 MiB limit");
        charge(&mut remaining, size, label)?;
        accepted.push((label.as_str(), path));
    }
    Ok(accepted)
}

/// Charge one occurrence; the error names the entry that crossed the limit.
fn charge(remaining: &mut usize, size: usize, label: &str) -> Result<()> {
    *remaining = remaining.checked_sub(size).with_context(|| {
        format!("{label}: dockerComposeFile entries exceed the 4 MiB limit in total")
    })?;
    Ok(())
}

fn contained(root: &str, path: &str) -> bool {
    Path::new(path).is_absolute() && Path::new(path).starts_with(root) && path != root
}

/// An absolute path without `.`, `..`, empty, or trailing components, as
/// `realpath` prints one. `Path::starts_with` compares components, so it can
/// only decide containment for canonical paths.
fn canonical_form(path: &str) -> bool {
    let mut components = Path::new(path).components();
    components.next() == Some(Component::RootDir)
        && components.all(|component| matches!(component, Component::Normal(_)))
        && Path::new(path)
            .components()
            .collect::<PathBuf>()
            .as_os_str()
            == path
}

/// Resolution and sizes come from path metadata; no listed file is opened.
fn locate_local(root: &str, paths: &[String], labels: &[String]) -> Result<(String, Vec<Located>)> {
    let root = utf8(fs::canonicalize(root).context("resolve the workspace checkout")?)
        .context("the workspace checkout path is not UTF-8")?;
    let located = paths
        .iter()
        .zip(labels)
        .map(|(path, label)| {
            // As on SSH, only real absence is missing; a file used as a
            // directory or a denied search is a path that cannot be resolved.
            let canonical = match fs::canonicalize(path) {
                Ok(canonical) => canonical,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Located::Missing),
                Err(_) => return Ok(Located::Unresolved),
            };
            let metadata = fs::metadata(&canonical)
                .with_context(|| format!("{label}: could not inspect the file"))?;
            let canonical =
                utf8(canonical).with_context(|| format!("{label}: resolved path is not UTF-8"))?;
            Ok(if metadata.is_file() {
                Located::File(canonical, metadata.len())
            } else {
                Located::Other(canonical)
            })
        })
        .collect::<Result<_>>()?;
    Ok((root, located))
}

fn utf8(path: PathBuf) -> Option<String> {
    path.into_os_string().into_string().ok()
}

/// One provider call resolves the checkout and every entry.
fn locate_remote(
    executor: &Executor,
    root: &str,
    paths: &[String],
    labels: &[String],
) -> Result<(String, Vec<Located>)> {
    let mut args = Vec::with_capacity(paths.len() + 4);
    args.extend([
        "-c".to_owned(),
        include_str!("files.sh").to_owned(),
        "sshpod-compose-files".to_owned(),
        root.to_owned(),
    ]);
    args.extend(paths.iter().cloned());
    let output = capture(
        executor,
        "/bin/sh",
        &args,
        RESOLUTION_LIMIT,
        "Compose file resolution",
    )?;
    decode_located(&output, labels).with_context(|| {
        format!(
            "invalid Compose path-resolution output from provider {:?}",
            executor.provider_name()
        )
    })
}

fn decode_located(output: &[u8], labels: &[String]) -> Result<(String, Vec<Located>)> {
    let framed = output
        .strip_suffix(&[0])
        .context("missing final record terminator")?;
    let mut records = framed.split(|byte| *byte == 0);
    let root = records
        .next()
        .and_then(|root| std::str::from_utf8(root).ok())
        .filter(|root| canonical_form(root))
        .context("the checkout path is not a canonical UTF-8 path")?;
    let records = records.collect::<Vec<_>>();
    let (entries, remainder) = records.as_chunks::<3>();
    ensure!(
        remainder.is_empty() && entries.len() == labels.len(),
        "unexpected number of records"
    );
    let located = entries
        .iter()
        .zip(labels)
        .map(|(record, label)| decode_record(record, label))
        .collect::<Result<_>>()?;
    Ok((root.to_owned(), located))
}

fn decode_record([kind, path, size]: &[&[u8]; 3], label: &str) -> Result<Located> {
    let canonical = || -> Result<String> {
        let path = std::str::from_utf8(path)
            .map_err(|_| anyhow!("{label}: resolved path is not UTF-8"))?;
        ensure!(
            canonical_form(path),
            "{label}: resolved path is not canonical"
        );
        Ok(path.to_owned())
    };
    Ok(match (*kind, path.is_empty(), size.is_empty()) {
        (b"missing", true, true) => Located::Missing,
        (b"error", true, true) => Located::Unresolved,
        (b"other", false, true) => Located::Other(canonical()?),
        (b"file", false, false) => {
            let path = canonical()?;
            let size = std::str::from_utf8(size)
                .ok()
                .filter(|size| size.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|size| size.parse().ok())
                .with_context(|| format!("{label}: invalid file size"))?;
            Located::File(path, size)
        }
        _ => bail!("{label}: invalid record"),
    })
}

fn read_file(executor: &Executor, path: &str, limit: usize) -> Result<Vec<u8>> {
    match executor.provider() {
        Provider::Local { .. } => read_local(path, limit),
        Provider::Ssh { .. } => capture(
            executor,
            "head",
            &["-c".into(), limit.to_string(), "--".into(), path.into()],
            limit,
            "Compose file read",
        ),
    }
}

/// Opening a FIFO or device for reading can wait for a writer, so the file is
/// opened without blocking and the opened descriptor is checked before any read.
fn read_local(path: &str, limit: usize) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(i32::try_from(OFlags::NONBLOCK.bits())?)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "not a regular file");
    let mut bytes = Vec::new();
    File::take(file, u64::try_from(limit)?).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Run a read-only provider command with a deadline. Failures name the
/// operation and exit status only: helper diagnostics can quote repository
/// paths.
fn capture(
    executor: &Executor,
    program: &str,
    args: &[String],
    limit: usize,
    operation: &str,
) -> Result<Vec<u8>> {
    let provider = executor.provider_name();
    let timeout = compose_deadline(PROVIDER_TIMEOUT);
    match executor.timed_capture_in(None, program, args, limit, timeout, operation)? {
        ProbeOutput::Completed(status, stdout, _) if status.success() => Ok(stdout),
        ProbeOutput::Completed(status, ..) => {
            if let Some(lost) = executor.connection_lost(status, operation) {
                return Err(lost.into());
            }
            bail!("{operation} failed on provider {provider:?} ({status})")
        }
        ProbeOutput::Exceeded(_) => {
            bail!("{operation} on provider {provider:?} returned more than {limit} bytes")
        }
        ProbeOutput::TimedOut(..) => Err(io::Error::from(ErrorKind::TimedOut)).with_context(|| {
            format!(
                "{operation} on provider {provider:?} did not finish within {} seconds",
                timeout.as_secs()
            )
        }),
        ProbeOutput::Matched => bail!("{operation} stopped before its output was complete"),
    }
}

#[cfg(test)]
mod tests;
