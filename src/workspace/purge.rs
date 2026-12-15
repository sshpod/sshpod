//! Decide checkout eligibility from a saved binding and bounded observations.
//! Only the provider operation holds the authority to rename a verified entry.

use std::{fmt, time::Duration};

use anyhow::{Context, Result};

use super::{ResolvedTarget, source};
use crate::{
    config::{Config, ReceiptProblem, WorkspaceTarget},
    naming, podman,
    provider::{Bounded, Executor, Provider},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reason {
    Compose,
    Local,
    ExplicitPath,
    Ownership,
    Shared,
    Container,
    Volume,
    Worktrees,
    Layout,
    TopLevel,
    NestedRepository,
    Gitfile,
    SpecialFile,
    Scan,
    Limit,
    Mount,
    Volumes,
}

impl Reason {
    /// A provider veto: an established reason to keep the checkout.
    fn from_response(response: &str) -> Option<Self> {
        Some(match response {
            "ownership" => Self::Ownership,
            "shared" => Self::Shared,
            "mount" => Self::Mount,
            "container" => Self::Container,
            "volume" => Self::Volume,
            "worktrees" => Self::Worktrees,
            "layout" => Self::Layout,
            "top" => Self::TopLevel,
            "repository" => Self::NestedRepository,
            "gitfile" => Self::Gitfile,
            "special" => Self::SpecialFile,
            "scan" => Self::Scan,
            "limit" => Self::Limit,
            _ => return None,
        })
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Compose => "Compose target",
            Self::Local => "local source",
            Self::ExplicitPath => "explicit provider path",
            Self::Ownership => "no matching creation receipt",
            Self::Shared => "another binding uses the checkout",
            Self::Container => "another container mounts the checkout",
            Self::Volume => "a named volume stores data in the checkout",
            Self::Worktrees => "linked worktree metadata",
            Self::Layout => "unsupported repository layout",
            Self::TopLevel => "missing or non-directory top-level .git",
            Self::NestedRepository => "nested, bare or separated Git repository",
            Self::Gitfile => {
                "unsupported repository layout: gitfile outside a verified .git/modules directory"
            }
            Self::SpecialFile => "special file in checkout",
            Self::Scan => "cannot read or search checkout directories or metadata",
            Self::Limit => "checkout too large or deep to inspect",
            Self::Mount => "nested mount point",
            Self::Volumes => "volumes are retained",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Guard {
    Ready,
    Risk([u8; 64]),
    Unverifiable([u8; 64]),
    Force,
}

impl Guard {
    fn argument(self) -> Result<String> {
        Ok(match self {
            Self::Ready => "clean".into(),
            Self::Risk(proof) => format!("risk:{}", std::str::from_utf8(&proof)?),
            Self::Unverifiable(proof) => format!("unverifiable:{}", std::str::from_utf8(&proof)?),
            Self::Force => "force".into(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Resource {
    Remove(Guard),
    Keep(Reason),
    Absent,
}

pub(super) struct PurgePlan {
    pub(super) checkout: Resource,
    pub(super) volumes: Resource,
}

/// Where the checkout was when the provider could not verify it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Place {
    Unknown,
    Checkout,
    Quarantine,
}

/// Fixed classifications returned by the provider. A failed observation never
/// substitutes for positive ownership and exclusivity evidence.
#[derive(Clone, Copy)]
enum Observation {
    Verified(Guard),
    Missing,
    Veto(Reason),
    /// Nothing could be verified, which is never a settled reason to keep it.
    Unverified(Place),
}

impl Observation {
    fn parse(response: &str) -> Result<Self, Failure> {
        match response {
            "ready" => return Ok(Self::Verified(Guard::Ready)),
            "absent" => return Ok(Self::Missing),
            "unsafe" => return Ok(Self::Unverified(Place::Unknown)),
            "unsafe:checkout" => return Ok(Self::Unverified(Place::Checkout)),
            "unsafe:quarantine" => return Ok(Self::Unverified(Place::Quarantine)),
            _ => {}
        }
        if let Some(reason) = Reason::from_response(response) {
            return Ok(Self::Veto(reason));
        }
        // A quarantine exists, so the purge must be finished rather than
        // settled with the checkout kept; report what blocks it.
        if let Some(reason) = response.strip_prefix("pending:") {
            return Err(Failure::PendingVeto(
                Reason::from_response(reason).ok_or(Failure::Conflict)?,
            ));
        }
        let (classification, proof) = response.split_once(':').ok_or(Failure::Conflict)?;
        if !proof
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(Failure::Conflict);
        }
        let proof = proof.as_bytes().try_into().map_err(|_| Failure::Conflict)?;
        match classification {
            "risk" => Ok(Self::Verified(Guard::Risk(proof))),
            "unverifiable" => Ok(Self::Verified(Guard::Unverifiable(proof))),
            _ => Err(Failure::Conflict),
        }
    }
}

impl PurgePlan {
    /// Only an established reason keeps the checkout. An unverified
    /// observation stops the purge before anything is stopped or removed.
    fn build(
        record_veto: Option<Reason>,
        observation: Option<Observation>,
        pending: bool,
    ) -> Result<Self, Failure> {
        let checkout = match (record_veto, observation) {
            (Some(reason), _) | (None, Some(Observation::Veto(reason))) => Resource::Keep(reason),
            (None, Some(Observation::Missing)) => Resource::Absent,
            (None, Some(Observation::Verified(guard))) => Resource::Remove(guard),
            (None, Some(Observation::Unverified(place))) if pending => {
                return Err(Failure::Pending(place));
            }
            (None, Some(Observation::Unverified(_)) | None) => return Err(Failure::Unverified),
        };
        Ok(Self {
            checkout,
            volumes: Resource::Keep(Reason::Volumes),
        })
    }
}

pub(super) struct Record<'a> {
    workspace: &'a str,
    target: &'a ResolvedTarget,
    binding: &'a WorkspaceTarget,
    config: &'a Config,
    expected: String,
}

impl<'a> Record<'a> {
    pub(super) fn new(
        workspace: &'a str,
        target: &'a ResolvedTarget,
        config: &'a Config,
    ) -> Result<Self> {
        let binding = config
            .workspaces
            .get(workspace)
            .and_then(|w| w.targets.get(&target.provider_name))
            .context("missing checkout purge binding")?;
        Ok(Self {
            workspace,
            target,
            binding,
            config,
            expected: naming::hashed_checkout_leaf(workspace, &target.provider_name)?,
        })
    }

    /// A purge failure that names the exact retry command for this target.
    pub(super) fn error(&self, failure: Failure) -> anyhow::Error {
        PurgeError {
            failure,
            workspace: self.workspace.to_owned(),
            provider: self.target.provider_name.clone(),
            checkout: self.expected.clone(),
        }
        .into()
    }

    /// A pending purge whose binding no longer qualifies. Only the provider
    /// can tell whether the checkout was already quarantined, so it cannot
    /// settle; name what to change instead.
    fn binding_veto(&self, reason: Reason) -> Failure {
        match self
            .config
            .recorded_name_sharer(self.workspace, &self.target.provider_name)
        {
            Some(sharer) if reason == Reason::Shared => Failure::PendingShared {
                workspace: sharer.workspace.to_owned(),
                provider: sharer.provider.to_owned(),
            },
            _ => Failure::PendingBinding(reason),
        }
    }

    fn keep_reason(&self) -> Option<Reason> {
        if self.target.is_compose {
            return Some(Reason::Compose);
        }
        if !source::uses_checkout(&self.target.provider, &self.target.source) {
            return Some(match self.target.provider {
                Provider::Local { .. } => Reason::Local,
                Provider::Ssh { .. } => Reason::ExplicitPath,
            });
        }
        if self.binding.checkout.as_ref() != Some(&self.expected)
            || self.binding.checkout_token.is_none()
        {
            return Some(Reason::Ownership);
        }
        self.config
            .recorded_name_sharer(self.workspace, &self.target.provider_name)
            .map(|_| Reason::Shared)
    }

    pub(super) fn plan(
        &self,
        executor: &Executor,
        own_id: Option<&str>,
        guard: Guard,
    ) -> Result<PurgePlan> {
        let record_veto = self.keep_reason();
        if record_veto == Some(Reason::Ownership) && self.binding.checkout_token.is_none() {
            let problem = self
                .config
                .receipt_problem(self.workspace, &self.target.provider_name);
            match problem {
                Some(problem) => return Err(self.error(Failure::Receipt(Some(problem)))),
                None if self.binding.purge_pending => {
                    return Err(self.error(Failure::Receipt(None)));
                }
                None => {}
            }
        }
        if let (true, Some(reason)) = (self.binding.purge_pending, record_veto) {
            return Err(self.error(self.binding_veto(reason)));
        }
        let observation = if record_veto.is_none() {
            let response = self.operation(executor, "observe", own_id, guard)?;
            Some(Observation::parse(&response).map_err(|failure| self.error(failure))?)
        } else {
            None
        };
        PurgePlan::build(record_veto, observation, self.binding.purge_pending)
            .map_err(|failure| self.error(failure))
    }

    pub(super) fn remove(&self, executor: &Executor, consent: Guard) -> Result<Resource> {
        if !self.binding.purge_pending || self.keep_reason().is_some() {
            return Err(self.error(Failure::Conflict));
        }
        match self.operation(executor, "remove", None, consent)?.as_str() {
            "removed" => Ok(Resource::Remove(consent)),
            "changed" => Err(self.error(Failure::Changed)),
            response => match Observation::parse(response).map_err(|f| self.error(f))? {
                Observation::Missing => Ok(Resource::Absent),
                Observation::Verified(_) => Err(self.error(Failure::Changed)),
                Observation::Unverified(place) => Err(self.error(Failure::Pending(place))),
                // Without a prefix, a veto means the checkout was never
                // quarantined and was verified at its original path.
                Observation::Veto(reason) => Ok(Resource::Keep(reason)),
            },
        }
    }

    fn operation(
        &self,
        executor: &Executor,
        mode: &str,
        own_id: Option<&str>,
        consent: Guard,
    ) -> Result<String> {
        let token = self
            .binding
            .checkout_token
            .as_ref()
            .context("missing checkout receipt")?;
        // The receipt and the other bindings' paths travel on stdin, NUL
        // terminated. Only their combined byte length travels in argv so
        // even a short read ending exactly between fields is detectable.
        let mut input = Vec::with_capacity(4096);
        input.extend_from_slice(token.as_str().as_bytes());
        input.push(0);
        for alias in self.aliases() {
            input.extend_from_slice(alias.as_bytes());
            input.push(0);
            if input.len() > 32768 {
                return Err(self.error(Failure::Inventory(
                    "the explicit paths of other bindings on this host exceed 32 KiB",
                )));
            }
        }
        // Isolated Python ignores user packages and checkout-local imports.
        // The provider deadline also bounds subprocesses after an SSH disconnect.
        let local_home = if matches!(executor.provider(), Provider::Local { .. }) {
            source::local_checkout_home()?
        } else {
            String::new()
        };
        let args = vec![
            "-c".into(),
            "for tool in python3 timeout; do command -v \"$tool\" >/dev/null || { echo \"missing:$tool\"; exit; }; done; exec timeout -k 2 90 python3 -I -S -c \"$@\"".into(),
            "sshpod-checkout-purge".into(),
            format!("{}\n{}", podman::PURGE_MOUNTS, include_str!("purge_checkout.py")),
            mode.into(), self.expected.clone(),
            if self.binding.purge_pending { "pending" } else { "initial" }.into(),
            consent.argument()?, own_id.unwrap_or_default().into(),
            executor.provider().podman().into_owned(),
            include_str!("purge_git.sh").into(),
            input.len().to_string(),
            local_home,
        ];
        let response = match executor.bounded_probe_with_input(
            "/bin/sh",
            &args,
            &input,
            "checkout purge",
            256,
            Duration::from_secs(100),
        )? {
            Bounded::Completed(output) if output.status.success() => {
                output.stdout.trim_end().to_owned()
            }
            _ => return Err(self.error(Failure::Observation)),
        };
        if let Some(tool) = response.strip_prefix("missing:") {
            let tool = prerequisite(tool).ok_or_else(|| self.error(Failure::Conflict))?;
            return Err(self.error(Failure::Prerequisite(tool)));
        }
        if let Some(cause) = response.strip_prefix("failed:") {
            let cause = inventory(cause).ok_or_else(|| self.error(Failure::Conflict))?;
            return Err(self.error(Failure::Inventory(cause)));
        }
        Ok(response)
    }

    /// Explicit paths on this SSH destination or under any local provider
    /// name. Local providers all run under the same host account.
    fn aliases(&self) -> impl Iterator<Item = &str> {
        let host = self.target.provider.host();
        self.config
            .workspaces
            .iter()
            .flat_map(|(name, workspace)| {
                workspace
                    .targets
                    .iter()
                    .map(move |(provider, other)| (name, provider, other))
            })
            .filter(move |(name, provider, other)| {
                (*name != self.workspace || *provider != &self.target.provider_name)
                    && other.source.starts_with('/')
                    && self
                        .config
                        .provider(provider)
                        .is_some_and(|other| other.host() == host)
            })
            .map(|(_, _, other)| other.source.as_str())
    }
}

/// The provider tools a purge reports by name when they are missing.
fn prerequisite(name: &str) -> Option<&'static str> {
    Some(match name {
        "python3" => "Python 3 (python3)",
        "timeout" => "timeout with -k support",
        "stat" => "stat with -L and -c support",
        "podman" => "the configured Podman executable",
        "git" => "git, which the Git check needs unless --force is given,",
        "id" => "id, which the Git check needs unless --force is given,",
        "mktemp" => "mktemp, which the Git check needs unless --force is given,",
        "rm" => "rm, which the Git check needs unless --force is given,",
        "cp" => "cp, which the Git check needs unless --force is given,",
        "mv" => "mv, which the Git check needs unless --force is given,",
        "ln" => "ln, which the Git check needs unless --force is given,",
        "mkdir" => "mkdir, which the Git check needs unless --force is given,",
        "find" => "find, which the Git check needs unless --force is given,",
        "grep" => "grep, which the Git check needs unless --force is given,",
        "cut" => "cut, which the Git check needs unless --force is given,",
        "cat" => "cat, which the Git check needs unless --force is given,",
        "env" => "env, which the Git check needs unless --force is given,",
        "sha256sum" => "sha256sum, which the Git check needs unless --force is given,",
        _ => return None,
    })
}

/// Observations a purge could not complete, by their fixed provider names.
fn inventory(cause: &str) -> Option<&'static str> {
    Some(match cause {
        "containers" => "podman ps could not list the provider's containers",
        "container-limit" => {
            "the provider has more than 4096 containers, the most a purge inspects"
        }
        "inspect" => {
            "podman container inspect failed, possibly because a container was removed meanwhile"
        }
        "inspect-limit" => "podman container inspect returned more than 16 MiB",
        "malformed-containers" => "podman returned unexpected container data",
        "volumes" => "podman volume inspect --all failed",
        "volume-limit" => "podman volume inspect --all returned more than 4 MiB",
        "malformed-volumes" => "podman returned unexpected volume data",
        "stat" => "stat could not report the checkout's identity",
        _ => return None,
    })
}

/// Why a purge stopped. Each is retryable once its cause is resolved.
#[derive(Debug)]
pub(super) enum Failure {
    Conflict,
    Observation,
    /// The first observation verified nothing; nothing was stopped or removed.
    Unverified,
    Pending(Place),
    PendingVeto(Reason),
    /// Another target records this target's names; that one must go first.
    PendingShared {
        workspace: String,
        provider: String,
    },
    PendingBinding(Reason),
    Changed,
    Prerequisite(&'static str),
    Inventory(&'static str),
    /// A pending purge or a damaged receipt without a usable receipt.
    Receipt(Option<ReceiptProblem>),
}

#[derive(Debug)]
pub(super) struct PurgeError {
    failure: Failure,
    workspace: String,
    provider: String,
    checkout: String,
}

impl fmt::Display for PurgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            failure,
            workspace,
            provider,
            checkout,
        } = self;
        let quarantine = "the private quarantine under ~/.local/share/sshpod/workspaces/.sshpod-owners on the provider";
        let original = format!("~/.local/share/sshpod/workspaces/{checkout} on the provider");
        match failure {
            Failure::Conflict => f.write_str("checkout lock or ownership state changed"),
            Failure::Observation => {
                f.write_str("checkout purge did not return a verified result; check the provider")
            }
            Failure::Changed => {
                f.write_str("checkout Git state changed after container removal; save the work")
            }
            Failure::Unverified => write!(
                f,
                "checkout purge could not verify {original}, so nothing was stopped or removed; check its permissions, symlinks and mounts, or keep it with sshpod delete {workspace} --provider {provider} without --purge"
            ),
            Failure::Pending(Place::Quarantine) => write!(
                f,
                "checkout purge is pending and could not be verified; check permissions and mounts in {quarantine}"
            ),
            Failure::Pending(Place::Checkout) => write!(
                f,
                "checkout purge is pending and could not verify {original}, which was not moved yet; check its permissions, symlinks and mounts"
            ),
            Failure::Pending(Place::Unknown) => write!(
                f,
                "checkout purge is pending and could not be verified; check permissions of {original} and of {quarantine}"
            ),
            Failure::PendingShared {
                workspace: other_workspace,
                provider: other_provider,
            } => write!(
                f,
                "checkout purge is pending, but workspace {other_workspace:?} on provider {other_provider:?} records the same container name or checkout; delete that target with sshpod delete {other_workspace} --provider {other_provider}"
            ),
            Failure::PendingBinding(reason) => write!(
                f,
                "checkout purge is pending, but its saved binding no longer qualifies ({reason}); restore the binding in config.yaml"
            ),
            Failure::PendingVeto(reason) => write!(
                f,
                "checkout purge is pending in {quarantine} and blocked ({reason}); resolve that"
            ),
            Failure::Prerequisite(tool) => write!(
                f,
                "the provider lacks {tool} which checkout purge requires; install it"
            ),
            Failure::Inventory(cause) => write!(
                f,
                "checkout purge could not complete its observation ({cause}), so it decided nothing; fix the cause"
            ),
            Failure::Receipt(problem) => {
                match problem {
                    Some(problem) => write!(
                        f,
                        "the checkout creation receipt for workspace {workspace:?} on provider {provider:?} is unusable: {problem}"
                    )?,
                    None => write!(
                        f,
                        "the checkout purge of workspace {workspace:?} on provider {provider:?} is pending, but its creation receipt is missing from checkout-receipts.yaml"
                    )?,
                }
                return write!(
                    f,
                    "; restore that file beside config.yaml from a backup and retry. To keep the checkout instead, first inspect {quarantine}: preserve its contents, move any quarantined checkout back to {original} without overwriting a replacement, then use rmdir to remove its verified-empty .tree directory. Only then remove the receipt entry and, for a pending purge, purgePending from config.yaml"
                );
            }
        }?;
        write!(
            f,
            "; then retry sshpod delete {workspace} --provider {provider} --purge"
        )
    }
}

impl std::error::Error for PurgeError {}

#[cfg(test)]
mod tests {
    use super::{Failure, Guard, Observation, Place, PurgePlan, Reason, Resource};

    #[test]
    fn purge_requires_both_binding_and_provider_authority() -> Result<(), Failure> {
        let verified = Observation::Verified(Guard::Ready);
        for reason in [
            Reason::Ownership,
            Reason::Local,
            Reason::ExplicitPath,
            Reason::Compose,
            Reason::Shared,
        ] {
            let plan = PurgePlan::build(Some(reason), Some(verified), false)?;
            assert_eq!(plan.checkout, Resource::Keep(reason));
            assert_eq!(plan.volumes, Resource::Keep(Reason::Volumes));
        }
        for reason in [
            Reason::Container,
            Reason::Mount,
            Reason::Worktrees,
            Reason::Layout,
        ] {
            let plan = PurgePlan::build(None, Some(Observation::Veto(reason)), false)?;
            assert_eq!(plan.checkout, Resource::Keep(reason));
        }
        assert_eq!(
            PurgePlan::build(None, Some(verified), false)?.checkout,
            Resource::Remove(Guard::Ready)
        );
        assert!(Observation::parse("unexpected").is_err());
        Ok(())
    }

    #[test]
    fn an_unverified_checkout_is_never_a_settled_reason_to_keep_it() {
        for (response, place) in [
            ("unsafe", Place::Unknown),
            ("unsafe:checkout", Place::Checkout),
            ("unsafe:quarantine", Place::Quarantine),
        ] {
            let observation = Observation::parse(response).ok();
            assert!(matches!(
                PurgePlan::build(None, observation, false),
                Err(Failure::Unverified)
            ));
            assert!(matches!(
                PurgePlan::build(None, observation, true),
                Err(Failure::Pending(found)) if found == place
            ));
        }
        assert!(matches!(
            PurgePlan::build(None, None, false),
            Err(Failure::Unverified)
        ));
        assert!(Observation::parse("unsafe:elsewhere").is_err());
    }

    #[test]
    fn a_pending_purge_names_the_target_that_shares_its_names() -> anyhow::Result<()> {
        use crate::{
            config::{Store, TempDir},
            naming,
            provider::Executor,
        };
        use std::fs;

        let temp = TempDir::new()?;
        let path = temp.path().join("config.yaml");
        // Legacy names fold `a-b`/`c` and `a`/`b-c` together; only a hand
        // edit records one for both targets.
        let legacy = naming::legacy_container_name("a-b", "c");
        fs::write(
            &path,
            format!(
                "providers:\n  c:\n    type: ssh\n    host: alias\n  b-c:\n    type: ssh\n    host: alias\nworkspaces:\n  a-b:\n    targets:\n      c:\n        source: 'git@example.invalid:org/demo.git'\n        purgePending: true\n  a:\n    targets:\n      b-c:\n        source: 'git@example.invalid:org/demo.git'\ntargetOptions:\n  a-b:\n    c:\n      checkout: {}\n      containerName: {legacy}\n  a:\n    b-c:\n      containerName: {legacy}\n",
                naming::hashed_checkout_leaf("a-b", "c")?
            ),
        )?;
        fs::write(
            temp.path().join("checkout-receipts.yaml"),
            "bindings:\n  a-b:\n    c: 0123456789abcdef0123456789abcdef\n",
        )?;
        let config = Store::new(path).load()?;
        let target = super::super::resolve_configured_target(&config, "a-b", Some("c"))?;
        let record = super::Record::new("a-b", &target, &config)?;
        let executor = Executor::new(&target.provider_name, &target.provider);
        let Err(error) = record.plan(&executor, None, Guard::Ready) else {
            anyhow::bail!("a pending purge with a shared name was planned");
        };
        let message = error.to_string();
        assert!(
            message.contains("sshpod delete a --provider b-c")
                && message.contains("retry sshpod delete a-b --provider c --purge"),
            "{message}"
        );
        Ok(())
    }

    #[test]
    fn a_quarantined_veto_is_reported_rather_than_settled() {
        assert!(matches!(
            Observation::parse("pending:container"),
            Err(Failure::PendingVeto(Reason::Container))
        ));
        assert!(matches!(
            Observation::parse("layout"),
            Ok(Observation::Veto(Reason::Layout))
        ));
        assert!(matches!(
            Observation::parse("pending:unknown"),
            Err(Failure::Conflict)
        ));
    }
}
