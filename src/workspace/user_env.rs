//! Apply `userEnvProbe` to container lifecycle hooks and sessions.
//!
//! Effective environment, lowest first: the container's own environment
//! (inherited by `podman exec`) < the probe snapshot < `remoteEnv` (a null
//! removes) < session env files < session `--env`. sshpod's own variables
//! always keep the container's values. The snapshot overlays the container
//! environment, so a profile `unset` of a container variable does not remove
//! it, matching the reference implementation.
//!
//! The snapshot lives in memory for one sshpod operation and is shared by
//! every hook of that operation. It reaches a process only through the same
//! transient private file as `remoteEnv`, is never cached beyond the command,
//! and the next operation probes again, so profile changes are seen without a
//! restart. SSH sessions never receive it: an interactive one starts its shell
//! in the probed mode instead, unless a default-mode probe of the operation
//! failed or its snapshot could not be delivered, and `sshpod exec` neither probes nor applies it, because its stdin
//! belongs to the command and no private transport exists for the values.

use std::{collections::BTreeMap, fmt};

use super::environment::WORKSPACE_MARKERS;
use crate::{
    devcontainer::{NormalizedDevContainer, UserEnvProbe},
    podman::{self, CaptureFailure, ShellMode},
    progress::{self, Level},
    provider::{Executor, Provider},
};

/// Shell bookkeeping that describes the probe process, not the user's setup.
/// `PWD` in particular would override each hook's working directory.
const PROBE_PROCESS: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProbeSource {
    Explicit,
    Image,
    Default,
}

impl ProbeSource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Image => "image metadata",
            Self::Default => "default",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProbeSetting {
    pub(crate) mode: UserEnvProbe,
    pub(crate) source: ProbeSource,
}

impl ProbeSetting {
    /// The project setting, else the specification default.
    pub(crate) fn of(config: &NormalizedDevContainer) -> Self {
        Self {
            mode: config.environment.user_env_probe,
            source: if config.explicitly_set.contains("userEnvProbe") {
                ProbeSource::Explicit
            } else {
                ProbeSource::Default
            },
        }
    }

    pub(super) fn with_image(config: &NormalizedDevContainer, image: Option<UserEnvProbe>) -> Self {
        let project = Self::of(config);
        match image {
            Some(mode) if project.source == ProbeSource::Default => Self {
                mode,
                source: ProbeSource::Image,
            },
            _ => project,
        }
    }

    pub(super) const fn shell(self) -> Option<ShellMode> {
        match self.mode {
            UserEnvProbe::None => None,
            UserEnvProbe::LoginShell => Some(ShellMode::Login),
            UserEnvProbe::InteractiveShell => Some(ShellMode::Interactive),
            UserEnvProbe::LoginInteractiveShell => Some(ShellMode::LoginInteractive),
        }
    }
}

/// Why a probed environment could not be applied. Never carries probe output.
#[derive(Debug)]
enum ProbeFailure {
    Capture(CaptureFailure),
    /// The snapshot would push a hook's private environment past the size an
    /// SSH provider accepts.
    Undeliverable {
        stage: String,
    },
}

impl ProbeFailure {
    const fn advice(&self) -> &'static str {
        match self {
            Self::Capture(_) => "fix shell startup or set userEnvProbe to none",
            Self::Undeliverable { .. } => {
                "export less from shell startup or set userEnvProbe to none"
            }
        }
    }
}

impl fmt::Display for ProbeFailure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture(failure) => write!(out, "{failure}"),
            Self::Undeliverable { stage } => write!(
                out,
                "its variables would make the private environment of {stage} larger than the 1 MiB an SSH provider accepts"
            ),
        }
    }
}

/// A probe that failed. Never carries probe output.
#[derive(Debug)]
pub(crate) struct UserEnvProbeError {
    setting: ProbeSetting,
    workspace: String,
    provider: String,
    failure: ProbeFailure,
}

fn describe(
    out: &mut fmt::Formatter<'_>,
    setting: ProbeSetting,
    workspace: &str,
    provider: &str,
    failure: &dyn fmt::Display,
) -> fmt::Result {
    write!(out, "userEnvProbe {}", setting.mode.as_str())?;
    if setting.source != ProbeSource::Explicit {
        write!(out, " ({})", setting.source.as_str())?;
    }
    write!(
        out,
        " failed for workspace {workspace:?} on provider {provider:?}: {failure}"
    )
}

impl fmt::Display for UserEnvProbeError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        describe(
            out,
            self.setting,
            &self.workspace,
            &self.provider,
            &self.failure,
        )?;
        write!(out, "; {}", self.failure.advice())
    }
}

impl std::error::Error for UserEnvProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.failure {
            ProbeFailure::Capture(failure) => Some(failure),
            ProbeFailure::Undeliverable { .. } => None,
        }
    }
}

struct Continuing<'a> {
    target: &'a ProbeTarget<'a>,
    failure: &'a dyn fmt::Display,
}

impl fmt::Display for Continuing<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        describe(
            out,
            self.target.setting,
            self.target.workspace,
            self.target.executor.provider_name(),
            self.failure,
        )?;
        out.write_str(
            "; continuing without the probed environment; set userEnvProbe explicitly to enforce it or to none to skip it",
        )
    }
}

pub(super) struct ProbeTarget<'a> {
    pub(super) executor: &'a Executor,
    pub(super) container: &'a str,
    pub(super) user: Option<&'a str>,
    pub(super) workspace: &'a str,
    pub(super) setting: ProbeSetting,
}

impl ProbeTarget<'_> {
    fn error(&self, failure: ProbeFailure) -> UserEnvProbeError {
        UserEnvProbeError {
            setting: self.setting,
            workspace: self.workspace.to_owned(),
            provider: self.executor.provider_name().to_owned(),
            failure,
        }
    }
}

/// The probed environment of one sshpod operation. Deliberately not `Debug`:
/// values may hold secrets.
#[derive(Default)]
pub(crate) struct UserEnvCache {
    entry: Option<Entry>,
    fallback: Fallback,
}

/// The exact provider record, container, user, and mode of one probe: a
/// container ID says nothing about which host it lives on, so a session that
/// resolves another provider never reuses a probe or its failure.
struct ProbeKey {
    provider_name: String,
    provider: Provider,
    container: String,
    user: Option<String>,
    mode: UserEnvProbe,
}

impl ProbeKey {
    fn of(target: &ProbeTarget<'_>) -> Self {
        Self {
            provider_name: target.executor.provider_name().to_owned(),
            provider: target.executor.provider().clone(),
            container: target.container.to_owned(),
            user: target.user.map(str::to_owned),
            mode: target.setting.mode,
        }
    }

    fn matches(&self, target: &ProbeTarget<'_>) -> bool {
        self.provider_name == target.executor.provider_name()
            && self.provider == *target.executor.provider()
            && self.container == target.container
            && self.user.as_deref() == target.user
            && self.mode == target.setting.mode
    }
}

struct Entry {
    key: ProbeKey,
    outcome: Result<BTreeMap<String, String>, CaptureFailure>,
}

/// Default-mode failures of one operation, whether the probe failed or its
/// snapshot could not be delivered. The continuation warning appears once,
/// and the failing target is remembered so that an SSH shell starts as it did
/// before probing; that outlives [`UserEnvCache::invalidate`] until a fresh
/// probe of the same target succeeds.
#[derive(Default)]
struct Fallback {
    warned: bool,
    failed: Option<ProbeKey>,
}

impl Fallback {
    fn record(&mut self, target: &ProbeTarget<'_>, failure: &dyn fmt::Display) {
        if !self.warned {
            progress::emit(
                Level::Warn,
                format_args!("{}", Continuing { target, failure }),
            );
            self.warned = true;
        }
        self.failed = Some(ProbeKey::of(target));
    }
}

impl UserEnvCache {
    /// Probe once per provider, container, user, and mode until
    /// [`Self::invalidate`]. A failure in an explicit mode is an error; in
    /// the default mode it is a warning, once per operation, and no snapshot
    /// applies. The current setting decides, even for a cached failure. A
    /// fresh successful probe clears an earlier failure of the same target.
    pub(super) fn snapshot(
        &mut self,
        target: &ProbeTarget<'_>,
    ) -> Result<Option<&BTreeMap<String, String>>, UserEnvProbeError> {
        let Some(shell) = target.setting.shell() else {
            return Ok(None);
        };
        if !self
            .entry
            .as_ref()
            .is_some_and(|entry| entry.key.matches(target))
        {
            // Debug only: a session's stderr belongs to the user's command.
            progress::emit(
                Level::Debug,
                format_args!(
                    "[{}] Probing the user environment ({})",
                    target.executor.provider_name(),
                    target.setting.mode.as_str()
                ),
            );
            let outcome = podman::capture_user_environment(
                target.executor,
                target.container,
                target.user,
                shell,
            )
            .map(deliverable);
            if outcome.is_ok() {
                self.fallback.failed.take_if(|key| key.matches(target));
            }
            self.entry = Some(Entry {
                key: ProbeKey::of(target),
                outcome,
            });
        }
        if target.setting.source == ProbeSource::Explicit
            && let Some(Entry {
                outcome: Err(failure),
                ..
            }) = self.entry.take_if(|entry| entry.outcome.is_err())
        {
            return Err(target.error(ProbeFailure::Capture(failure)));
        }
        match self.entry.as_ref().map(|entry| &entry.outcome) {
            Some(Ok(snapshot)) => Ok(Some(snapshot)),
            Some(Err(failure)) => {
                self.fallback.record(target, failure);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// Whether this operation's default-mode probe or delivery for `target`
    /// failed, so that an SSH shell can start as it did before probing.
    pub(super) fn failed(&self, target: &ProbeTarget<'_>) -> bool {
        self.fallback
            .failed
            .as_ref()
            .is_some_and(|key| key.matches(target))
    }

    /// Probe again before the next hook, after startup files may have changed.
    /// A recorded failure stays until that probe succeeds.
    pub(super) fn invalidate(&mut self) {
        self.entry = None;
    }
}

/// Keep only variables sshpod delivers privately. Values the private file
/// cannot hold would otherwise become visible process arguments.
fn deliverable(mut captured: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut skipped = Vec::new();
    let mut total = 0;
    captured.retain(|name, value| {
        if WORKSPACE_MARKERS.contains(&name.as_str()) || PROBE_PROCESS.contains(&name.as_str()) {
            return false;
        }
        if podman::fits_private_file(name, value) {
            return true;
        }
        total += 1;
        if skipped.len() < 12 {
            let reason = if value.contains(['\n', '\r']) {
                "line break"
            } else if value.contains('\0') {
                "NUL"
            } else {
                "too long for private delivery"
            };
            skipped.push(format!(
                "{} ({reason})",
                crate::diagnostics::bounded_quote(name)
            ));
        }
        false
    });
    if total != 0 {
        let remaining = total - skipped.len();
        if remaining != 0 {
            skipped.push(format!("{remaining} more"));
        }
        progress::emit(
            Level::Debug,
            format_args!("userEnvProbe variables not applied: {}", skipped.join(", ")),
        );
    }
    captured
}

/// sshpod's own variables keep the container's values. A session layer that
/// sets or removes one is ignored with a warning that names it.
pub(super) fn without_markers(
    mut layer: BTreeMap<String, Option<String>>,
) -> BTreeMap<String, Option<String>> {
    layer.retain(|name, _| {
        let marker = WORKSPACE_MARKERS.contains(&name.as_str());
        if marker {
            progress::emit(
                Level::Warn,
                format_args!("{name} is set by sshpod; the session setting is ignored"),
            );
        }
        !marker
    });
    layer
}

/// The environment of one container hook: the snapshot beneath `session`.
/// When the snapshot would push the hook's private environment past what the
/// provider accepts, an explicit mode fails and the default mode records a
/// failure and runs the hook without it.
pub(super) fn hook_environment(
    cache: &mut UserEnvCache,
    target: &ProbeTarget<'_>,
    session: &BTreeMap<String, Option<String>>,
    stage: &str,
) -> Result<BTreeMap<String, Option<String>>, UserEnvProbeError> {
    let Some(snapshot) = cache.snapshot(target)? else {
        return Ok(effective_environment(None, session));
    };
    let environment = effective_environment(Some(snapshot), session);
    if podman::exec_environment_fits(target.executor, &environment) {
        return Ok(environment);
    }
    let failure = ProbeFailure::Undeliverable {
        stage: stage.to_owned(),
    };
    if target.setting.source == ProbeSource::Explicit {
        return Err(target.error(failure));
    }
    cache.fallback.record(target, &failure);
    Ok(effective_environment(None, session))
}

/// `sshpod exec` on an SSH provider neither runs nor applies the probe: its
/// stdin belongs to the command, and no private transport exists for the
/// values. Debug logging exposes this diagnostic without cluttering scripts.
pub(super) fn skip_for_ssh_exec(setting: ProbeSetting, provider: &str) {
    if setting.shell().is_some() {
        progress::emit(
            Level::Debug,
            format_args!(
                "[{provider}] userEnvProbe {} is not applied to sshpod exec on SSH providers; hooks and interactive sessions use it",
                setting.mode.as_str(),
            ),
        );
    }
}

pub(super) fn effective_environment(
    snapshot: Option<&BTreeMap<String, String>>,
    session: &BTreeMap<String, Option<String>>,
) -> BTreeMap<String, Option<String>> {
    let mut environment = snapshot
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect::<BTreeMap<_, _>>();
    environment.extend(
        session
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    environment
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::PathBuf, process::Command};

    use anyhow::{Context, Result, ensure};

    use super::{
        ProbeSetting, ProbeSource, ProbeTarget, UserEnvCache, deliverable, effective_environment,
        without_markers,
    };
    use crate::{
        devcontainer::{ConfigOrigin, UserEnvProbe, parse_bytes},
        provider::{Executor, Provider},
    };

    fn layer(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn records_whether_the_mode_was_configured() -> Result<()> {
        for (document, mode, source) in [
            (
                r#"{"image":"a"}"#,
                UserEnvProbe::LoginInteractiveShell,
                ProbeSource::Default,
            ),
            (
                r#"{"image":"a","userEnvProbe":"none"}"#,
                UserEnvProbe::None,
                ProbeSource::Explicit,
            ),
            (
                r#"{"image":"a","userEnvProbe":"loginShell"}"#,
                UserEnvProbe::LoginShell,
                ProbeSource::Explicit,
            ),
            (
                r#"{"image":"a","userEnvProbe":"interactiveShell"}"#,
                UserEnvProbe::InteractiveShell,
                ProbeSource::Explicit,
            ),
            (
                r#"{"image":"a","userEnvProbe":"loginInteractiveShell"}"#,
                UserEnvProbe::LoginInteractiveShell,
                ProbeSource::Explicit,
            ),
        ] {
            let config = parse_bytes(
                ConfigOrigin::from_path(PathBuf::from("probe.json"), None),
                document.as_bytes(),
            )?
            .validate()?;
            assert_eq!(ProbeSetting::of(&config), ProbeSetting { mode, source });
            assert_eq!(
                ProbeSetting::with_image(&config, Some(UserEnvProbe::InteractiveShell)),
                if source == ProbeSource::Default {
                    ProbeSetting {
                        mode: UserEnvProbe::InteractiveShell,
                        source: ProbeSource::Image,
                    }
                } else {
                    ProbeSetting { mode, source }
                }
            );
            assert_eq!(
                ProbeSetting::of(&config).shell().is_none(),
                mode == UserEnvProbe::None
            );
        }
        Ok(())
    }

    #[test]
    fn session_layers_override_the_snapshot_and_null_removes() {
        let snapshot = [
            ("PATH", "/probe/bin:/usr/bin"),
            ("PROBED", "kept"),
            ("REMOVED", "probe"),
            ("OVERRIDDEN", "probe"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
        let mut session = layer(&[
            ("REMOVED", None),
            ("OVERRIDDEN", Some("remoteEnv")),
            ("FROM_FILE", Some("file")),
        ]);
        // Session env files, then --env, extend remoteEnv in this order.
        session.extend(layer(&[
            ("FROM_FILE", Some("--env")),
            ("REMOVED", Some("back")),
        ]));
        assert_eq!(
            effective_environment(Some(&snapshot), &session),
            layer(&[
                ("FROM_FILE", Some("--env")),
                ("OVERRIDDEN", Some("remoteEnv")),
                ("PATH", Some("/probe/bin:/usr/bin")),
                ("PROBED", Some("kept")),
                ("REMOVED", Some("back")),
            ])
        );
        assert_eq!(
            effective_environment(None, &layer(&[("GONE", None)])),
            layer(&[("GONE", None)])
        );
    }

    #[test]
    fn markers_and_probe_bookkeeping_never_leave_the_container_values() {
        let captured = [
            ("SSHPOD", "false"),
            ("SSHPOD_WORKSPACE_ID", "other"),
            ("SSHPOD_WORKSPACE_UID", "x"),
            ("REMOTE_CONTAINERS", "false"),
            ("PWD", "/home/dev"),
            ("OLDPWD", "/"),
            ("SHLVL", "2"),
            ("_", "/usr/bin/env"),
            ("KEPT", "yes"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
        assert_eq!(
            deliverable(captured),
            BTreeMap::from([("KEPT".to_owned(), "yes".to_owned())])
        );
        assert_eq!(
            without_markers(layer(&[
                ("SSHPOD", None),
                ("SSHPOD_WORKSPACE_ID", Some("x")),
                ("REMOTE_CONTAINERS", Some("false")),
                ("MODE", Some("kept")),
            ])),
            layer(&[("MODE", Some("kept"))])
        );
    }

    #[test]
    fn drops_values_that_would_become_process_arguments() {
        let exact = "x".repeat(32 * 1024);
        let long = "x".repeat(32 * 1024 + 1);
        let captured = [
            ("LINE", "a\nb"),
            ("RETURN", "a\rb"),
            ("LONG", long.as_str()),
            ("EXACT", exact.as_str()),
            ("FITS", "fine"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
        assert_eq!(
            deliverable(captured),
            BTreeMap::from([
                ("EXACT".to_owned(), exact.clone()),
                ("FITS".to_owned(), "fine".to_owned())
            ])
        );
    }

    struct Probe {
        root: PathBuf,
        executor: Executor,
    }

    impl Probe {
        fn new(answer: &str) -> Result<Self> {
            let output = Command::new("mktemp").arg("-d").output()?;
            ensure!(output.status.success(), "mktemp failed");
            let root = PathBuf::from(String::from_utf8(output.stdout)?.trim());
            let podman = root.join("podman");
            // Other test threads can fork while a file is open for writing;
            // CLOEXEC acts only at exec and that copy can cause ETXTBSY. A
            // separate writer keeps executable setup out of those forks.
            let written = Command::new("/bin/sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
                    "sh",
                    &format!("#!/bin/sh\necho \"$4\" >> \"${{0%/*}}/probes\"\n{answer}\n"),
                ])
                .arg(&podman)
                .status()?;
            ensure!(written.success(), "could not write the probe fixture");
            let executor = Executor::new("local", &Provider::Local { podman });
            Ok(Self { root, executor })
        }

        fn target(&self, container: &'static str, source: ProbeSource) -> ProbeTarget<'_> {
            ProbeTarget {
                executor: &self.executor,
                container,
                user: Some("dev"),
                workspace: "demo",
                setting: ProbeSetting {
                    mode: UserEnvProbe::LoginShell,
                    source,
                },
            }
        }

        fn probes(&self) -> String {
            fs::read_to_string(self.root.join("probes")).unwrap_or_default()
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn probes_once_per_container_until_invalidated() -> Result<()> {
        let probe =
            Probe::new(r"printf 'SSHPOD_USER_ENV_BEGIN\000TOOL=on\000SSHPOD_USER_ENV_END\000'")?;
        let mut cache = UserEnvCache::default();
        let target = probe.target("first", ProbeSource::Explicit);
        for _ in 0..3 {
            let snapshot = cache
                .snapshot(&target)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .context("snapshot")?;
            assert_eq!(snapshot.get("TOOL").map(String::as_str), Some("on"));
        }
        assert_eq!(probe.probes(), "first\n");
        cache.invalidate();
        cache
            .snapshot(&target)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        cache
            .snapshot(&probe.target("second", ProbeSource::Explicit))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(probe.probes(), "first\nfirst\nsecond\n");
        let none = ProbeTarget {
            setting: ProbeSetting {
                mode: UserEnvProbe::None,
                source: ProbeSource::Explicit,
            },
            ..probe.target("third", ProbeSource::Explicit)
        };
        assert!(
            cache
                .snapshot(&none)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .is_none()
        );
        assert_eq!(probe.probes(), "first\nfirst\nsecond\n");
        Ok(())
    }

    #[test]
    fn explicit_failures_fail_and_default_failures_continue_once() -> Result<()> {
        let probe = Probe::new(
            r"printf 'CANARY SSHPOD_USER_ENV_BEGIN\000SECRET=CANARY\000'; echo CANARY >&2; exit 3",
        )?;
        let error = UserEnvCache::default()
            .snapshot(&probe.target("cid", ProbeSource::Explicit))
            .err()
            .context("explicit probe failure must fail")?;
        let message = format!("{error} {error:?}");
        assert!(
            message.starts_with(
                r#"userEnvProbe loginShell failed for workspace "demo" on provider "local": the shell exited unsuccessfully"#
            ),
            "{message}"
        );
        assert!(message.contains("fix shell startup or set userEnvProbe to none"));
        assert!(!message.contains("CANARY"), "{message}");

        let mut cache = UserEnvCache::default();
        let target = probe.target("cid", ProbeSource::Default);
        assert!(
            cache
                .snapshot(&target)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .is_none()
        );
        assert!(
            cache
                .snapshot(&target)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .is_none()
        );
        assert!(cache.fallback.warned);
        assert!(cache.failed(&target), "a default failure stays visible");
        assert!(!cache.failed(&probe.target("other", ProbeSource::Default)));
        assert_eq!(probe.probes(), "cid\ncid\n");
        Ok(())
    }

    #[test]
    fn a_default_failure_outlives_invalidation_until_a_fresh_probe_succeeds() -> Result<()> {
        let probe = Probe::new(
            r#"if [ -e "$(dirname "$0")/fixed" ]; then printf 'SSHPOD_USER_ENV_BEGIN\000TOOL=on\000SSHPOD_USER_ENV_END\000'; else exit 3; fi"#,
        )?;
        let mut cache = UserEnvCache::default();
        let target = probe.target("cid", ProbeSource::Default);
        let other = probe.target("other", ProbeSource::Default);
        assert!(
            cache
                .snapshot(&target)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .is_none()
        );
        cache.invalidate();
        assert!(cache.failed(&target), "invalidation keeps the failure");

        fs::write(probe.root.join("fixed"), "")?;
        cache
            .snapshot(&other)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .context("snapshot")?;
        assert!(cache.failed(&target), "another target does not clear it");
        cache
            .snapshot(&target)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .context("snapshot")?;
        assert!(!cache.failed(&target));
        assert_eq!(probe.probes(), "cid\nother\ncid\n");
        Ok(())
    }

    #[test]
    fn a_cached_default_failure_fails_once_the_mode_is_explicit() -> Result<()> {
        let probe = Probe::new("exit 3")?;
        let mut cache = UserEnvCache::default();
        assert!(
            cache
                .snapshot(&probe.target("cid", ProbeSource::Default))
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .is_none()
        );
        let error = cache
            .snapshot(&probe.target("cid", ProbeSource::Explicit))
            .err()
            .context("an explicit mode must fail on the cached failure")?;
        assert!(
            error
                .to_string()
                .starts_with("userEnvProbe loginShell failed"),
            "{error}"
        );
        assert_eq!(probe.probes(), "cid\n");
        Ok(())
    }

    #[test]
    fn a_snapshot_is_never_reused_on_another_provider_with_the_same_container_id() -> Result<()> {
        let answer = |canary: &str| {
            format!(r"printf 'SSHPOD_USER_ENV_BEGIN\000TOOL={canary}\000SSHPOD_USER_ENV_END\000'")
        };
        let first = Probe::new(&answer("first-canary"))?;
        let second = Probe::new(&answer("second-canary"))?;
        // Same provider name with another record, then another name for the
        // first record.
        let renamed = Executor::new("other", first.executor.provider());
        let mut cache = UserEnvCache::default();
        for (target, expected) in [
            (first.target("cid", ProbeSource::Explicit), "first-canary"),
            (second.target("cid", ProbeSource::Explicit), "second-canary"),
            (
                ProbeTarget {
                    executor: &renamed,
                    ..first.target("cid", ProbeSource::Explicit)
                },
                "first-canary",
            ),
        ] {
            let snapshot = cache
                .snapshot(&target)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .context("snapshot")?;
            assert_eq!(snapshot.get("TOOL").map(String::as_str), Some(expected));
        }
        assert_eq!(first.probes(), "cid\ncid\n");
        assert_eq!(second.probes(), "cid\n");
        Ok(())
    }
}
