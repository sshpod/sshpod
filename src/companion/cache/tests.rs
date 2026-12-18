use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    sync::Barrier,
    thread,
};

use anyhow::Result;
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, Mode, mkfifoat};

use crate::{
    companion::release::tests::{BODY, Fixture},
    config::TempDir,
};

use super::*;

fn local(directory: &Path) -> CompanionConfig {
    CompanionConfig {
        release_dir: Some(directory.to_owned()),
        release_base_url: None,
    }
}

#[test]
fn acquires_from_release_directory_and_reverifies_each_hit() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().canonicalize()?;
    let assets = root.join("assets");
    let cache = root.join("cache");
    let fixture = Fixture::new()?;
    fixture.write_to(&assets)?;
    let config = local(&assets);
    let acquired = acquire_at(&config, &cache, fixture.release())?;
    let path = cache.join("sshpod/agent/0.1.3/x86_64-unknown-linux-musl/sshpod-agent");
    assert_eq!(acquired.path, path);
    assert_eq!(fs::read(&path)?, BODY);
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o500);
    for parent in path.ancestors().skip(1).take(5) {
        assert_eq!(fs::metadata(parent)?.permissions().mode() & 0o777, 0o700);
    }
    fs::remove_dir_all(&assets)?;
    assert_eq!(acquire_at(&config, &cache, fixture.release())?.bytes, BODY);

    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    fs::write(&path, b"\x7fELFtampered fixture")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o500))?;
    assert!(acquire_at(&config, &cache, fixture.release()).is_err());
    fixture.write_to(&assets)?;
    assert_eq!(acquire_at(&config, &cache, fixture.release())?.bytes, BODY);
    assert_eq!(fs::read(path)?, BODY);
    Ok(())
}

#[test]
fn refuses_symlinks_and_special_files() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().canonicalize()?;
    let assets = root.join("assets");
    let cache = root.join("cache");
    let fixture = Fixture::new()?;
    fixture.write_to(&assets)?;
    let config = local(&assets);
    if !rustix::process::geteuid().is_root() {
        symlink(&assets, &cache)?;
        assert!(acquire_at(&config, &cache, fixture.release()).is_err());
        fs::remove_file(&cache)?;
    }
    fs::create_dir(&cache)?;
    symlink(&assets, cache.join("sshpod"))?;
    assert!(acquire_at(&config, &cache, fixture.release()).is_err());
    fs::remove_file(cache.join("sshpod"))?;
    let path = acquire_at(&config, &cache, fixture.release())?.path;
    fs::remove_file(&path)?;
    symlink(assets.join(SUMS), &path)?;
    assert!(acquire_at(&config, &cache, fixture.release()).is_err());
    assert!(path.is_symlink());
    fs::remove_file(&path)?;

    #[cfg(target_os = "linux")]
    {
        mkfifoat(CWD, &path, Mode::RUSR)?;
        assert!(acquire_at(&config, &cache, fixture.release()).is_err());
        fs::remove_file(&path)?;
    }

    let original = assets.join("real-sums");
    fs::rename(assets.join(SUMS), &original)?;
    symlink(&original, assets.join(SUMS))?;
    assert!(acquire_at(&config, &cache, fixture.release()).is_err());
    assert!(!path.exists());
    Ok(())
}

#[test]
fn concurrent_publishers_leave_one_complete_file() -> Result<()> {
    let temp = TempDir::new()?;
    let root = temp.path().canonicalize()?;
    let assets = root.join("assets");
    let cache = root.join("cache");
    let fixture = Fixture::new()?;
    fixture.write_to(&assets)?;
    let config = local(&assets);
    let barrier = Barrier::new(8);
    thread::scope(|scope| -> Result<()> {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    acquire_at(&config, &cache, fixture.release())
                })
            })
            .collect();
        for worker in workers {
            assert_eq!(
                worker
                    .join()
                    .ok()
                    .context("cache writer terminated")??
                    .bytes,
                BODY
            );
        }
        Ok(())
    })?;
    let path = acquire_at(&config, &cache, fixture.release())?.path;
    assert_eq!(fs::read(path.as_path())?, BODY);
    assert_eq!(
        fs::read_dir(path.parent().context("cache has no parent")?)?.count(),
        1
    );
    Ok(())
}
