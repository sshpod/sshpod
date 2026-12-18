use std::{
    env, fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Access, access};

pub(super) fn path() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = super::SESSION_TEST_EXECUTABLE.get() {
        return Ok(path.clone());
    }
    let running = env::current_exe().context("locate sshpod executable")?;
    // Linux can identify the loaded inode even if the installation path was
    // replaced while this process was running.
    let original = if cfg!(target_os = "linux") {
        fs::metadata("/proc/self/exe").or_else(|_| fs::metadata(&running))
    } else {
        fs::metadata(&running)
    }
    .context("identify the running sshpod executable")?;
    let matches = |path: &Path| {
        usable(path) && fs::metadata(path).is_ok_and(|candidate| same_file(&candidate, &original))
    };
    if let Some(invoked) = env::args_os().next().map(PathBuf::from)
        && let Some(candidate) = locate(&invoked)
        && matches(&candidate)
        && text(&candidate).is_ok()
    {
        return Ok(candidate);
    }
    ensure!(
        matches(&running),
        "the running sshpod executable is no longer available at a usable path; restart sshpod after upgrading"
    );
    text(&running)?;
    Ok(running)
}

fn same_file(first: &fs::Metadata, second: &fs::Metadata) -> bool {
    (first.dev(), first.ino()) == (second.dev(), second.ino())
}

pub(super) fn preferred<'a>(recorded: &'a str, current: &'a str) -> &'a str {
    let previous = Path::new(recorded);
    let invoked = Path::new(current);
    // A later invocation through the concrete installation can still use a
    // recorded symlink, provided both paths point to the same executable.
    if recorded != current
        && previous.is_absolute()
        && let Ok(previous_id) = fs::metadata(previous)
        && let Ok(invoked_id) = fs::metadata(invoked)
        && same_file(&previous_id, &invoked_id)
        && fs::canonicalize(previous).is_ok_and(|resolved| resolved != previous)
        && fs::canonicalize(invoked).is_ok_and(|resolved| resolved == invoked)
    {
        recorded
    } else {
        current
    }
}

pub(super) fn locate(invoked: &Path) -> Option<PathBuf> {
    if invoked.is_absolute() || invoked.as_os_str().as_encoded_bytes().contains(&b'/') {
        return std::path::absolute(invoked).ok();
    }
    env::var_os("PATH").and_then(|path| {
        env::split_paths(&path)
            .filter_map(|dir| std::path::absolute(dir.join(invoked)).ok())
            .find(|candidate| usable(candidate))
    })
}

pub(super) fn usable(path: &Path) -> bool {
    path.is_file() && access(path, Access::EXEC_OK).is_ok()
}

pub(super) fn text(path: &Path) -> Result<&str> {
    let path = path.to_str().context("sshpod path must be UTF-8")?;
    ensure!(
        !path.chars().any(char::is_control),
        "sshpod path contains a control character"
    );
    Ok(path)
}
