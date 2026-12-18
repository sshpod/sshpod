use anyhow::{Context, Result, ensure};
use std::path::{Component, Path, PathBuf};

fn safe(target: &str) -> bool {
    if !Path::new(target).is_absolute() {
        return false;
    }
    let mut clean = PathBuf::from("/");
    for component in Path::new(target).components() {
        match component {
            Component::Normal(name) => clean.push(name),
            Component::ParentDir => {
                clean.pop();
            }
            _ => (),
        }
    }
    !["/etc/passwd", "/etc/group"]
        .iter()
        .any(|file| Path::new(file).starts_with(&clean))
}

// A quoted CSV field may contain commas and doubled quotes. Doubled quotes
// can remain encoded: neither representation changes path component boundaries.
fn next_field<'a>(input: &mut &'a str) -> Result<&'a str> {
    let invalid = "cannot verify malformed mount destination during image user lookup";
    if let Some(quoted) = input.strip_prefix('"') {
        let mut scan = quoted;
        loop {
            let (prefix, tail) = scan.split_once('"').context(invalid)?;
            if let Some(next) = tail.strip_prefix('"') {
                scan = next;
                continue;
            }
            *input = if tail.is_empty() {
                tail
            } else {
                tail.strip_prefix(',').context(invalid)?
            };
            return quoted
                .get(..quoted.len() - scan.len() + prefix.len())
                .context(invalid);
        }
    }
    let (field, rest) = input.split_once(',').unwrap_or((input, ""));
    ensure!(!field.contains('"'), "{invalid}");
    *input = rest;
    Ok(field)
}

pub(super) fn check(folder: &str, mounts: &[String]) -> Result<()> {
    ensure!(safe(folder), "workspaceFolder obscures image account files");
    for mount in mounts {
        ensure!(
            !mount.chars().any(char::is_control),
            "cannot verify control characters in mount during image user lookup"
        );
        let mut found = false;
        let mut rest = mount.as_str();
        while !rest.is_empty() {
            let Some((key, value)) = next_field(&mut rest)?.split_once('=') else {
                continue;
            };
            if is_target_key(key) {
                found = true;
                ensure!(
                    safe(value.trim()),
                    "mount destination obscures image account files"
                );
            }
        }
        ensure!(
            found,
            "cannot verify mount destination during image user lookup"
        );
    }
    Ok(())
}

/// Whether a mount field names the destination in the spellings the creation
/// checks accept. A mount that uses another spelling has no destination they
/// can verify, and is refused.
pub(super) fn is_target_key(key: &str) -> bool {
    ["dst", "target", "destination"]
        .iter()
        .any(|name| key.trim().eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_aliases_and_lexically_cleaned_targets() {
        for path in [
            "/",
            "/etc",
            "/x/../etc//passwd",
            "/etc/./group",
            "/../../etc",
        ] {
            assert!(check(path, &[]).is_err());
            assert!(check("/work", &[format!("type=volume,dst={path}")]).is_err());
            assert!(check("/work", &[format!("\"source=a,b\",\"target={path}\"")]).is_err());
        }
        assert!(
            check(
                "/work",
                &[r#"type=bind,"source=/a,""target=/etc","destination=/work""tree"#.into()]
            )
            .is_err()
        );
        assert!(
            check(
                "/work",
                &[r#"type=bind,"source=/a,""target=/etc","destination=/work,tree""#.into()]
            )
            .is_ok()
        );
        assert!(
            check(
                "/etc/project",
                &["type=bind,source=/etc,target=/etc/hosts".into()]
            )
            .is_ok()
        );
    }
}
