//! The provider directories a target's project is read from.
//!
//! A Git target's checkout is the trusted anchor. A workspace subdirectory
//! below it is resolved on the provider one component at a time; every
//! directory reached must stay strictly inside the physical checkout and
//! outside its Git metadata, and the final directory must equal the one
//! recorded when the target was bound, so a retargeted link is refused
//! rather than followed.

use std::fmt;

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::{InvalidSubdir, WorkspaceSubdir},
    provider::Executor,
};

const RESOLVE_SCRIPT: &str = include_str!("source_subdir.sh");

/// The workspace subdirectory, or the configuration read from it, could not
/// be verified on the provider. `status` reports it beside the container
/// instead of failing; a transport failure stays [`crate::provider::ProviderUnavailable`].
#[derive(Debug)]
pub(super) struct UnverifiedSubdir(String);

impl UnverifiedSubdir {
    pub(super) const fn new(message: String) -> Self {
        Self(message)
    }
}

impl fmt::Display for UnverifiedSubdir {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for UnverifiedSubdir {}

/// The provider directory holding a target's source: the clone of a Git
/// target, or the configured source directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CheckoutRoot(String);

impl CheckoutRoot {
    pub(super) const fn new(path: String) -> Self {
        Self(path)
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn into_string(self) -> String {
        self.0
    }
}

/// The directory used for configuration discovery, `${localWorkspaceFolder}`,
/// host hooks, and the default workspace mount.
#[derive(Clone, Debug)]
pub(super) struct WorkspaceRoot {
    path: String,
    subdir: Option<Subdir>,
}

#[derive(Clone, Debug)]
struct Subdir {
    checkout: CheckoutRoot,
    selector: WorkspaceSubdir,
    physical: WorkspaceSubdir,
}

impl WorkspaceRoot {
    pub(super) fn checkout(root: CheckoutRoot) -> Self {
        Self {
            path: root.0,
            subdir: None,
        }
    }

    /// Resolve `selector` below `checkout`. `recorded` is the physical
    /// directory saved when the target was bound; a new binding has none yet.
    pub(super) fn resolve(
        executor: &Executor,
        checkout: CheckoutRoot,
        selector: Option<&WorkspaceSubdir>,
        recorded: Option<&WorkspaceSubdir>,
    ) -> Result<Self> {
        let Some(selector) = selector else {
            return Ok(Self::checkout(checkout));
        };
        let (anchor, physical) = resolve_physical(executor, &checkout, selector)?;
        if let Some(recorded) = recorded {
            ensure_unchanged(selector, recorded, &physical)?;
        }
        Ok(Self {
            path: format!("{anchor}/{physical}"),
            subdir: Some(Subdir {
                checkout,
                selector: selector.clone(),
                physical,
            }),
        })
    }

    pub(super) fn path(&self) -> &str {
        &self.path
    }

    pub(super) fn physical_subdir(&self) -> Option<&WorkspaceSubdir> {
        self.subdir.as_ref().map(|subdir| &subdir.physical)
    }

    pub(super) const fn is_subdir(&self) -> bool {
        self.subdir.is_some()
    }

    /// Host commands may change the checkout, so the subdirectory must still
    /// lead to the directory the project was read from.
    pub(super) fn reverify(&self, executor: &Executor) -> Result<()> {
        let Some(subdir) = &self.subdir else {
            return Ok(());
        };
        let (anchor, physical) = resolve_physical(executor, &subdir.checkout, &subdir.selector)?;
        ensure_unchanged(&subdir.selector, &subdir.physical, &physical)?;
        if self.path != format!("{anchor}/{physical}") {
            return Err(UnverifiedSubdir::new(
                "the physical workspace root changed during this operation; restore the checkout on the provider".to_owned(),
            )
            .into());
        }
        Ok(())
    }
}

/// One provider call resolves every component; paths and components are
/// separate arguments, quoted by the executor.
fn resolve_physical(
    executor: &Executor,
    checkout: &CheckoutRoot,
    selector: &WorkspaceSubdir,
) -> Result<(String, WorkspaceSubdir)> {
    let mut args = Vec::with_capacity(4 + selector.components().count());
    args.extend([
        "-c".to_owned(),
        RESOLVE_SCRIPT.to_owned(),
        "sshpod-subdir".to_owned(),
        checkout.as_str().to_owned(),
    ]);
    args.extend(selector.components().map(str::to_owned));
    let context = || {
        UnverifiedSubdir::new(format!(
            "could not use workspace subdirectory {:?} of the checkout on provider {:?}",
            selector.as_str(),
            executor.provider_name()
        ))
    };
    let output = executor.run_bytes("/bin/sh", &args).with_context(context)?;
    interpret(checkout.as_str(), &output).with_context(context)
}

fn ensure_unchanged(
    selector: &WorkspaceSubdir,
    recorded: &WorkspaceSubdir,
    physical: &WorkspaceSubdir,
) -> Result<()> {
    if physical != recorded {
        return Err(UnverifiedSubdir::new(format!(
            "workspace subdirectory {:?} now leads to {:?} in the checkout, but it led to {:?} when the workspace was created; a symbolic link inside the checkout changed. Restore the link on the provider to its recorded destination",
            selector.as_str(),
            physical.as_str(),
            recorded.as_str()
        ))
        .into());
    }
    Ok(())
}

/// Intermediate paths are checked on the provider; only the physical anchor
/// and final path are returned, so output does not grow with selector depth.
fn interpret(checkout: &str, output: &[u8]) -> Result<(String, WorkspaceSubdir)> {
    let records = records(output)?;
    match records.as_slice() {
        ["link"] => bail!(
            "the managed checkout {checkout} is a symbolic link; restore the original checkout directory at this path on the provider, removing the replacement link after preserving any work"
        ),
        ["absent"] => bail!(
            "the managed checkout {checkout} is missing or not a directory; restore the checkout directory on the provider"
        ),
        ["missing", prefix] => bail!(
            "{prefix:?} is not a directory in the checkout; select an existing directory with --subdir"
        ),
        ["outside"] => bail!("a workspace subdirectory component resolves outside the checkout"),
        ["root"] => {
            bail!("a workspace subdirectory component resolves to the checkout root itself")
        }
        ["git"] => {
            bail!("a workspace subdirectory component resolves into the Git metadata directory")
        }
        ["control"] => bail!("its physical path contains control characters"),
        ["long"] => bail!(
            "the physical subdirectory path is longer than the supported 1024-byte selector limit"
        ),
        [anchor, physical] => {
            canonical_absolute(anchor).context("invalid checkout anchor")?;
            ensure!(
                anchor.rsplit('/').next() == checkout.rsplit('/').next(),
                "the provider entered {anchor:?}, which is not the expected checkout directory"
            );
            canonical_absolute(physical).context("invalid workspace subdirectory")?;
            Ok(((*anchor).to_owned(), contained(anchor, physical)?))
        }
        _ => bail!("the provider returned an invalid number of directory records"),
    }
}

/// Decode one bounded NUL-framed absolute path without trimming whitespace.
pub(super) fn absolute_path(output: &[u8]) -> Result<String> {
    let records = records(output)?;
    let [path] = records.as_slice() else {
        bail!("the provider returned an invalid number of path records");
    };
    canonical_absolute(path)?;
    Ok((*path).to_owned())
}

/// A complete absolute path in the one form `pwd -P` prints: no empty, `.`,
/// or `..` component and no trailing separator. Whitespace is path data and
/// is never trimmed.
pub(super) fn canonical_absolute(path: &str) -> Result<()> {
    let relative = path
        .strip_prefix('/')
        .with_context(|| format!("the provider returned the non-absolute path {path:?}"))?;
    ensure!(
        relative.is_empty()
            || relative
                .split('/')
                .all(|component| !matches!(component, "" | "." | "..")),
        "the provider returned the noncanonical path {path:?}"
    );
    Ok(())
}

fn records(output: &[u8]) -> Result<Vec<&str>> {
    let body = output
        .strip_suffix(b"\0")
        .context("the provider returned a record that is not NUL-terminated")?;
    body.split(|byte| *byte == 0)
        .map(|record| {
            ensure!(!record.is_empty(), "the provider returned an empty record");
            std::str::from_utf8(record)
                .context("the provider returned a path that is not valid UTF-8")
        })
        .collect()
}

/// A physical directory strictly below the checkout, in canonical form and
/// outside Git metadata.
fn contained(checkout: &str, physical: &str) -> Result<WorkspaceSubdir> {
    ensure!(
        physical != checkout,
        "it is the checkout root itself; select a directory below it"
    );
    let relative = physical
        .strip_prefix(checkout)
        .and_then(|rest| rest.strip_prefix('/'))
        .with_context(|| format!("it resolves to {physical:?}, outside the checkout"))?;
    WorkspaceSubdir::try_from(relative.to_owned()).map_err(|error| match error {
        InvalidSubdir::GitComponent => {
            anyhow::anyhow!("it resolves into the Git metadata directory of the checkout")
        }
        InvalidSubdir::TooLong => {
            anyhow::anyhow!("the physical subdirectory path is longer than the supported 1024-byte selector limit")
        }
        InvalidSubdir::ControlCharacter => {
            anyhow::anyhow!("its physical path contains control characters")
        }
        _ => anyhow::anyhow!("the provider returned the noncanonical path {physical:?}"),
    })
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};

    use super::{WorkspaceSubdir, canonical_absolute, contained, ensure_unchanged, interpret};

    const CHECKOUT: &str = "/home/dev/.local/share/sshpod/workspaces/api-vm.0123";

    fn subdir(value: &str) -> Result<WorkspaceSubdir> {
        Ok(WorkspaceSubdir::try_from(value.to_owned())?)
    }

    fn output(records: &[&str]) -> Vec<u8> {
        records
            .iter()
            .flat_map(|record| record.bytes().chain([0]))
            .collect()
    }

    fn failure(records: &[u8]) -> Result<String> {
        let error = interpret(CHECKOUT, records)
            .err()
            .context("resolution must fail")?;
        Ok(format!("{error:#}"))
    }

    #[test]
    fn accepts_physical_ancestors_and_only_the_final_record() -> Result<()> {
        let anchor = "/physical/workspaces/api-vm.0123";
        let (actual, resolved) =
            interpret(CHECKOUT, &output(&[anchor, &format!("{anchor}/svc/api")]))?;
        assert_eq!(actual, anchor);
        assert_eq!(resolved.as_str(), "svc/api");
        Ok(())
    }

    #[test]
    fn rejects_invalid_records_and_reports_physical_limits() -> Result<()> {
        for (records, message) in [
            (output(&["link"]), "is a symbolic link"),
            (output(&["absent"]), "restore the checkout"),
            (output(&["missing", "services/api"]), "is not a directory"),
            (output(&["outside"]), "outside the checkout"),
            (output(&["git"]), "Git metadata"),
            (output(&["long"]), "1024-byte selector limit"),
            (
                output(&[CHECKOUT, &format!("{CHECKOUT}/{}", "a".repeat(1025))]),
                "1024-byte selector limit",
            ),
            (output(&[CHECKOUT, "/etc"]), "outside the checkout"),
            (
                output(&[CHECKOUT, &format!("{CHECKOUT}//api")]),
                "noncanonical",
            ),
            (
                output(&[CHECKOUT, &format!("{CHECKOUT}/a\nb")]),
                "control characters",
            ),
            (output(&[CHECKOUT, ""]), "empty record"),
            (vec![255, 0], "not valid UTF-8"),
            (vec![], "not NUL-terminated"),
            (output(&[CHECKOUT]), "invalid number"),
        ] {
            let found = failure(&records)?;
            assert!(found.contains(message), "{message}: {found}");
        }
        assert_eq!(super::absolute_path(b"/home/start \0")?, "/home/start ");
        assert_eq!(super::absolute_path(b"/\0")?, "/");
        assert!(super::absolute_path(b"relative\0").is_err());
        Ok(())
    }

    #[test]
    fn records_must_be_complete_canonical_absolute_paths() -> Result<()> {
        for path in ["/", "/home/dev", "/home/ dev /x ", "/home/.../..x/.y"] {
            canonical_absolute(path)?;
        }
        for path in [
            "",
            "home/dev",
            " /home/dev",
            "/home/dev/",
            "//home",
            "/home//dev",
            "/home/./dev",
            "/home/../dev",
            "/home/dev/.",
            "/home/dev/..",
        ] {
            assert!(canonical_absolute(path).is_err(), "{path:?}");
            assert!(super::absolute_path(&output(&[path])).is_err(), "{path:?}");
        }
        let physical = |anchor: &str| format!("{anchor}/services/api");
        for anchor in [
            "/home/dev/../dev/api-vm.0123",
            "/home//dev/api-vm.0123",
            "/home/./api-vm.0123",
            "/home/dev/api-vm.0123/",
            "home/dev/api-vm.0123",
        ] {
            let found = failure(&output(&[anchor, &physical(anchor)]))?;
            assert!(
                found.contains("invalid checkout anchor"),
                "{anchor}: {found}"
            );
        }
        // Entering the checkout must land on its own leaf, not on whatever a
        // replacement link led to.
        for anchor in ["/home/dev/moved", "/home/dev/api-vm.0123 ", "/"] {
            let found = failure(&output(&[anchor, &physical(anchor)]))?;
            assert!(
                found.contains("not the expected checkout directory"),
                "{anchor}: {found}"
            );
        }
        let anchor = "/home/dev/api-vm.0123";
        for (path, message) in [
            (format!("{anchor}/services/./api"), "noncanonical"),
            (format!("{anchor}/services/../api"), "noncanonical"),
            (format!("{anchor}/services/api/"), "noncanonical"),
            (format!("{anchor}/services/ api "), ""),
        ] {
            let result = interpret(CHECKOUT, &output(&[anchor, &path]));
            if message.is_empty() {
                assert_eq!(result?.1.as_str(), "services/ api ");
            } else {
                let found = format!("{:#}", result.err().context("must fail")?);
                assert!(found.contains(message), "{path}: {found}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_changed_physical_directory_is_refused() -> Result<()> {
        let selector = subdir("services/api")?;
        ensure_unchanged(&selector, &subdir("svc/api")?, &subdir("svc/api")?)?;
        let error = ensure_unchanged(&selector, &subdir("svc/api")?, &subdir("old/api")?)
            .err()
            .context("a retargeted link must be refused")?;
        assert!(
            error.to_string().contains("now leads to \"old/api\""),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn containment_compares_whole_components() -> Result<()> {
        assert!(contained(CHECKOUT, &format!("{CHECKOUT}x/api")).is_err());
        assert_eq!(
            contained(CHECKOUT, &format!("{CHECKOUT}/-leading/a,b:c\"d"))?.as_str(),
            "-leading/a,b:c\"d"
        );
        Ok(())
    }
}
