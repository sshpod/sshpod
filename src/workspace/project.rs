//! Discover and load the selected Dev Container configuration on the provider.
//! The Dev Container library validates the file before workspace policy
//! expands variables against the provider environment.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    config::WorkspaceSubdir,
    devcontainer::{
        self, ConfigOrigin, ContainerSource, DevContainerError, NormalizedDevContainer,
        RuntimeOptionError, RuntimeOptions, RuntimeOptionsTemplate,
    },
    provider::{Executor, Provider, ProviderUnavailable, WithheldOutput},
};

use super::{
    join_path, logs,
    root::{CheckoutRoot, UnverifiedSubdir, WorkspaceRoot},
    selection, substitution,
};

const READ_SCRIPT: &str = include_str!("config_read.sh");
/// Room for the status record and the physical path ahead of the contents.
const READ_HEADER_BYTES: usize = 8 * 1024;

mod invalid;
mod session;
pub(super) use session::load_session_project;

use crate::devcontainer::{CONFIG_LIMIT, DISCOVERY_LIMIT};
pub(crate) use crate::diagnostics::bounded_quote;
pub(super) use invalid::InvalidConfiguration;

#[derive(Debug)]
pub(super) enum RuntimeState {
    Invalid(Vec<RuntimeOptionError>),
    Pending(RuntimeOptionsTemplate),
    Resolved(RuntimeOptions),
}

impl RuntimeState {
    pub(super) fn normalize(config: &NormalizedDevContainer) -> Self {
        match devcontainer::normalize_runtime(config) {
            Err(errors) => Self::Invalid(errors),
            Ok(template) if template.needs_resolution() => Self::Pending(template),
            Ok(template) => {
                Self::from_resolved(template.resolve_with(|value| Ok(value.to_owned())))
            }
        }
    }

    fn from_resolved(result: Result<RuntimeOptions, Vec<RuntimeOptionError>>) -> Self {
        match result {
            Ok(options) => Self::Resolved(options),
            Err(errors) => Self::Invalid(errors),
        }
    }

    pub(super) fn resolve_with(
        &mut self,
        resolve: impl FnMut(&str) -> Result<String>,
    ) -> Result<()> {
        let result = match self {
            Self::Pending(template) => template.resolve_with(resolve),
            Self::Invalid(errors) => Err(errors.clone()),
            Self::Resolved(_) => return Ok(()),
        };
        if let Err(errors) = &result {
            for error in errors {
                if let Some(source) = &error.resolution_source {
                    // Preserve downcasting used by status to distinguish an
                    // unreachable provider, while retaining runArgs context.
                    if let Some(provider) = source.downcast_ref::<ProviderUnavailable>() {
                        return Err(anyhow::Error::new(provider.clone()).context(error.clone()));
                    }
                    return Err(error.clone().into());
                }
            }
        }
        *self = Self::from_resolved(result);
        Ok(())
    }
}

#[derive(Debug)]
pub(super) enum Project {
    Local {
        root: PathBuf,
        subdir_root: Option<WorkspaceRoot>,
        config_directory: PathBuf,
        config_path: String,
        config: NormalizedDevContainer,
        runtime: RuntimeState,
    },
    Remote {
        root: WorkspaceRoot,
        config_directory: String,
        config_path: String,
        config: NormalizedDevContainer,
        runtime: RuntimeState,
    },
}

impl Project {
    pub(super) fn root(&self) -> Result<&str> {
        match self {
            Self::Local { root, .. } => utf8(root, "workspace checkout"),
            Self::Remote { root, .. } => Ok(root.path()),
        }
    }

    /// Where the workspace subdirectory physically leads in the checkout.
    pub(super) fn physical_subdir(&self) -> Option<&WorkspaceSubdir> {
        self.subdir_root().and_then(WorkspaceRoot::physical_subdir)
    }

    /// Keep physical location and configuration selection separate from the
    /// creation fingerprint: explicit volume mounts can hide both differences.
    pub(super) fn subdir_identity(&self) -> Result<Option<String>> {
        self.physical_subdir()
            .map(|_| Ok(serde_json::to_string(&(self.root()?, self.config_path()))?))
            .transpose()
    }

    /// Confirm, after host commands ran, that the workspace subdirectory
    /// still leads to the directory this project was read from.
    pub(super) fn reverify_root(&self, executor: &Executor) -> Result<()> {
        if let Some(root) = self.subdir_root() {
            root.reverify(executor)?;
        }
        Ok(())
    }

    fn subdir_root(&self) -> Option<&WorkspaceRoot> {
        match self {
            Self::Local { subdir_root, .. } => subdir_root.as_ref(),
            Self::Remote { root, .. } => root.is_subdir().then_some(root),
        }
    }

    pub(super) fn config_directory(&self) -> Result<&str> {
        match self {
            Self::Local {
                config_directory, ..
            } => utf8(config_directory, "configuration directory"),
            Self::Remote {
                config_directory, ..
            } => Ok(config_directory),
        }
    }

    pub(super) fn config_path(&self) -> &str {
        match self {
            Self::Local { config_path, .. } | Self::Remote { config_path, .. } => config_path,
        }
    }

    pub(super) const fn config(&self) -> &NormalizedDevContainer {
        match self {
            Self::Local { config, .. } | Self::Remote { config, .. } => config,
        }
    }

    pub(super) const fn runtime(&self) -> &RuntimeState {
        match self {
            Self::Local { runtime, .. } | Self::Remote { runtime, .. } => runtime,
        }
    }

    pub(super) fn runtime_options(&self) -> Result<RuntimeOptions> {
        match self.runtime() {
            RuntimeState::Resolved(options) => Ok(options.clone()),
            RuntimeState::Invalid(errors) => {
                let message = errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Some(error) = errors
                    .iter()
                    .find(|error| error.resolution_source.is_some())
                {
                    return Err(error.clone())
                        .with_context(|| format!("unsupported runtime options: {message}"));
                }
                bail!("unsupported runtime options: {message}")
            }
            RuntimeState::Pending(_) => bail!("runArgs variable resolution requires a provider"),
        }
    }
}

/// Local paths reach provider commands as strings. A lossy conversion could
/// name a different directory, so a path that is not UTF-8 is an error.
fn utf8<'a>(path: &'a Path, what: &str) -> Result<&'a str> {
    path.to_str()
        .with_context(|| format!("the {what} path is not valid UTF-8; sshpod requires UTF-8 paths"))
}

pub(super) fn load_project(
    executor: &Executor,
    root: WorkspaceRoot,
    requested: Option<&str>,
    persisted: Option<&str>,
    workspace: &str,
    prompt: selection::Prompt,
) -> Result<Project> {
    load_classified(executor, root, requested, persisted, workspace, prompt)
        .map_err(InvalidConfiguration::into_ordinary)
}

/// Load like [`load_project`], except that a configuration that was read but
/// does not parse or validate fails with [`InvalidConfiguration`].
pub(super) fn load_recoverable(
    executor: &Executor,
    root: WorkspaceRoot,
    requested: Option<&str>,
    persisted: Option<&str>,
    workspace: &str,
) -> Result<Project> {
    load_classified(
        executor,
        root,
        requested,
        persisted,
        workspace,
        selection::Prompt::Terminal,
    )
}

fn load_classified(
    executor: &Executor,
    root: WorkspaceRoot,
    requested: Option<&str>,
    persisted: Option<&str>,
    workspace: &str,
    prompt: selection::Prompt,
) -> Result<Project> {
    let project = match executor.provider() {
        Provider::Local { .. } => load_local(root, requested, persisted, prompt),
        Provider::Ssh { .. } => load_remote(executor, root, requested, persisted, prompt),
    };
    resolve_project(executor, project, workspace)
}

fn resolve_project(
    executor: &Executor,
    project: Result<Project>,
    workspace: &str,
) -> Result<Project> {
    let mut project = project.inspect_err(|error| {
        logs::record_failure(match error.downcast_ref::<InvalidConfiguration>() {
            Some(invalid) if invalid.parse_failed() => {
                "Could not parse the Dev Container configuration"
            }
            Some(_) => "The Dev Container configuration failed validation",
            None => "Could not locate or read the Dev Container configuration",
        });
    })?;
    if project.subdir_root().is_some()
        && matches!(project.config().source, ContainerSource::Compose(_))
    {
        logs::record_failure("Compose is not supported in a workspace subdirectory");
        bail!(
            "the selected Dev Container configuration uses Docker Compose, which sshpod does not support in a workspace subdirectory yet; select a configuration that uses an image or Dockerfile with --config"
        );
    }
    let source = project.root()?.to_owned();
    let (config, runtime) = match &mut project {
        Project::Local {
            config, runtime, ..
        }
        | Project::Remote {
            config, runtime, ..
        } => (config, runtime),
    };
    // Read every provider variable the operation will need before resolving:
    // one batched round trip, plus one per name that starts with a digit.
    let variables = substitution::provider_variables(config, runtime);
    let prefetched = executor
        .prefetch_environment(variables.iter().map(|(name, _)| *name))
        .map_err(|error| substitution::with_reference(error, &variables));
    prefetched
        .and_then(|()| {
            substitution::resolve_project_fields(config, runtime, executor, &source, workspace)
        })
        .inspect_err(|_| {
            logs::record_failure("Could not resolve variables in the Dev Container configuration");
        })?;
    Ok(project)
}

pub(super) fn load_local_project(
    source: &str,
    requested: Option<&str>,
    persisted: Option<&str>,
    prompt: selection::Prompt,
) -> Result<Project> {
    let root = WorkspaceRoot::checkout(CheckoutRoot::new(source.to_owned()));
    load_local(root, requested, persisted, prompt).map_err(InvalidConfiguration::into_ordinary)
}

fn load_local(
    root: WorkspaceRoot,
    requested: Option<&str>,
    persisted: Option<&str>,
    prompt: selection::Prompt,
) -> Result<Project> {
    let source = root.path();
    let candidates = devcontainer::discover(Path::new(source))?;
    let paths = candidates
        .iter()
        .map(|candidate| candidate.relative_path.clone())
        .collect::<Vec<_>>();
    ensure_config_candidates(&paths, source)?;
    let choice = selection::choose_config(source, &paths, requested, persisted, prompt)?;
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.relative_path == choice.path)
        .context("selected Dev Container configuration disappeared")?;
    let contents = devcontainer::read_local(&candidate.path)?;
    let origin = ConfigOrigin::from_path(
        candidate.path.clone(),
        Some(candidate.workspace_root.clone()),
    );
    let config_directory = origin.config_dir.clone();
    let config = load_config(origin, &choice.path, &contents)?;
    let subdir_root = if root.is_subdir() {
        ensure!(
            candidate.workspace_root == Path::new(root.path()),
            "the physical workspace root changed during configuration discovery"
        );
        Some(root)
    } else {
        None
    };
    Ok(Project::Local {
        root: candidate.workspace_root.clone(),
        subdir_root,
        config_directory,
        config_path: choice.path,
        runtime: RuntimeState::normalize(&config),
        config,
    })
}

fn load_remote(
    executor: &Executor,
    root: WorkspaceRoot,
    requested: Option<&str>,
    persisted: Option<&str>,
    prompt: selection::Prompt,
) -> Result<Project> {
    let source = root.path();
    let candidates = remote_config_candidates(executor, source)?;
    ensure_config_candidates(&candidates, source)?;
    let relative =
        selection::choose_config(source, &candidates, requested, persisted, prompt)?.path;
    let path = join_path(source, &relative);
    // Recovery may parse only bytes from this verified descriptor; a refused
    // read must never fall back to an unverified provider read.
    let contents = read_remote_config(executor, &root, &path, &relative)?;
    let origin = ConfigOrigin::from_path(PathBuf::from(&path), Some(PathBuf::from(source)));
    let config = load_config(origin, &relative, &contents)?;
    let config_directory = Path::new(&path)
        .parent()
        .context("remote devcontainer path has no parent")?
        .display()
        .to_string();
    Ok(Project::Remote {
        root,
        config_directory,
        config_path: relative,
        runtime: RuntimeState::normalize(&config),
        config,
    })
}

/// Open, verify, and read the configuration in one provider call. In a
/// subdirectory, the file actually read must lie inside the verified physical
/// workspace directory: the container can rewrite links in it at any time.
fn read_remote_config(
    executor: &Executor,
    root: &WorkspaceRoot,
    path: &str,
    relative: &str,
) -> Result<Vec<u8>> {
    let directory = root.is_subdir().then(|| root.path());
    let output = executor.withheld_output(
        "/bin/sh",
        &[
            "-c".into(),
            READ_SCRIPT.into(),
            "sshpod-config".into(),
            directory.unwrap_or_default().into(),
            path.into(),
            (CONFIG_LIMIT + 1).to_string(),
        ],
        "reading Dev Container configuration",
        CONFIG_LIMIT + READ_HEADER_BYTES,
        std::time::Duration::from_secs(15),
    )?;
    let output = remote_read_output(executor, path, relative, output)?;
    checked_contents(executor, root, relative, &output)
}

fn checked_contents(
    executor: &Executor,
    root: &WorkspaceRoot,
    relative: &str,
    output: &[u8],
) -> Result<Vec<u8>> {
    let directory = root.is_subdir().then(|| root.path());
    let contents = config_contents(output, directory).map_err(|error| match error {
        ReadRefusal::Absent => anyhow::anyhow!(
            "cannot read selected Dev Container configuration {relative:?} on provider {:?}; use --config to select another",
            executor.provider_name()
        ),
        ReadRefusal::Outside => anyhow::Error::new(UnverifiedSubdir::new(format!(
            "Dev Container configuration {relative:?} resolves outside the workspace subdirectory; a configuration must lie inside the selected subdirectory, so replace the link on the provider with the file it points to"
        ))),
        ReadRefusal::Invalid(reason) => {
            let message = format!(
                "could not verify Dev Container configuration {relative:?} on provider {:?}: {reason}",
                executor.provider_name()
            );
            if root.is_subdir() {
                anyhow::Error::new(UnverifiedSubdir::new(message))
            } else {
                anyhow::anyhow!(message)
            }
        }
    })?;
    ensure!(
        contents.len() <= CONFIG_LIMIT,
        "the Dev Container configuration {} exceeds the 1 MiB limit",
        bounded_quote(relative)
    );
    Ok(contents.to_vec())
}

/// Classify transport and read failures before inspecting any returned bytes.
/// Only a complete, verified file may reach the recovery parser.
fn remote_read_output(
    executor: &Executor,
    path: &str,
    relative: &str,
    output: WithheldOutput,
) -> Result<Vec<u8>> {
    let path = bounded_quote(path);
    let provider = executor.provider_name();
    match output {
        WithheldOutput::Completed(status, bytes) if status.success() => Ok(bytes),
        WithheldOutput::Completed(status, _) if matches!(status.code(), Some(124 | 137)) => {
            bail!(
                "reading Dev Container configuration {path} on provider {provider:?} exceeded the provider deadline"
            )
        }
        WithheldOutput::Completed(status, _) if status.code() == Some(127) => bail!(
            "reading Dev Container configuration {path} failed on provider {provider:?} ({status}); ensure timeout (coreutils) and head are installed on the provider; install GNU coreutils"
        ),
        WithheldOutput::Completed(status, _) if status.code() == Some(126) => bail!(
            "reading Dev Container configuration {path} failed on provider {provider:?} ({status}); configuration descriptor verification requires a Linux provider with /proc mounted"
        ),
        WithheldOutput::Completed(status, _) => bail!(
            "reading Dev Container configuration {path} failed on provider {provider:?} ({status})"
        ),
        WithheldOutput::Exceeded => bail!(
            "the Dev Container configuration {} exceeds the 1 MiB limit",
            bounded_quote(relative)
        ),
        WithheldOutput::Disconnected => Err(executor
            .read_disconnected(&format!("reading Dev Container configuration {path}"))
            .into()),
        WithheldOutput::TimedOut => bail!(
            "reading Dev Container configuration {path} on provider {provider:?} timed out after 15 seconds"
        ),
    }
}

#[derive(Debug, Eq, PartialEq)]
enum ReadRefusal {
    Absent,
    Outside,
    Invalid(&'static str),
}

/// Split the read script's status records from the configuration bytes.
/// `directory` is the verified physical workspace subdirectory, if any.
fn config_contents<'a>(output: &'a [u8], directory: Option<&str>) -> Result<&'a [u8], ReadRefusal> {
    let (status, rest) = split_record(output).ok_or(ReadRefusal::Invalid("missing status"))?;
    match (status, directory) {
        (b"absent", _) if rest.is_empty() => Err(ReadRefusal::Absent),
        (b"outside", Some(_)) if rest.is_empty() => Err(ReadRefusal::Outside),
        (b"special", Some(_)) if rest.is_empty() => {
            Err(ReadRefusal::Invalid("it is not a regular file"))
        }
        (b"file", None) => Ok(rest),
        (b"contained", Some(directory)) => {
            let (physical, contents) =
                split_record(rest).ok_or(ReadRefusal::Invalid("missing physical path"))?;
            let physical = std::str::from_utf8(physical)
                .map_err(|_| ReadRefusal::Invalid("its physical path is not UTF-8"))?;
            super::root::canonical_absolute(physical)
                .map_err(|_| ReadRefusal::Invalid("its physical path is not canonical"))?;
            let inside = physical
                .strip_prefix(directory)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|rest| !rest.is_empty());
            if inside {
                Ok(contents)
            } else {
                Err(ReadRefusal::Outside)
            }
        }
        _ => Err(ReadRefusal::Invalid("unexpected status record")),
    }
}

fn split_record(output: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = output.iter().position(|byte| *byte == 0)?;
    Some((output.get(..end)?, output.get(end + 1..)?))
}

/// Parse and validate a configuration's exact bytes, as either provider read
/// them, so both classify the same file the same way.
fn load_config(
    origin: ConfigOrigin,
    relative: &str,
    contents: &[u8],
) -> Result<NormalizedDevContainer> {
    devcontainer::parse_located(origin, contents)
        .map_err(|error| InvalidConfiguration::parse(relative, error))?
        .validate()
        .map_err(|errors| InvalidConfiguration::validation(relative, errors))
}

fn ensure_config_candidates(candidates: &[String], source: &str) -> Result<()> {
    ensure!(
        !candidates.is_empty(),
        "no Dev Container configuration found in workspace source {}; checked {}, {}, and {}",
        bounded_quote(source),
        devcontainer::PRIMARY_CONFIG,
        devcontainer::ROOT_CONFIG,
        devcontainer::NESTED_CONFIG_PATTERN
    );
    Ok(())
}

fn remote_config_candidates(executor: &Executor, source: &str) -> Result<Vec<String>> {
    let mut candidates = Vec::new();
    for relative in devcontainer::config_relative_paths() {
        let probe = executor.path_probe(
            source,
            "test",
            &["-f".to_owned(), relative.to_owned()],
            DISCOVERY_LIMIT,
            "Dev Container discovery",
        )?;
        if probe.status.success() {
            candidates.push(relative.to_owned());
            continue;
        }
        if probe.status.code() != Some(1) {
            bail!(
                "failed to inspect devcontainer config on provider {:?} ({})",
                executor.provider_name(),
                probe.status
            );
        }
    }

    let directory_probe = executor.path_probe(
        source,
        "test",
        &["-d".to_owned(), ".devcontainer".to_owned()],
        DISCOVERY_LIMIT,
        "Dev Container discovery",
    )?;
    if directory_probe.status.success() {
        let directory = ".devcontainer";
        // Follow configuration directory links, bounded to the same two levels
        // inspected locally; find detects loops rather than recursing forever.
        let mut args = vec!["-L".to_owned(), directory.to_owned()];
        args.extend(
            [
                "-mindepth",
                "2",
                "-maxdepth",
                "2",
                "-type",
                "f",
                "-name",
                "devcontainer.json",
                "-print0",
            ]
            .map(str::to_owned),
        );
        let output = executor.path_probe(
            source,
            "find",
            &args,
            DISCOVERY_LIMIT,
            "Dev Container discovery",
        )?;
        ensure!(
            output.status.success(),
            "Dev Container discovery failed on provider {:?} ({})",
            executor.provider_name(),
            output.status
        );
        let output = output.stdout;
        candidates.extend(parse_nested_candidates(directory, &output)?);
    } else if directory_probe.status.code() != Some(1) {
        bail!(
            "failed to inspect devcontainer directory on provider {:?} ({})",
            executor.provider_name(),
            directory_probe.status
        );
    }
    ensure!(
        candidates.iter().map(|path| path.len() + 1).sum::<usize>() <= DISCOVERY_LIMIT,
        "Dev Container discovery exceeds the 64 KiB limit"
    );
    Ok(candidates)
}

/// Turn NUL-terminated `find` output under `directory` into discovery paths.
/// A name that is not UTF-8 fails as it does locally, before selection or
/// deduplication could confuse it with a name that is.
fn parse_nested_candidates(directory: &str, output: &[u8]) -> Result<Vec<String>> {
    ensure!(
        output.is_empty() || output.last() == Some(&0),
        "unterminated Dev Container discovery record"
    );
    let mut candidates = output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let entry = std::str::from_utf8(entry).map_err(|_| DevContainerError::Discovery {
                path: directory.into(),
                message: "configuration folder name is not valid UTF-8".to_owned(),
            })?;
            let relative = entry
                .strip_prefix(directory)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(|rest| format!(".devcontainer/{rest}"))
                .filter(|relative| is_nested_config_path(relative));
            relative.with_context(|| {
                format!(
                    "remote Dev Container discovery returned unsupported path {}",
                    bounded_quote(entry)
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    candidates.sort();
    candidates.dedup();
    Ok(candidates)
}

fn is_nested_config_path(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(".devcontainer"), Some(folder), Some("devcontainer.json"), None)
            if !folder.is_empty() && !matches!(folder, "." | "..")
    )
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::{ReadRefusal, RuntimeState, config_contents, parse_nested_candidates};
    use crate::devcontainer::DevContainerError;

    #[test]
    fn reads_only_a_configuration_contained_in_the_subdirectory() {
        let directory = Some("/home/dev/checkout/services/api");
        assert_eq!(
            config_contents(
                b"contained\0/home/dev/checkout/services/api/.devcontainer.json\0{ }",
                directory
            ),
            Ok(b"{ }".as_slice())
        );
        assert_eq!(
            config_contents(b"contained\0/home/dev/checkout/services/api/x\0", directory),
            Ok(b"".as_slice())
        );
        for physical in [
            "/home/dev/checkout/services/api",
            "/home/dev/checkout/services/api-other/.devcontainer.json",
            "/home/dev/checkout/services/.devcontainer.json",
            "/etc/passwd",
        ] {
            let output = format!("contained\0{physical}\0secret");
            assert_eq!(
                config_contents(output.as_bytes(), directory),
                Err(ReadRefusal::Outside),
                "{physical}"
            );
        }
        for physical in [
            "/home/dev/checkout/services/api/../../x",
            "/home/dev/checkout/services/api//x",
            "/home/dev/checkout/services/api/./x",
            "/home/dev/checkout/services/api/x/",
            "relative/x",
        ] {
            let output = format!("contained\0{physical}\0secret");
            assert!(
                matches!(
                    config_contents(output.as_bytes(), directory),
                    Err(ReadRefusal::Invalid(_))
                ),
                "{physical}"
            );
        }
        assert_eq!(
            config_contents(b"outside\0", directory),
            Err(ReadRefusal::Outside)
        );
        assert_eq!(
            config_contents(b"absent\0", directory),
            Err(ReadRefusal::Absent)
        );
        assert!(config_contents(b"special\0", directory).is_err());
        assert!(config_contents(b"contained", directory).is_err());
        assert!(config_contents(b"contained\0/home/dev/x", directory).is_err());
        // A status that does not belong to the mode is never trusted.
        assert!(config_contents(b"file\0{ }", directory).is_err());
        assert!(config_contents(b"contained\0/x/y\0{ }", None).is_err());
        assert_eq!(config_contents(b"file\0{ }", None), Ok(b"{ }".as_slice()));
    }

    #[test]
    fn parses_sorted_one_level_remote_config_candidates() -> anyhow::Result<()> {
        assert_eq!(
            parse_nested_candidates(
                ".devcontainer",
                b".devcontainer/rust/devcontainer.json\0.devcontainer/go/devcontainer.json\0.devcontainer/rust/devcontainer.json\0"
            )?,
            [".devcontainer/go/devcontainer.json", ".devcontainer/rust/devcontainer.json"]
        );
        for output in [
            b".devcontainer/rust/deeper/devcontainer.json\0".as_slice(),
            b".devcontainer/../devcontainer.json\0",
            b".devcontainer/rust/devcontainer.json",
        ] {
            assert!(parse_nested_candidates(".devcontainer", output).is_err());
        }
        let directory = "/checkout/.devcontainer";
        assert_eq!(
            parse_nested_candidates(
                directory,
                b"/checkout/.devcontainer/rust/devcontainer.json\0/checkout/.devcontainer/go\nlf/devcontainer.json\0/checkout/.devcontainer/rust/devcontainer.json\0"
            )?,
            [
                ".devcontainer/go\nlf/devcontainer.json",
                ".devcontainer/rust/devcontainer.json"
            ]
        );
        for output in [
            b"/checkout/.devcontainer/rust/deeper/devcontainer.json\0".as_slice(),
            b"/elsewhere/.devcontainer/rust/devcontainer.json\0",
        ] {
            assert!(parse_nested_candidates(directory, output).is_err());
        }
        let mut output = "/checkout/.devcontainer/\u{fffd}/devcontainer.json\0"
            .as_bytes()
            .to_vec();
        output.extend_from_slice(b"/checkout/.devcontainer/\xff/devcontainer.json\0");
        let error = parse_nested_candidates(directory, &output)
            .err()
            .context("invalid UTF-8 must fail")?;
        assert!(matches!(
            error.downcast_ref::<DevContainerError>(),
            Some(DevContainerError::Discovery { .. })
        ));
        Ok(())
    }

    #[test]
    fn runtime_resolution_propagates_the_typed_provider_disconnect() -> anyhow::Result<()> {
        use std::{os::unix::process::ExitStatusExt, process::ExitStatus};

        use crate::{
            devcontainer::{ConfigOrigin, parse_bytes},
            provider::{CommandOutput, Executor, Provider, ProviderUnavailable},
        };

        let config = parse_bytes(
            ConfigOrigin::from_path("runtime.json".into(), None),
            br#"{"image":"base","runArgs":["--userns","${localEnv:NS}"]}"#,
        )?
        .validate()?;
        let executor = Executor::new(
            "remote",
            &Provider::Ssh {
                host: "fixture".into(),
                podman: "unused".into(),
                ssh_args: Vec::new(),
            },
        );
        let disconnected = CommandOutput {
            status: ExitStatus::from_raw(255 << 8),
            stdout: String::new(),
            stderr: "connection closed".into(),
        };
        let mut runtime = RuntimeState::normalize(&config);
        let error = runtime
            .resolve_with(|_| {
                Err(executor
                    .disconnected(&disconnected)
                    .context("expected provider failure")?
                    .into())
            })
            .err()
            .context("resolution must fail")?;
        assert!(error.downcast_ref::<ProviderUnavailable>().is_some());
        assert!(error.to_string().contains("runArgs[1]"));
        assert!(
            format!("{error:#}").contains("provider \"remote\" is unreachable: connection closed")
        );
        assert!(matches!(runtime, RuntimeState::Pending(_)));
        Ok(())
    }
}
