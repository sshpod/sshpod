//! Validate network Git locations before passing them to a provider.

use anyhow::{Result, ensure};

pub(crate) fn validate_network_git_source(source: &str) -> Result<()> {
    let (scheme_or_host, path) = source.split_once(':').unwrap_or_default();
    ensure!(
        is_git_source(source)
            && !source.starts_with('-')
            && !scheme_or_host.eq_ignore_ascii_case("file")
            && (!path.starts_with("//")
                || matches!(scheme_or_host, "http" | "https" | "ssh" | "git"))
            && !source.chars().any(char::is_control)
            && git_repository_path(source).is_some_and(|path| !path.trim_matches('/').is_empty()),
        "SSH workspace bootstrap requires a network Git URL"
    );
    if let Some(authority) = source
        .strip_prefix("https://")
        .or_else(|| source.strip_prefix("http://"))
        .and_then(|rest| rest.split(['/', '?', '#']).next())
    {
        ensure!(
            !authority.contains('@'),
            "use a Git credential helper on the provider or an SSH repository URL; HTTP Git URLs must omit user information"
        );
    }
    Ok(())
}

pub(crate) fn is_git_source(source: &str) -> bool {
    ["https://", "http://", "ssh://", "git://"]
        .iter()
        .any(|prefix| source.starts_with(prefix))
        || source.split_once(':').is_some_and(|(host, path)| {
            !path.is_empty()
                && !path.starts_with(':')
                && !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-'))
        })
}

pub(crate) fn git_repository_path(source: &str) -> Option<&str> {
    let address = source.split(['?', '#']).next()?;
    if let Some((_, rest)) = address.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        return (!authority.is_empty()).then_some(path);
    }
    address.split_once(':').map(|(_, path)| path)
}
