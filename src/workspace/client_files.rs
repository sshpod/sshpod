//! Descriptor-relative client reads. No runtime or project configuration is involved.
use std::{
    collections::HashSet,
    fmt,
    fs::File,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, openat, statat};

use crate::{
    config::SecretMapping,
    file_manifest::{MAPPED, MAX_BYTES, MAX_FILES, Payload, basename},
};

#[derive(Debug)]
pub(super) enum ClientFileError {
    Input {
        position: usize,
        name: String,
        source: Box<Self>,
    },
    Path,
    Name,
    Destination,
    Duplicate,
    Count,
    Size,
    Changed,
    Io(io::Error),
}

impl fmt::Display for ClientFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Input { position, name, .. } => {
                return write!(f, "client file argument {position} \"{name}\"");
            }
            Self::Path => "use regular client files without symlinks or parent traversal",
            Self::Name => "invalid client basename (use 1–100 ASCII letters, digits, dots, underscores or hyphens, avoiding reserved names)",
            Self::Destination => "public file path exceeds 4095 bytes; shorten --to or the client basename",
            Self::Duplicate => "client file basenames must be unique",
            Self::Count => "supply between 1 and 64 client files",
            Self::Size => "client files exceed the 1 MiB total limit",
            Self::Changed => "a client file changed length during reading; retry with stable input",
            Self::Io(_) => "cannot open or read a client file; check permissions and avoid symlinks",
        })
    }
}

impl std::error::Error for ClientFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Input { source, .. } => Some(source),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rustix::io::Errno> for ClientFileError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

impl ClientFileError {
    fn at(self, index: usize, path: &Path) -> Self {
        // Bound even invalid basenames and never render parent directories.
        let raw = path.file_name().unwrap_or_default().as_encoded_bytes();
        let mut name: String = raw
            .iter()
            .take(100)
            .flat_map(|b| std::ascii::escape_default(*b))
            .map(char::from)
            .collect();
        if raw.len() > 100 {
            name.push_str("...");
        }
        Self::Input {
            position: index + 1,
            name,
            source: Box::new(self),
        }
    }
}

struct OpenFile {
    name: String,
    file: File,
    length: usize,
}

impl OpenFile {
    fn open(path: &Path) -> Result<Self, ClientFileError> {
        let raw = path.as_os_str().as_encoded_bytes();
        if raw.ends_with(b"/") || raw.ends_with(b"/.") {
            return Err(ClientFileError::Path);
        }
        let mut parts = path.components();
        let Some(Component::Normal(last)) = parts.next_back() else {
            return Err(ClientFileError::Path);
        };
        let name = last
            .to_str()
            .filter(|s| basename(s))
            .ok_or(ClientFileError::Name)?;
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let directory = flags | OFlags::DIRECTORY;
        let mut parent = openat(
            CWD,
            if path.is_absolute() { "/" } else { "." },
            directory,
            Mode::empty(),
        )?;
        for part in parts {
            match part {
                Component::CurDir | Component::RootDir => {}
                Component::Normal(value) => {
                    parent = openat(&parent, value, directory, Mode::empty())?;
                }
                _ => return Err(ClientFileError::Path),
            }
        }
        // Avoid opening a device even briefly. Check the actual descriptor again
        // because the directory entry can be replaced between statat and openat.
        let stat = statat(&parent, last, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(ClientFileError::Path);
        }
        let file = File::from(openat(
            &parent,
            last,
            flags | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
        )?);
        let metadata = file.metadata().map_err(ClientFileError::Io)?;
        if !metadata.is_file() {
            return Err(ClientFileError::Path);
        }
        let length = usize::try_from(metadata.len()).map_err(|_| ClientFileError::Size)?;
        Ok(Self {
            name: name.into(),
            file,
            length,
        })
    }

    fn read(mut self, remaining: &mut usize) -> Result<Payload, ClientFileError> {
        *remaining = remaining
            .checked_sub(self.length)
            .ok_or(ClientFileError::Size)?;
        let mut bytes = vec![0; self.length];
        self.file
            .read_exact(&mut bytes)
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => ClientFileError::Changed,
                _ => ClientFileError::Io(e),
            })?;
        if self.file.read(&mut [0]).map_err(ClientFileError::Io)? != 0 {
            return Err(ClientFileError::Changed);
        }
        Ok(Payload {
            name: self.name,
            bytes,
        })
    }
}

pub(super) struct ClientFiles<'a> {
    opened: Vec<(&'a Path, OpenFile)>,
}

pub(super) fn open<'a>(
    paths: &'a [PathBuf],
    destination: &str,
) -> Result<ClientFiles<'a>, ClientFileError> {
    open_set(paths.iter().map(|path| (path.as_path(), None)), destination)
}

pub(super) fn mapped(mappings: &[SecretMapping]) -> Result<ClientFiles<'_>, ClientFileError> {
    open_set(
        mappings
            .iter()
            .map(|entry| (entry.client.as_path(), Some(entry.to.as_str()))),
        MAPPED,
    )
}

fn open_set<'a>(
    paths: impl ExactSizeIterator<Item = (&'a Path, Option<&'a str>)>,
    destination: &str,
) -> Result<ClientFiles<'a>, ClientFileError> {
    if !(1..=MAX_FILES).contains(&paths.len()) {
        return Err(ClientFileError::Count);
    }
    let mut opened = Vec::with_capacity(paths.len());
    let mut total = 0usize;
    let mut names = HashSet::with_capacity(paths.len());
    for (index, (path, to)) in paths.enumerate() {
        let mut file = OpenFile::open(path).map_err(|error| error.at(index, path))?;
        if let Some(to) = to {
            file.name = SecretMapping::name(to)
                .map_err(|_| ClientFileError::Destination)?
                .into();
        }
        if destination.len() + 1 + file.name.len() > 4095 {
            return Err(ClientFileError::Destination.at(index, path));
        }
        if !names.insert(file.name.clone()) {
            return Err(ClientFileError::Duplicate.at(index, path));
        }
        total = total
            .checked_add(file.length)
            .filter(|&size| size <= MAX_BYTES)
            .ok_or(ClientFileError::Size)?;
        opened.push((path, file));
    }
    Ok(ClientFiles { opened })
}

impl ClientFiles<'_> {
    pub(super) fn load(self) -> Result<Vec<Payload>, ClientFileError> {
        let mut remaining = MAX_BYTES;
        self.opened
            .into_iter()
            .enumerate()
            .map(|(index, (path, file))| {
                file.read(&mut remaining)
                    .map_err(|error| error.at(index, path))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::{fs::symlink, net::UnixListener},
        process::Command,
    };

    use super::*;
    use crate::{config::TempDir, file_manifest::target};

    fn load(paths: &[PathBuf]) -> Result<Vec<Payload>, ClientFileError> {
        open(paths, "/run/secrets/app")?.load()
    }

    #[test]
    fn rejects_ambiguous_paths_and_nonportable_names() {
        for name in [
            "",
            ".",
            "..",
            "α",
            "\u{202e}",
            "a\n",
            "a\0",
            "a b",
            "x/y",
            "a:b",
            ".sshpod-secret-v1-lock",
            "a.sshpod-next-b",
            "*",
            ";",
        ] {
            assert!(!basename(name));
        }
        for path in [
            "",
            "/",
            "a",
            "//s",
            "/a/",
            "/a/../b",
            "/a/./b",
            "/a//b",
            "/.sshpod-state/f",
            "/a/β",
            "/a/\n",
            "/a/\\b",
        ] {
            assert!(!target(path));
        }
        assert!(!target(&format!("/{}/a", "x".repeat(256))));
        assert!(!target(&format!("{}a", "/s".repeat(2048))));
        assert!(target("/run/secrets/.app-1"));
        assert!(basename(".config"));
        assert!(basename(&"a".repeat(100)));
        assert!(!basename(&"a".repeat(101)));
    }

    #[test]
    fn rejects_symlink_components_special_nodes_and_traversal() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path().canonicalize()?;
        fs::create_dir(root.join("dir"))?;
        fs::write(root.join("dir/f"), "")?;
        symlink("dir", root.join("link"))?;
        symlink("dir/f", root.join("file"))?;
        // Some build sandboxes prohibit even local socket creation.
        match UnixListener::bind(root.join("sock")) {
            Ok(_listener) => assert!(load(&[root.join("sock")]).is_err()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(error) => return Err(error.into()),
        }
        assert!(
            Command::new("mkfifo")
                .arg(root.join("fifo"))
                .output()?
                .status
                .success()
        );
        for name in [
            "dir",
            "link/f",
            "file",
            "fifo",
            "dir/../dir/f",
            "dir/f/",
            "dir/f/.",
            "/dev/null",
        ] {
            assert!(load(&[root.join(name)]).is_err(), "{name}");
        }
        fs::write(root.join("f"), "")?;
        assert!(matches!(
            load(&[root.join("f"), root.join("dir/f")]),
            Err(ClientFileError::Input { position: 2, source, .. }) if matches!(*source, ClientFileError::Duplicate)
        ));
        Ok(())
    }

    #[test]
    fn checks_all_lengths_before_read_and_again_during_read() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let root = tmp.path().canonicalize()?;
        let mut paths = Vec::new();
        for n in 0..MAX_FILES {
            let path = root.join(format!("file-{n}"));
            fs::write(&path, "")?;
            paths.push(path);
        }
        let path = root.join("file-0");
        fs::File::create(&path)?.set_len(1 << 20)?;
        assert_eq!(load(&paths)?.len(), 64);
        fs::write(root.join("file-1"), b"a")?;
        assert!(matches!(load(&paths), Err(ClientFileError::Size)));
        paths.push(root.join("other"));
        assert!(matches!(load(&paths), Err(ClientFileError::Count)));
        assert!(load(&[]).is_err());
        for (before, after) in [("aa", "a"), ("a", "aa")] {
            fs::write(&path, before)?;
            let open = OpenFile::open(&path)?;
            fs::write(&path, after)?;
            let mut remaining = MAX_BYTES;
            assert!(matches!(
                open.read(&mut remaining),
                Err(ClientFileError::Changed)
            ));
        }
        fs::write(&path, b"old")?;
        let open = OpenFile::open(&path)?;
        fs::rename(&path, root.join("saved"))?;
        fs::write(&path, b"new")?;
        let mut remaining = 3;
        assert_eq!(open.read(&mut remaining)?.bytes, b"old");
        assert!(matches!(
            OpenFile::open(&path)?.read(&mut remaining),
            Err(ClientFileError::Size)
        ));
        Ok(())
    }
}
