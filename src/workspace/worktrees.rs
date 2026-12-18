//! Writable siblings for a standalone checkout on the conventional mount.

use std::path::{Path, PathBuf};

pub(super) const PARENT_MOUNT: &str =
    "type=tmpfs,destination=/workspaces,tmpfs-mode=1777,tmpfs-size=1G,nosuid,nodev";

pub(super) fn has_workspace_parent(folder: &str, destinations: &[PathBuf]) -> bool {
    let parent = Path::new("/workspaces");
    let Some((checkout, additional)) = destinations.split_first() else {
        return false;
    };
    // Mount our own filesystem, so no chmod/chown can reach a host bind.
    // Leave all explicitly mounted trees alone. The root-owned sticky parent
    // allows any session UID to create siblings without letting it remove
    // entries owned by another UID.
    checkout.parent() == Some(parent)
        && checkout == Path::new(folder)
        && additional
            .iter()
            .all(|path| !path.starts_with(parent) && !parent.starts_with(path))
}
