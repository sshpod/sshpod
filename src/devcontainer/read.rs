//! One bounded reader for local configurations, including public parser entry points.
use super::DevContainerError;
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// Both providers read at most 1 MiB, before parsing or recovery classification.
pub(crate) const CONFIG_LIMIT: usize = 1024 * 1024;

pub(crate) fn read_local(path: &Path) -> Result<Vec<u8>, DevContainerError> {
    let failed = |source| DevContainerError::Io {
        path: path.to_path_buf(),
        source,
    };
    // NONBLOCK prevents an exchanged FIFO from blocking open. Inspect the actual
    // descriptor, not a pathname that can be replaced between check and read.
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|error| failed(error.into()))?;
    let file = File::from(fd);
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(failed(io::Error::new(
            io::ErrorKind::InvalidInput,
            "configuration is not a regular file",
        )));
    }
    let mut contents = Vec::new();
    file.take(CONFIG_LIMIT as u64 + 1)
        .read_to_end(&mut contents)
        .map_err(failed)?;
    if contents.len() > CONFIG_LIMIT {
        return Err(failed(io::Error::new(
            io::ErrorKind::InvalidData,
            "the Dev Container configuration exceeds the 1 MiB limit",
        )));
    }
    Ok(contents)
}
