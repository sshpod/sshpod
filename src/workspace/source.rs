//! Resolve workspace sources and prepare provider-managed Git checkouts.
//! Reuse a checkout only when it is the expected repository and location.

use std::{
    env, fs,
    io::ErrorKind,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::{Config, InvalidSubdir, WorkspaceSubdir, WorkspaceTarget},
    naming::{self, sanitize},
    provider::{
        Executor, Provider, ProviderUnavailable, git_repository_path, is_git_source,
        validate_network_git_source,
    },
};

use super::{ResolvedTarget, container, plan::hex_digest, root::CheckoutRoot};
use sha2::{Digest, Sha256};

const MAX_NAME_BYTES: usize = 255;

/// A saved binding without a recorded checkout that derives, or has already
/// claimed, the same legacy checkout directory as another binding.
#[derive(Clone, Debug)]
pub(super) struct CheckoutRival {
    workspace: String,
    provider_name: String,
    provider: Provider,
    container_name: Option<String>,
    compose: bool,
    claimed: bool,
}

impl CheckoutRival {
    fn name_record(&self) -> container::NameRecord<'_> {
        container::NameRecord {
            recorded: self.container_name.as_deref(),
            compose: self.compose,
        }
    }
}

/// Several legacy bindings share one checkout directory and their containers
/// do not show which of them owns it.
#[derive(Debug)]
pub(super) struct AmbiguousCheckout(String);

impl std::fmt::Display for AmbiguousCheckout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AmbiguousCheckout {}

pub(super) struct Checkout {
    pub(super) root: CheckoutRoot,
    leaf: Option<String>,
    token: Option<crate::config::CheckoutToken>,
}

impl Checkout {
    fn source(target: &ResolvedTarget) -> Self {
        Self {
            root: CheckoutRoot::new(target.source.clone()),
            leaf: None,
            token: None,
        }
    }

    pub(super) fn token(&self) -> Option<&crate::config::CheckoutToken> {
        self.token.as_ref()
    }

    /// Record the resolved leaf and any new publication receipt.
    pub(super) fn record(&self, binding: &mut WorkspaceTarget) -> bool {
        if let Some(token) = &self.token {
            binding.checkout_token = Some(token.clone());
        }
        match &self.leaf {
            Some(leaf) if binding.checkout.is_none() => {
                binding.checkout = Some(leaf.clone());
                true
            }
            _ => self.token.is_some(),
        }
    }
}

/// Git sources on either provider are cloned into a managed checkout.
pub(super) fn uses_checkout(provider: &Provider, source: &str) -> bool {
    match provider {
        Provider::Local { .. } | Provider::Ssh { .. } => is_git_source(source),
    }
}

pub(super) fn checkout_rivals(
    config: &Config,
    workspace: &str,
    provider_name: &str,
    provider: &Provider,
    binding: &WorkspaceTarget,
) -> Vec<CheckoutRival> {
    if binding.checkout.is_some() || !uses_checkout(provider, &binding.source) {
        return Vec::new();
    }
    let leaf = naming::legacy_checkout_leaf(workspace, provider_name);
    let mut rivals = Vec::new();
    for (other_workspace, entry) in &config.workspaces {
        for (other_provider, other) in &entry.targets {
            let Some(transport) = config.provider(other_provider) else {
                continue;
            };
            let same = other_workspace == workspace && other_provider == provider_name;
            if same || !uses_checkout(transport, &other.source) {
                continue;
            }
            let claimed = other.checkout.as_deref() == Some(leaf.as_str());
            let derived = other.checkout.is_none()
                && naming::legacy_checkout_leaf(other_workspace, other_provider) == leaf;
            if claimed || derived {
                rivals.push(CheckoutRival {
                    workspace: other_workspace.clone(),
                    provider_name: other_provider.clone(),
                    provider: transport.clone(),
                    container_name: other.container_name.clone(),
                    compose: other.compose.is_some(),
                    claimed,
                });
            }
        }
    }
    rivals
}

/// Interpret the positional source without changing existing named targets.
pub(crate) fn source_input(
    positional: String,
    name: Option<&str>,
    repo: Option<String>,
) -> Result<(String, Option<String>)> {
    if !is_git_source(&positional) {
        ensure!(name.is_none(), "--name requires a positional Git URL");
        return Ok((positional, repo));
    }
    ensure!(repo.is_none(), "use either a positional Git URL or --repo");
    validate_network_git_source(&positional)?;
    let workspace = if let Some(name) = name {
        name.to_owned()
    } else {
        let path = git_repository_path(&positional).context("missing Git repository path")?;
        let leaf = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        sanitize(leaf.strip_suffix(".git").unwrap_or(leaf))
    };
    Ok((workspace, Some(positional)))
}

pub(super) fn infer_source(provider: &Provider, current_directory: &Path) -> Result<String> {
    match provider {
        Provider::Local { .. } => {
            let canonical = current_directory.canonicalize().with_context(|| {
                format!(
                    "failed to resolve current directory {}",
                    current_directory.display()
                )
            })?;
            // A lossy path could select a different checkout before discovery.
            Ok(canonical
                .to_str()
                .context(
                    "the current directory path is not valid UTF-8; sshpod requires UTF-8 paths",
                )?
                .to_owned())
        }
        Provider::Ssh { .. } => {
            let output = Command::new("git")
                .current_dir(current_directory)
                .args(["config", "--get", "remote.origin.url"])
                .stdin(Stdio::null())
                .output()
                .context("could not execute git to discover the workspace origin")?;
            ensure!(
                output.status.success(),
                "cannot infer an SSH workspace source: current directory has no Git origin; use --repo <URL> to clone a repository on the provider"
            );
            let source = String::from_utf8(output.stdout)
                .context("Git origin URL is not valid UTF-8")?
                .trim()
                .to_owned();
            validate_network_git_source(&source)?;
            Ok(source)
        }
    }
}

/// Where `directory` sits below the top level of its local Git checkout, so
/// `check` can show the `--subdir` an SSH target of this project needs, or
/// why no selector can name it. Best-effort: outside a Git checkout, at its
/// top level, or without Git, there is nothing to show.
pub(super) fn local_checkout_subdir(
    directory: &Path,
) -> Option<Result<WorkspaceSubdir, InvalidSubdir>> {
    let output = Command::new("git")
        .current_dir(directory)
        .args(["rev-parse", "--show-prefix"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    checkout_prefix(&output.stdout)
}

/// Interpret `git rev-parse --show-prefix`: empty at the top level, else the
/// directory with one trailing slash and Git's newline.
fn checkout_prefix(output: &[u8]) -> Option<Result<WorkspaceSubdir, InvalidSubdir>> {
    let prefix = std::str::from_utf8(output).ok()?;
    let prefix = prefix.strip_suffix('\n').unwrap_or(prefix);
    (!prefix.is_empty()).then(|| WorkspaceSubdir::from_argument(prefix))
}

/// Managed checkouts live here, relative to the provider account home.
pub(crate) const CHECKOUT_PARENT: &str = ".local/share/sshpod/workspaces";

/// A recorded Git checkout without a subdirectory can resolve its login-relative
/// root in the same bounded call that reads its saved configuration. Legacy
/// names and subdirectories still go through full ownership and root resolution.
pub(super) fn session_checkout(target: &ResolvedTarget) -> Option<String> {
    (matches!(target.provider, Provider::Ssh { .. })
        && uses_checkout(&target.provider, &target.source)
        && target.subdir.is_none())
    .then(|| {
        target
            .checkout
            .as_ref()
            .map(|leaf| format!("{CHECKOUT_PARENT}/{leaf}"))
    })
    .flatten()
}

pub(super) fn checkout_path(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<CheckoutRoot> {
    Ok(resolve_checkout(executor, workspace, target)?.root)
}

/// Resolve the physical local home without depending on the caller's cwd.
pub(super) fn local_checkout_home() -> Result<String> {
    let home = env::var("HOME")
        .context("managed local Git checkouts require HOME to be set and valid UTF-8")?;
    let home = Path::new(&home);
    ensure!(
        home.is_absolute(),
        "HOME must be an absolute directory for managed local Git checkouts"
    );
    let home = home
        .canonicalize()
        .context("could not resolve the HOME directory for managed local Git checkouts")?;
    ensure!(
        home.is_dir() && home != Path::new("/"),
        "HOME must resolve to a directory below / for managed local Git checkouts"
    );
    Ok(home
        .to_str()
        .context("the physical HOME path is not valid UTF-8")?
        .to_owned())
}

/// Check each managed component below the physical home before use.
/// Publication and purge still verify ownership and directory identity.
fn local_checkout(home: &str, leaf: &str) -> Result<String> {
    let mut path = Path::new(home).to_path_buf();
    for component in CHECKOUT_PARENT.split('/').chain(std::iter::once(leaf)) {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(info) => ensure!(
                info.is_dir(),
                "local checkout path {} is a symbolic link or not a directory",
                path.display()
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not inspect local checkout path {}", path.display())
                });
            }
        }
    }
    Ok(format!("{home}/{CHECKOUT_PARENT}/{leaf}"))
}

pub(super) fn resolve_checkout(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
) -> Result<Checkout> {
    if !uses_checkout(&target.provider, &target.source) {
        return Ok(Checkout::source(target));
    }
    let leaf = checkout_leaf(executor, workspace, target)?;
    let path = match target.provider {
        Provider::Local { .. } => local_checkout(&local_checkout_home()?, &leaf)?,
        Provider::Ssh { .. } => {
            // The sentinel preserves pwd's trailing newline and whitespace.
            let output = executor.run_bytes(
                "/bin/sh",
                &[
                    "-c".into(),
                    "path=$(pwd -P && printf '.') || exit; printf '%s\\0' \"${path%??}\"".into(),
                    "sshpod-start-directory".into(),
                ],
            )?;
            let home = super::root::absolute_path(&output)?;
            format!("{home}/{CHECKOUT_PARENT}/{leaf}")
        }
    };
    Ok(Checkout {
        root: CheckoutRoot::new(path),
        leaf: Some(leaf),
        token: None,
    })
}

/// A legacy binding keeps its legacy leaf, so its mounts and fingerprint stay
/// stable even when the directory must be cloned again. When other saved
/// legacy bindings derive the same leaf, the one with a container keeps it.
fn checkout_leaf(executor: &Executor, workspace: &str, target: &ResolvedTarget) -> Result<String> {
    if let Some(leaf) = &target.checkout {
        return Ok(leaf.clone());
    }
    let provider = &target.provider_name;
    let legacy = naming::legacy_checkout_leaf(workspace, provider);
    let rivals = &target.checkout_rivals;
    if rivals.is_empty() {
        return Ok(legacy);
    }
    if rivals.iter().any(|rival| rival.claimed) {
        return naming::hashed_checkout_leaf(workspace, provider);
    }
    // The operated target keeps its strict errors; a rival only answers
    // whether it owns a container.
    let own = container::resolve(executor, workspace, target.name_record())?
        .current
        .is_some();
    let location = checkout_location(&target.provider);
    let mut owners = usize::from(own);
    let mut unreachable: Vec<&str> = Vec::new();
    for rival in rivals {
        let rival_provider = rival.provider_name.as_str();
        if unreachable.contains(&rival_provider) {
            continue;
        }
        let executor = Executor::new(rival_provider, &rival.provider);
        match container::owns_container(&executor, &rival.workspace, rival.name_record()) {
            Ok(owned) => owners += usize::from(owned),
            // Reporting the rival's transport failure would blame the target.
            Err(error) if error.is::<ProviderUnavailable>() => unreachable.push(rival_provider),
            Err(error) => {
                return Err(error.context(format!(
                    "could not check whether workspace {:?} on provider {rival_provider:?}, which shares the {location} checkout {legacy}, has a container",
                    rival.workspace
                )));
            }
        }
    }
    match (own, owners) {
        (true, 1) if unreachable.is_empty() => Ok(legacy),
        (false, 1) if unreachable.is_empty() => naming::hashed_checkout_leaf(workspace, provider),
        _ => Err(ambiguous_checkout(workspace, target, &legacy, owners, &unreachable).into()),
    }
}

fn ambiguous_checkout(
    workspace: &str,
    target: &ResolvedTarget,
    legacy: &str,
    owners: usize,
    unreachable: &[&str],
) -> AmbiguousCheckout {
    let names = std::iter::once((workspace, target.provider_name.as_str()))
        .chain(
            target
                .checkout_rivals
                .iter()
                .map(|rival| (rival.workspace.as_str(), rival.provider_name.as_str())),
        )
        .map(|(name, provider)| format!("{name:?} on provider {provider:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let found = if owners > 1 {
        "more than one of them has a container"
    } else if unreachable.is_empty() {
        "none of them has a container"
    } else {
        "not all of them could be checked for a container"
    };
    let notes = if unreachable.is_empty() {
        String::new()
    } else {
        let providers = unreachable
            .iter()
            .map(|provider| format!("provider {provider:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("; {providers} could not be reached to check ownership")
    };
    let location = checkout_location(&target.provider);
    AmbiguousCheckout(format!(
        "workspaces {names} were created by an earlier sshpod and share the {location} checkout {legacy}, and {found}, so sshpod cannot tell which one owns it{notes}; run `sshpod delete <workspace> --provider <provider>` for each workspace that should not keep it, then run `sshpod up` again"
    ))
}

fn checkout_location(provider: &Provider) -> &'static str {
    match provider {
        Provider::Local { .. } => "local",
        Provider::Ssh { .. } => "remote",
    }
}

pub(super) fn prepare_source(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
    require_existing: bool,
) -> Result<Checkout> {
    if !uses_checkout(&target.provider, &target.source) {
        ensure!(
            matches!(target.provider, Provider::Local { .. })
                || Path::new(&target.source).is_absolute(),
            "SSH workspace source must be a Git URL or an absolute remote path"
        );
        return Ok(Checkout::source(target));
    }
    validate_network_git_source(&target.source)?;
    let location = checkout_location(&target.provider);
    let mut checkout = resolve_checkout(executor, workspace, target)?;
    let destination = checkout.root.as_str().to_owned();
    let parent = Path::new(&destination)
        .parent()
        .and_then(Path::to_str)
        .context("invalid checkout path")?;
    let link = executor.run_status("test", &["-L".into(), destination.clone()])?;
    ensure!(
        link.status.code() == Some(1),
        "{location} checkout is a symbolic link or cannot be inspected; restore the original checkout directory at this path on the provider after preserving any work"
    );
    let probe = executor.run_status("test", &["-e".into(), destination.clone()])?;
    match probe.status.code() {
        Some(0) => {
            executor.progress(format_args!("Checking the existing Git checkout"));
            let root = executor.run_bytes(
                "git",
                &[
                    "-C".into(),
                    destination.clone(),
                    "rev-parse".into(),
                    "--show-toplevel".into(),
                ],
            )?;
            ensure!(
                std::str::from_utf8(
                    root.strip_suffix(b"\n")
                        .context("Git returned an unterminated checkout path")?
                )? == executor
                    .directory_context(&destination, &[])?
                    .source
                    .to_string_lossy(),
                "existing checkout is not the expected repository root"
            );
            let origin = executor.run(
                "git",
                &[
                    "-C".into(),
                    destination.clone(),
                    "config".into(),
                    "--get".into(),
                    "remote.origin.url".into(),
                ],
            )?;
            if origin != target.source {
                // An unrecorded leaf may be the checkout of a deleted
                // workspace that derived the same name. It can hold
                // unpushed work, so it is never removed automatically.
                ensure!(
                    target.checkout.is_some(),
                    "{location} checkout {destination} on provider {:?} has a different Git origin; it was left by another workspace, possibly one that has been deleted, and sshpod does not remove it automatically. Remove {destination} on the provider after saving any work in it, then retry",
                    target.provider_name
                );
                bail!(
                    "existing {location} checkout {destination} has a different Git origin; use a different workspace name"
                );
            }
            check_checkout_ref(executor, workspace, &destination, target.git_ref.as_deref())?;
            // A rejected client never revokes the publisher's exclusivity.
            register_reuse(executor, workspace, target, &checkout, parent)?;
        }
        Some(1) => {
            ensure!(
                !require_existing,
                "workspace already has a different Git ref and there is no existing checkout to adopt; repeat the saved ref or use a new workspace name"
            );
            let key = hex_digest("", &Sha256::digest(&destination))?;
            check_name_lengths(&destination, &key)?;
            executor.progress(format_args!("Cloning the Git repository"));
            checkout.token = clone_checkout(
                executor,
                &target.source,
                target.git_ref.as_deref(),
                &destination,
                key,
                target.checkout.as_deref()
                    == Some(&naming::hashed_checkout_leaf(
                        workspace,
                        &target.provider_name,
                    )?),
            )?;
        }
        _ => bail!(
            "could not inspect the {location} checkout on provider {:?} ({})",
            target.provider_name,
            probe.status
        ),
    }
    Ok(checkout)
}

fn register_reuse(
    executor: &Executor,
    workspace: &str,
    target: &ResolvedTarget,
    checkout: &Checkout,
    parent: &str,
) -> Result<()> {
    if let Some(leaf) = &checkout.leaf
        && *leaf == naming::hashed_checkout_leaf(workspace, &target.provider_name)?
    {
        let token = target
            .checkout_token
            .as_ref()
            .map_or("", crate::config::CheckoutToken::as_str);
        executor.run_limited(
            "/bin/sh",
            &[
                "-c".into(),
                include_str!("source_reuse.sh").into(),
                "sshpod-checkout-reuse".into(),
                parent.into(),
                hex_digest("", &Sha256::digest(checkout.root.as_str()))?,
                leaf.clone(),
                target.source.clone(),
                target.git_ref.clone().unwrap_or_default(),
            ],
            Some(format!("{token}\n").as_bytes()),
            0,
        )?;
    }
    Ok(())
}

fn check_checkout_ref(
    executor: &Executor,
    workspace: &str,
    destination: &str,
    reference: Option<&str>,
) -> Result<()> {
    let configured = executor.run_status(
        "git",
        &[
            "-C".into(),
            destination.into(),
            "config".into(),
            "--local".into(),
            "--get".into(),
            "sshpod.ref".into(),
        ],
    )?;
    let recorded = match configured.status.code() {
        Some(0) => Some(configured.stdout.trim_end_matches('\n')),
        Some(1) => None,
        _ => bail!(
            "could not read existing checkout's Git ref on provider {:?}",
            executor.provider_name()
        ),
    };
    if recorded == reference {
        return Ok(());
    }
    if let Some(recorded) =
        recorded.filter(|value| crate::provider::validate_git_ref(value).is_ok())
    {
        bail!(
            "existing checkout already has a different Git ref; repeat the original --ref with `sshpod up {workspace} --provider {} --ref {}`",
            executor.provider_name(),
            crate::provider::shell_quote(recorded),
        );
    }
    bail!("existing checkout already has a different Git ref; use a new workspace name")
}

fn clone_checkout(
    executor: &Executor,
    source: &str,
    reference: Option<&str>,
    destination: &str,
    key: String,
    record: bool,
) -> Result<Option<crate::config::CheckoutToken>> {
    // A new parent is private, which a clone needs to earn a receipt. An
    // existing one keeps its mode.
    let parent = Path::new(destination)
        .parent()
        .and_then(Path::to_str)
        .context("invalid checkout path")?;
    let mkdir = ["-p", "-m", "700", "--", parent].map(str::to_owned);
    executor.run("mkdir", &mkdir)?;
    // A receipt is 32 hexadecimal digits; a provider that sends more fails
    // before anything is saved.
    let output = executor.run_limited_status(
        "/bin/sh",
        &[
            "-c".into(),
            concat!(
                include_str!("git_ssh_url.sh"),
                include_str!("source_clone.sh")
            )
            .into(),
            "sshpod-clone".into(),
            key,
            source.into(),
            destination.into(),
            reference.unwrap_or_default().into(),
            if record { "record" } else { "" }.into(),
        ],
        None,
        64,
    )?;
    if !output.status.success()
        && output.stdout == "ssh"
        && output.stderr.lines().any(ssh_authentication_failed)
    {
        crate::progress::announce(format_args!(
            "Git runs on the provider with that account's credentials. sshpod up --forward-agent does not forward the client agent for this step. Configure an SSH key for the Git host on the provider, or use HTTPS with a Git credential helper."
        ));
    }
    let receipt = executor.visible_result("/bin/sh", output)?;
    if receipt.is_empty() {
        Ok(None)
    } else {
        crate::config::CheckoutToken::from_receipt(receipt).map(Some)
    }
}

fn ssh_authentication_failed(line: &str) -> bool {
    line.split_once(": Permission denied (")
        .is_some_and(|(peer, methods)| {
            peer.contains('@')
                && !peer.contains(char::is_whitespace)
                && methods
                    .trim_end()
                    .strip_suffix(").")
                    .is_some_and(|methods| methods.split(',').any(|method| method == "publickey"))
        })
}

/// Fail rather than shorten a name: a truncated name could alias another checkout.
fn check_name_lengths(destination: &str, key: &str) -> Result<()> {
    // The lock and staging names created by source_clone.sh.
    let prefix = format!(".sshpod-checkout-{key}");
    let generated = [format!("{prefix}.lock"), format!("{prefix}.stage.XXXXXXXX")];
    let longest = Path::new(destination)
        .components()
        .map(|component| component.as_os_str().len())
        .chain(generated.iter().map(String::len))
        .max()
        .unwrap_or_default();
    ensure!(
        longest <= MAX_NAME_BYTES,
        "checkout path {destination:?} has a name longer than {MAX_NAME_BYTES} bytes; sshpod never shortens checkout names, so use a provider account with a shorter home directory path"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_local_managed_paths_and_rejects_linked_components() -> Result<()> {
        use std::os::unix::fs::symlink;

        let temp = crate::config::TempDir::new()?;
        let home_path = temp.path().canonicalize()?;
        let home = home_path.to_str().context("fixture path is not UTF-8")?;
        let leaf = "demo-local";
        let destination = home_path.join(CHECKOUT_PARENT).join(leaf);
        assert_eq!(Path::new(&local_checkout(home, leaf)?), destination);

        let parent = destination.parent().context("fixture checkout parent")?;
        fs::create_dir_all(parent)?;
        symlink(home_path.join("missing"), &destination)?;
        assert!(local_checkout(home, leaf).is_err());
        fs::remove_file(&destination)?;
        fs::rename(parent, home_path.join("relocated"))?;
        symlink(home_path.join("relocated"), parent)?;
        assert!(local_checkout(home, leaf).is_err());
        Ok(())
    }

    #[test]
    fn rejects_checkout_names_longer_than_the_filesystem_limit() -> Result<()> {
        let key = "0".repeat(64);
        let leaf = naming::hashed_checkout_leaf(&"w".repeat(48), &"p".repeat(48))?;
        check_name_lengths(
            &format!("/home/user/.local/share/sshpod/workspaces/{leaf}"),
            &key,
        )?;
        let legacy = naming::legacy_checkout_leaf(&"w".repeat(48), &"p".repeat(48));
        check_name_lengths(&format!("/home/{}/{legacy}", "h".repeat(255)), &key)?;
        let error = check_name_lengths(&format!("/home/{}/{leaf}", "h".repeat(256)), &key)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains("longer than 255 bytes"), "{error}");
        Ok(())
    }

    #[test]
    fn distinguishes_the_checkout_root_from_nested_and_unusable_directories() {
        let selector = |output: &[u8]| checkout_prefix(output).map(|r| r.map(String::from));
        assert_eq!(selector(b"\n"), None);
        assert_eq!(selector(b""), None);
        assert_eq!(
            selector(b"services/api/\n"),
            Some(Ok("services/api".to_owned()))
        );
        assert_eq!(
            selector(b"with space /\n"),
            Some(Ok("with space ".to_owned()))
        );
        let long = format!("{}/\n", "a".repeat(1025));
        assert_eq!(selector(long.as_bytes()), Some(Err(InvalidSubdir::TooLong)));
        assert_eq!(
            selector(b"vendor/.git/x/\n"),
            Some(Err(InvalidSubdir::GitComponent))
        );
        assert_eq!(selector(&[0xff, b'/', b'\n']), None);
    }

    #[test]
    fn reads_the_local_checkout_prefix_with_git() -> Result<()> {
        let temp = crate::config::TempDir::new()?;
        let root = temp.path().join("repo");
        let nested = root.join("services/api");
        std::fs::create_dir_all(&nested)?;
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .stdin(Stdio::null())
            .status()?;
        ensure!(init.success(), "git init failed");
        assert_eq!(local_checkout_subdir(&root), None);
        assert_eq!(
            local_checkout_subdir(&nested).map(|r| r.map(String::from)),
            Some(Ok("services/api".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn recognizes_remote_git_sources() {
        assert!(is_git_source("git@github.com:owner/repository.git"));
        assert!(is_git_source("https://github.com/owner/repository"));
        assert!(!is_git_source(".local/share/project"));
    }
}
