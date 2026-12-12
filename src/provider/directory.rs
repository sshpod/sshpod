use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use super::{Executor, Provider};

#[derive(Debug)]
pub(crate) struct DirectoryContext {
    pub(crate) source: PathBuf,
    pub(crate) selinux_enabled: bool,
    pub(crate) home: Option<PathBuf>,
    pub(crate) passwd_home: Option<PathBuf>,
    pub(crate) comparison_paths: Vec<Option<PathBuf>>,
}

impl Executor {
    pub(crate) fn directory_context(
        &self,
        source: &str,
        comparison_paths: &[&str],
    ) -> Result<DirectoryContext> {
        let source_error = || {
            format!(
                "cannot resolve workspace source {source:?} on provider {:?} to an existing directory; check the source path and permissions",
                self.provider_name()
            )
        };
        if matches!(self.provider(), Provider::Local { .. }) {
            let path = Path::new(source);
            ensure!(path.is_absolute(), "{}", source_error());
            let canonical = path.canonicalize().with_context(source_error)?;
            ensure!(canonical.is_dir(), "{}", source_error());
            if comparison_paths.is_empty() {
                return Ok(DirectoryContext {
                    source: canonical,
                    selinux_enabled: Path::new("/sys/fs/selinux/enforce").exists(),
                    home: None,
                    passwd_home: None,
                    comparison_paths: Vec::new(),
                });
            }
            let home = std::env::var_os("HOME")
                .as_deref()
                .and_then(|home| optional_directory(Path::new(home)));
            // Linux exposes the effective uid through procfs. Other hosts, or
            // hosts without procfs/passwd, retain the HOME-only policy.
            let passwd_home = fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|status| {
                    let uid = status.lines().find_map(|line| {
                        line.strip_prefix("Uid:")?
                            .split_whitespace()
                            .nth(1)?
                            .parse::<u32>()
                            .ok()
                    })?;
                    let passwd = fs::read_to_string("/etc/passwd").ok()?;
                    passwd_home(&passwd, uid).and_then(optional_directory)
                });
            return Ok(DirectoryContext {
                source: canonical,
                selinux_enabled: Path::new("/sys/fs/selinux/enforce").exists(),
                home,
                passwd_home,
                comparison_paths: comparison_paths
                    .iter()
                    .map(|path| comparison_path(Path::new(path)))
                    .collect(),
            });
        }
        let mut args = vec![
            "-c".into(),
            include_str!("directory_context.sh").into(),
            if comparison_paths.is_empty() {
                "sshpod-directory-source"
            } else {
                "sshpod-directory-context"
            }
            .into(),
            source.into(),
        ];
        args.extend(comparison_paths.iter().map(|path| (*path).to_owned()));
        let output = self.run_bytes("/bin/sh", &args)?;
        let count = if comparison_paths.is_empty() {
            1
        } else {
            comparison_paths.len() + 3
        };
        let (paths, selinux_enabled) = decode_context(&output, count)
            .with_context(|| {
                format!(
                    "invalid path-resolution output from provider {:?}; check directory permissions and SSH startup output",
                    self.provider_name()
                )
            })?;
        let mut paths = paths.into_iter();
        let source = paths.next().flatten().with_context(source_error)?;
        Ok(DirectoryContext {
            source,
            selinux_enabled,
            home: paths.next().flatten(),
            passwd_home: paths.next().flatten(),
            comparison_paths: paths.collect(),
        })
    }
}

fn comparison_path(path: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        resolved.push(component);
        // Resolve link prefixes only: ordinary roots may be automounts.
        if fs::symlink_metadata(&resolved).is_ok_and(|metadata| metadata.is_symlink()) {
            resolved = optional_directory(&resolved)?;
        }
    }
    Some(resolved)
}

fn decode_context(output: &[u8], count: usize) -> Result<(Vec<Option<PathBuf>>, bool)> {
    let (paths, enabled) = if let Some(paths) = output.strip_suffix(b"1\0") {
        (paths, true)
    } else {
        (
            output
                .strip_suffix(b"0\0")
                .context("missing or invalid SELinux record")?,
            false,
        )
    };
    Ok((decode_paths(paths, count)?, enabled))
}

fn optional_directory(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    canonical.is_dir().then_some(canonical)
}

fn passwd_home(passwd: &str, uid: u32) -> Option<&Path> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        fields.next()?;
        fields.next()?;
        if fields.next()?.parse::<u32>().ok()? != uid {
            return None;
        }
        fields.next()?;
        fields.next()?;
        Some(Path::new(fields.next()?))
    })
}

fn decode_paths(output: &[u8], count: usize) -> Result<Vec<Option<PathBuf>>> {
    let framed = output
        .strip_suffix(&[0])
        .context("missing final path terminator")?;
    let records = framed.split(|byte| *byte == 0);
    let mut paths = Vec::with_capacity(count);
    for record in records {
        let path = std::str::from_utf8(record).context("path is not UTF-8")?;
        ensure!(paths.len() < count, "too many path records");
        if path.is_empty() {
            paths.push(None);
        } else {
            ensure!(Path::new(path).is_absolute(), "path is not absolute");
            paths.push(Some(PathBuf::from(path)));
        }
    }
    ensure!(paths.len() == count, "missing path records");
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, process::Command};

    struct Directory(PathBuf);

    #[test]
    fn resolves_roots_beneath_a_symlinked_ancestor_on_both_providers() -> Result<()> {
        let temp = Command::new("mktemp").arg("-d").output()?;
        ensure!(temp.status.success(), "mktemp failed");
        let directory =
            Directory(PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?);
        let data = directory.0.join("data/var");
        fs::create_dir_all(&data)?;
        let alias = directory.0.join("var");
        symlink(&data, &alias)?;
        let roots =
            ["lib", "log", "www"].map(|leaf| alias.join(leaf).to_string_lossy().into_owned());
        let roots = roots.iter().map(String::as_str).collect::<Vec<_>>();
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let context = executor.directory_context(&directory.0.to_string_lossy(), &roots)?;
        let expected = ["lib", "log", "www"].map(|leaf| Some(data.join(leaf)));
        assert_eq!(context.comparison_paths, expected);
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                include_str!("directory_context.sh"),
                "sshpod-directory-context",
            ])
            .arg(&directory.0)
            .args(&roots)
            .output()?;
        ensure!(output.status.success(), "probe failed: {output:?}");
        let (paths, _) = decode_context(&output.stdout, 6)?;
        assert_eq!(paths.get(3..), Some(expected.as_slice()));
        Ok(())
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn local_directory_context_canonicalizes_without_trimming() -> Result<()> {
        let temp = Command::new("mktemp").arg("-d").output()?;
        ensure!(temp.status.success(), "mktemp failed");
        let directory =
            Directory(PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?);
        let project = directory.0.join("two words café;$'` \n");
        fs::create_dir(&project)?;
        let alias = directory.0.join("alias");
        symlink(&project, &alias)?;
        let executor = Executor::new(
            "local",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let context = executor.directory_context(
            &format!("{}/./", alias.display()),
            &[
                &alias.to_string_lossy(),
                &directory.0.join("missing").to_string_lossy(),
            ],
        )?;
        assert_eq!(context.source, project.canonicalize()?);
        assert_eq!(
            context.comparison_paths,
            [
                Some(project.canonicalize()?),
                Some(directory.0.join("missing"))
            ]
        );
        assert_eq!(optional_directory(&alias), Some(project.canonicalize()?));
        assert_eq!(optional_directory(Path::new("relative")), None);
        Ok(())
    }

    #[test]
    fn directory_probe_preserves_source_and_home_path_data() -> Result<()> {
        let temp = Command::new("mktemp").arg("-d").output()?;
        ensure!(temp.status.success(), "mktemp failed");
        let directory =
            Directory(PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?);
        let home = directory.0.join("provider home ");
        fs::create_dir(&home)?;
        let home_alias = directory.0.join("home-alias");
        symlink(&home, &home_alias)?;
        // Only id is external; neither realpath nor getent is available.
        let bin = directory.0.join("bin");
        fs::create_dir(&bin)?;
        symlink("/usr/bin/id", bin.join("id"))?;
        for leaf in [
            "two words café;$'` ",
            "trailing\n\n",
            "comma,quote\"slash\\",
        ] {
            let project = home.join(leaf);
            fs::create_dir(&project)?;
            let output = Command::new("/bin/sh")
                .args([
                    "-c",
                    include_str!("directory_context.sh"),
                    "sshpod-directory-context",
                ])
                .arg(&project)
                .arg(&home_alias)
                .arg(directory.0.join("missing"))
                .env("HOME", &home_alias)
                .env("PATH", &bin)
                .output()?;
            ensure!(output.status.success(), "probe failed: {output:?}");
            let (paths, enabled) = decode_context(&output.stdout, 5)?;
            assert_eq!(enabled, Path::new("/sys/fs/selinux/enforce").exists());
            assert_eq!(paths.first(), Some(&Some(project.canonicalize()?)));
            assert_eq!(paths.get(1), Some(&Some(home.canonicalize()?)));
            assert_eq!(paths.get(3), Some(&Some(home.canonicalize()?)));
            assert_eq!(paths.get(4), Some(&Some(directory.0.join("missing"))));
        }
        Ok(())
    }

    #[test]
    fn directory_context_preserves_path_data() -> Result<()> {
        let paths = decode_paths(b"/two words /caf\xc3\xa9/$x;'` \0\0/root\0", 3)?;
        assert_eq!(
            paths,
            [
                Some(PathBuf::from("/two words /café/$x;'` ")),
                None,
                Some(PathBuf::from("/root"))
            ]
        );
        assert_eq!(decode_paths(b"\0\0\0", 3)?, [None, None, None]);
        for invalid in [
            b"/source\0/home\0".as_slice(),
            b"/source\0/home\0/root\0/extra\0",
            b"/source\0/home\0/root",
            b"/source\0/\xff\0/root\0",
            b"/source\0relative\0/root\0",
            b"startup output\n/source\0/home\0/root\0",
        ] {
            assert!(decode_paths(invalid, 3).is_err(), "{invalid:?}");
        }
        Ok(())
    }

    #[test]
    fn selinux_record_is_required_and_keeps_path_framing_strict() -> Result<()> {
        for (record, enabled) in [("0", false), ("1", true)] {
            let bytes = format!("/source \0\0/root\0{record}\0");
            let (paths, actual) = decode_context(bytes.as_bytes(), 3)?;
            assert_eq!(actual, enabled);
            assert_eq!(paths, [Some("/source ".into()), None, Some("/root".into())]);
        }
        for bytes in [
            b"/source\0".as_slice(),
            b"/source\0\0",
            b"/source\0yes\0",
            b"/source\0\xff\0",
            b"/source\0/extra\x000\0",
            b"/source\x001",
            b"/source\0\xff\x000\0",
        ] {
            assert!(decode_context(bytes, 1).is_err(), "{bytes:?}");
        }
        Ok(())
    }

    #[test]
    fn shell_probe_reads_last_passwd_line_without_newline() -> Result<()> {
        let temp = Command::new("mktemp").arg("-d").output()?;
        ensure!(temp.status.success(), "mktemp failed");
        let directory =
            Directory(PathBuf::from(String::from_utf8(temp.stdout)?.trim()).canonicalize()?);
        let uid = Command::new("id").arg("-u").output()?;
        ensure!(uid.status.success(), "id failed");
        let passwd = directory.0.join("passwd");
        fs::write(
            &passwd,
            format!(
                "fixture:x:{}:1::{}:/bin/sh",
                String::from_utf8(uid.stdout)?.trim(),
                directory.0.display()
            ),
        )?;
        let script =
            include_str!("directory_context.sh").replace("/etc/passwd", &passwd.to_string_lossy());
        let output = Command::new("/bin/sh")
            .args(["-c", &script, "sshpod-directory-context"])
            .arg(&directory.0)
            .arg("/home")
            .output()?;
        ensure!(output.status.success(), "probe failed: {output:?}");
        let (paths, _) = decode_context(&output.stdout, 4)?;
        assert_eq!(paths.get(2), Some(&Some(directory.0.canonicalize()?)));
        Ok(())
    }

    #[test]
    fn passwd_home_uses_uid_and_preserves_spaces() {
        let passwd =
            "root:x:0:0:root:/root:/bin/sh\nalice:x:1000:1000::/home/alice smith:/bin/sh\n";
        assert_eq!(
            passwd_home(passwd, 1000),
            Some(Path::new("/home/alice smith"))
        );
        assert_eq!(passwd_home(passwd, 0), Some(Path::new("/root")));
        assert_eq!(passwd_home(passwd, 2000), None);
        assert_eq!(passwd_home("bad:x:1000", 1000), None);
    }
}
