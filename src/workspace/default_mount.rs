//! Policy for the generated standalone workspace bind mount.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::provider::{DirectoryContext, Executor};

const EXACT_ROOTS: &[&str] = &[
    "/",
    "/home",
    "/var",
    "/var/home",
    "/tmp",
    "/var/tmp",
    "/opt",
    "/srv",
    "/mnt",
    "/media",
    "/run/media",
    "/root",
    "/var/roothome",
];
const TREE_ROOTS: &[&str] = &[
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/usr",
    "/etc",
    "/boot",
    "/dev",
    "/proc",
    "/sys",
    "/run",
    "/ostree",
    "/sysroot",
    "/var/lib",
    "/var/log",
    "/var/cache",
    "/var/spool",
    "/nix",
    "/gnu",
    "/snap",
    "/efi",
];

pub(super) struct DefaultMountSource {
    canonical: PathBuf,
    pub(super) selinux_enabled: bool,
}

impl DefaultMountSource {
    pub(super) fn resolve(executor: &Executor, source: &str) -> Result<Self> {
        let context = executor.directory_context(source, &[])?;
        Ok(Self {
            canonical: context.source,
            selinux_enabled: context.selinux_enabled,
        })
    }

    pub(super) fn validate(executor: &Executor, source: &str) -> Result<Self> {
        let roots = EXACT_ROOTS
            .iter()
            .chain(TREE_ROOTS)
            .copied()
            .collect::<Vec<_>>();
        let context = executor.directory_context(source, &roots)?;
        // initializeCommand already runs trusted host code. This planning-time
        // guard prevents accidental relabeling, not concurrent path replacement.
        validate_default_mount_source(context, executor.provider_name())
    }

    pub(super) fn ensure_source(&self, verified: &str) -> Result<()> {
        ensure!(
            self.canonical == Path::new(verified),
            "the physical workspace root changed during mount planning; restore the checkout on the provider"
        );
        Ok(())
    }

    pub(super) fn mount(&self, target: &str) -> Result<String> {
        let source = self
            .canonical
            .to_str()
            .context("workspace source path is not UTF-8")?;
        ensure!(
            !source.contains(','),
            "workspace source paths containing commas are not supported yet"
        );
        ensure!(
            !source.chars().any(char::is_control),
            "workspace source paths must not contain control characters; use a different checkout path"
        );
        ensure!(
            !source.contains('"'),
            "default workspace mount paths must not contain double quotes; use a different checkout path"
        );
        ensure!(
            !target.contains(','),
            "workspaceFolder must not contain commas"
        );
        ensure!(
            !target.contains('"'),
            "workspaceFolder must not contain double quotes"
        );
        ensure!(
            !target.chars().any(char::is_control),
            "workspaceFolder must not contain control characters"
        );
        Ok(format!(
            "type=bind,source={source},target={target},relabel=shared"
        ))
    }
}

fn validate_default_mount_source(
    context: DirectoryContext,
    provider: &str,
) -> Result<DefaultMountSource> {
    if !context.selinux_enabled {
        return Ok(DefaultMountSource {
            canonical: context.source,
            selinux_enabled: false,
        });
    }
    let path = &context.source;
    let display_path = path
        .to_str()
        .context("workspace source path is not UTF-8")?;
    ensure!(
        context.comparison_paths.len() == EXACT_ROOTS.len() + TREE_ROOTS.len(),
        "invalid number of workspace source comparison paths"
    );
    if context
        .home
        .iter()
        .chain(&context.passwd_home)
        .any(|home| home.starts_with(path))
    {
        bail!(
            "refusing to relabel workspace source {display_path:?} on provider {provider:?}: it is a home, system, or top-level directory; move the project into a subdirectory, or set workspaceMount explicitly"
        );
    }
    let media_alias = EXACT_ROOTS
        .iter()
        .zip(&context.comparison_paths)
        .find_map(|(root, alias)| (*root == "/run/media").then_some(alias.as_deref()))
        .flatten();
    for ((root, tree), canonical) in EXACT_ROOTS
        .iter()
        .map(|root| (*root, false))
        .chain(TREE_ROOTS.iter().map(|root| (*root, true)))
        .zip(&context.comparison_paths)
    {
        for comparison in std::iter::once(Path::new(root)).chain(canonical.as_deref()) {
            if comparison != path && comparison.starts_with(path) {
                bail!(
                    "refusing to relabel workspace source {display_path:?} on provider {provider:?}: it is a home, system, or top-level directory; move the project into a subdirectory, or set workspaceMount explicitly"
                );
            }
            if tree {
                let beneath_home = context.home.iter().chain(&context.passwd_home).any(|home| {
                    home != comparison
                        && home.starts_with(comparison)
                        && path != home
                        && path.starts_with(home)
                        && !EXACT_ROOTS
                            .iter()
                            .chain(TREE_ROOTS)
                            .any(|root| home == Path::new(root))
                        && !context
                            .comparison_paths
                            .iter()
                            .flatten()
                            .any(|root| home == root)
                });
                // Removable media has home-like roots, not /run's system-tree semantics.
                let beneath_media = root == "/run"
                    && std::iter::once(Path::new("/run/media"))
                        .chain(media_alias)
                        .any(|media| path.starts_with(media));
                ensure!(
                    beneath_home || beneath_media || !path.starts_with(comparison),
                    "refusing to relabel workspace source {display_path:?} on provider {provider:?}: it is inside the system directory {root:?}; move the project outside that directory, or set workspaceMount explicitly"
                );
            } else {
                let home_root = matches!(root, "/home" | "/var/home" | "/run/media")
                    && path.parent() == Some(comparison);
                ensure!(
                    path != comparison && !home_root,
                    "refusing to relabel workspace source {display_path:?} on provider {provider:?}: it is a home, system, or top-level directory; move the project into a subdirectory, or set workspaceMount explicitly"
                );
            }
        }
    }
    Ok(DefaultMountSource {
        canonical: context.source,
        selinux_enabled: context.selinux_enabled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Provider;
    use std::{fs, os::unix::fs::symlink, process::Command};

    fn context(source: &str) -> DirectoryContext {
        DirectoryContext {
            source: source.into(),
            selinux_enabled: true,
            home: Some("/home/alice".into()),
            passwd_home: Some("/home/alice".into()),
            comparison_paths: vec![None; EXACT_ROOTS.len() + TREE_ROOTS.len()],
        }
    }

    fn validate(source: &str) -> Result<DefaultMountSource> {
        validate_default_mount_source(context(source), "fixture")
    }

    #[test]
    fn disabled_selinux_skips_relabel_policy_without_changing_mounts() -> Result<()> {
        for path in [
            "/home/bob",
            "/home/alice",
            "/usr/local/src/p",
            "/run/media/alice",
        ] {
            let mut facts = context(path);
            facts.selinux_enabled = false;
            let source = validate_default_mount_source(facts, "fixture")?;
            assert_eq!(
                source.mount("/workspace")?,
                format!("type=bind,source={path},target=/workspace,relabel=shared")
            );
            assert!(validate(path).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn removable_media_is_carved_out_of_run_system_tree() {
        for (path, allowed) in [
            ("/run/media", false),
            ("/run/media/alice", false),
            ("/run/media/alice/disk/p", true),
            ("/run/user/1000/p", false),
            ("/data/run/media/alice", false),
            ("/data/run/media/alice/disk/p", true),
            ("/data/run/user/1000/p", false),
        ] {
            let mut facts = context(path);
            for (root, alias) in EXACT_ROOTS
                .iter()
                .chain(TREE_ROOTS)
                .zip(&mut facts.comparison_paths)
            {
                *alias = match *root {
                    "/run" => Some("/data/run".into()),
                    "/run/media" | "/media" => Some("/data/run/media".into()),
                    _ => None,
                };
            }
            assert_eq!(
                validate_default_mount_source(facts, "fixture").is_ok(),
                allowed,
                "{path}"
            );
        }
    }

    #[test]
    fn home_exemption_requires_a_home_strictly_inside_the_matching_tree() {
        for source in [
            "/usr",
            "/usr/local/project",
            "/etc/project",
            "/var/lib/project",
        ] {
            for passwd in [false, true] {
                let mut facts = context(source);
                if passwd {
                    facts.passwd_home = Some("/".into());
                } else {
                    facts.home = Some("/".into());
                }
                assert!(
                    validate_default_mount_source(facts, "fixture").is_err(),
                    "{source}"
                );
            }
        }
        for (home, source, allowed) in [
            ("/var/lib", "/var/lib/x", false),
            ("/var/lib/builder", "/var/lib/builder/project", true),
            ("/var/lib/builder", "/usr/local/project", false),
        ] {
            let mut facts = context(source);
            facts.home = Some(home.into());
            facts.passwd_home = Some(home.into());
            assert_eq!(
                validate_default_mount_source(facts, "fixture").is_ok(),
                allowed,
                "{home}: {source}"
            );
        }
    }

    #[test]
    fn rejects_protected_default_sources() -> Result<()> {
        for path in [
            "/",
            "/home",
            "/home/alice",
            "/home/bob",
            "/var",
            "/var/home",
            "/var/home/bob",
            "/tmp",
            "/var/tmp",
            "/opt",
            "/srv",
            "/mnt",
            "/media",
            "/root",
            "/var/roothome",
        ] {
            let error = validate(path)
                .err()
                .context("protected directory accepted")?;
            assert_eq!(
                error.to_string(),
                format!(
                    "refusing to relabel workspace source {path:?} on provider \"fixture\": it is a home, system, or top-level directory; move the project into a subdirectory, or set workspaceMount explicitly"
                )
            );
        }
        for path in [
            "/bin",
            "/bin/tool",
            "/sbin/tool",
            "/lib/module",
            "/lib64/module",
            "/usr",
            "/usr/local/project",
            "/etc/project",
            "/boot/project",
            "/dev/project",
            "/proc/project",
            "/sys/project",
            "/run/project",
            "/ostree/project",
            "/sysroot/project",
            "/var/lib/project",
            "/var/log/project",
            "/var/cache/project",
            "/var/spool/project",
            "/nix/project",
            "/gnu/project",
            "/snap/project",
            "/efi/project",
        ] {
            let error = validate(path).err().context("system tree accepted")?;
            assert!(
                error
                    .to_string()
                    .contains("it is inside the system directory"),
                "{path}: {error}"
            );
        }
        Ok(())
    }

    #[test]
    fn allows_project_subdirectories() -> Result<()> {
        for path in [
            "/home/alice/project",
            "/home/bob/project",
            "/var/home/alice/project",
            "/var/projects",
            "/tmp/project",
            "/var/tmp/project",
            "/opt/project",
            "/srv/project",
            "/mnt/project",
            "/media/project",
            "/root/project",
            "/var/roothome/project",
            "/home-alice",
            "/usr-project",
            "/var/library",
            "/nixos",
            "/gnutools",
            "/snapshots",
            "/efivar",
        ] {
            assert_eq!(validate(path)?.canonical, Path::new(path));
        }
        Ok(())
    }

    #[test]
    fn protects_home_ancestors_and_passwd_home_despite_spoofed_home() -> Result<()> {
        for home in [
            "/root",
            "/var/roothome",
            "/srv/accounts/alice",
            "/var/lib/builder",
        ] {
            for ancestor in Path::new(home).ancestors() {
                let mut facts = context("/unused");
                facts.source = ancestor.into();
                facts.home = Some("/tmp/spoofed-home".into());
                facts.passwd_home = Some(home.into());
                assert!(validate_default_mount_source(facts, "fixture").is_err());
            }
            let mut facts = context(&format!("{home}/project"));
            facts.home = Some(home.into());
            facts.passwd_home = Some(home.into());
            validate_default_mount_source(facts, "fixture")?;
            let mut facts = context(&format!("{home}/project"));
            facts.passwd_home = Some(home.into());
            validate_default_mount_source(facts, "fixture")?;
        }
        let mut facts = context("/srv/custom-home");
        facts.home = Some("/srv/custom-home".into());
        facts.passwd_home = None;
        assert!(validate_default_mount_source(facts, "fixture").is_err());
        Ok(())
    }

    #[test]
    fn aliases_keep_exact_and_tree_semantics() {
        for (source, allowed) in [
            ("/disk", false),
            ("/data/state", false),
            ("/data/state/sibling", true),
            ("/disk/homes", false),
            ("/disk/homes/bob", false),
            ("/disk/homes/bob/project", true),
            ("/disk/root-home", false),
            ("/disk/root-home/project", true),
            ("/disk/system", false),
            ("/disk/system/project", false),
            ("/disk/system-other", true),
            ("/data/var/lib/x", false),
            ("/data/var/log", false),
            ("/data/var/www/x", true),
        ] {
            let mut facts = context(source);
            for (root, alias) in EXACT_ROOTS
                .iter()
                .chain(TREE_ROOTS)
                .zip(&mut facts.comparison_paths)
            {
                *alias = match *root {
                    "/home" => Some("/disk/homes".into()),
                    "/root" => Some("/disk/root-home".into()),
                    "/usr" => Some("/disk/system".into()),
                    "/var/cache" => Some("/data/state/cache".into()),
                    "/var/lib" => Some("/data/var/lib".into()),
                    "/var" => Some("/data/var".into()),
                    "/var/log" => Some("/data/var/log".into()),
                    _ => None,
                };
            }
            assert_eq!(
                validate_default_mount_source(facts, "fixture").is_ok(),
                allowed,
                "{source}"
            );
        }
    }

    struct Directory(PathBuf);

    impl Directory {
        fn new() -> Result<Self> {
            let output = Command::new("mktemp").arg("-d").output()?;
            ensure!(output.status.success(), "mktemp failed");
            Ok(Self(PathBuf::from(
                String::from_utf8(output.stdout)?.trim(),
            )))
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn canonicalizes_source_and_home_aliases() -> Result<()> {
        let directory = Directory::new()?;
        let home = directory.0.join("var/home");
        fs::create_dir_all(home.join("alice/project"))?;
        symlink(&home, directory.0.join("home"))?;
        let executor = Executor::new(
            "fixture",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let roots = EXACT_ROOTS
            .iter()
            .chain(TREE_ROOTS)
            .copied()
            .collect::<Vec<_>>();
        for (suffix, allowed) in [
            ("", false),
            ("/alice", false),
            ("/alice/project/../project///", true),
        ] {
            let source = format!("{}/home{suffix}", directory.0.display());
            let mut facts = executor.directory_context(&source, &roots)?;
            facts.selinux_enabled = true;
            facts.home = Some(directory.0.join("home/alice").canonicalize()?);
            facts.passwd_home = facts.home.clone();
            let alias = facts
                .comparison_paths
                .iter_mut()
                .zip(&roots)
                .find(|(_, root)| **root == "/home")
                .context("home comparison missing")?;
            *alias.0 = Some(home.canonicalize()?);
            let result = validate_default_mount_source(facts, "fixture");
            assert_eq!(result.is_ok(), allowed, "{source}");
            if let Ok(source) = result {
                assert_eq!(source.canonical, home.join("alice/project").canonicalize()?);
            }
        }
        symlink("/", directory.0.join("protected"))?;
        let mut facts =
            executor.directory_context(&directory.0.join("protected").to_string_lossy(), &roots)?;
        facts.selinux_enabled = true;
        assert!(validate_default_mount_source(facts, "fixture").is_err());
        for path in ["missing", "file"] {
            if path == "file" {
                fs::write(directory.0.join(path), "")?;
            }
            let error =
                DefaultMountSource::resolve(&executor, &directory.0.join(path).to_string_lossy())
                    .err()
                    .context("invalid source accepted")?;
            assert!(error.to_string().contains("to an existing directory"));
        }
        assert!(DefaultMountSource::resolve(&executor, "relative").is_err());
        Ok(())
    }

    #[test]
    fn rejects_commas_after_source_resolution() -> Result<()> {
        let directory = Directory::new()?;
        let comma = directory.0.join("project,other=value");
        fs::create_dir(&comma)?;
        let alias = directory.0.join("innocent");
        symlink(&comma, &alias)?;
        let executor = Executor::new(
            "fixture",
            &Provider::Local {
                podman: "unused".into(),
            },
        );
        let error = DefaultMountSource::resolve(&executor, &alias.to_string_lossy())?
            .mount("/workspace")
            .err()
            .context("comma accepted")?;
        assert_eq!(
            error.to_string(),
            "workspace source paths containing commas are not supported yet"
        );
        Ok(())
    }

    #[test]
    fn rejects_csv_characters_in_generated_source() -> Result<()> {
        for path in [
            "/project,ro",
            "/project\"quoted",
            "/project\n",
            "/project\r",
            "/project\t",
            "/project\0",
            "/project\u{7f}",
        ] {
            assert!(validate(path)?.mount("/workspace").is_err(), "{path:?}");
        }
        assert_eq!(
            validate("/project café;$x '\\ ")?.mount("/work\\ space")?,
            "type=bind,source=/project café;$x '\\ ,target=/work\\ space,relabel=shared"
        );
        Ok(())
    }
}
