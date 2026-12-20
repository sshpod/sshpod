use std::fs;

use anyhow::{Context, Result, bail, ensure};

use super::*;
use crate::{
    config::{Dotfiles, Hook, RebuildJournal, lock::tests::TempDir},
    naming,
    provider::Provider,
};

const RETAINED_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER_KEY: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const OTHER_PROJECT: &str = "sshpod-33333333333333333333333333333333";

fn base() -> Result<String> {
    let checkout = naming::hashed_checkout_leaf("demo", "remote")?;
    Ok(format!(
        "---
defaultProvider: local
dotfiles:
  repository: https://example.invalid/dotfiles.git
providers:
  local:
    type: local
    podman: /usr/bin/podman
  remote:
    type: ssh
    host: build
workspaces:
  demo:
    targets:
      local:
        source: /src/demo
      remote:
        source: https://example.invalid/demo.git
  other:
    targets:
      local:
        source: /src/other
targetOptions:
  demo:
    remote:
      gitRef: main
      checkout: {checkout}
  other:
    local:
      compose:
        project: {OTHER_PROJECT}
        file: /src/other/compose.yaml
        fingerprint: compose-v2:{OTHER_KEY}
retainedComposeProjects:
  {RETAINED_KEY}: sshpod-44444444444444444444444444444444
"
    ))
}

fn store_with_base(temp: &TempDir) -> Result<Store> {
    let path = temp.path().join("config.yaml");
    fs::write(&path, base()?)?;
    Ok(Store::new(path))
}

fn target<'a>(config: &'a Config, workspace: &str, provider: &str) -> Option<&'a WorkspaceTarget> {
    config.workspaces.get(workspace)?.targets.get(provider)
}

fn target_mut<'a>(
    config: &'a mut Config,
    workspace: &str,
    provider: &str,
) -> Result<&'a mut WorkspaceTarget> {
    config
        .workspaces
        .get_mut(workspace)
        .and_then(|w| w.targets.get_mut(provider))
        .context("missing fixture target")
}

fn new_binding(source: &str, workspace: &str) -> Result<WorkspaceTarget> {
    Ok(WorkspaceTarget {
        checkout_token: None,
        purge_pending: false,
        agent_generations: Vec::new(),
        secret_mappings: Vec::new(),
        source: source.to_owned(),
        git_ref: None,
        dotfiles: None,
        inherit_dotfiles: false,
        legacy_sync_from: None,
        legacy_sync_pending: None,
        devcontainer: None,
        pending_hook: None,
        post_start: None,
        rebuild: None,
        compose: None,
        container_name: Some(naming::hashed_container_name(workspace, "local")?),
        checkout: None,
        subdir: None,
        physical_subdir: None,
    })
}

/// One operation's commit, staged on the snapshot it loaded when it started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    Insert,
    DotfilesCheckpoint,
    DeleteWithRetention,
    RebuildJournal,
    ProviderAdd,
}

const CHANGES: [Change; 5] = [
    Change::Insert,
    Change::DotfilesCheckpoint,
    Change::DeleteWithRetention,
    Change::RebuildJournal,
    Change::ProviderAdd,
];

impl Change {
    fn stage(self, snapshot: &mut Config) -> Result<()> {
        match self {
            Self::Insert => {
                snapshot
                    .workspaces
                    .entry("fresh".to_owned())
                    .or_default()
                    .targets
                    .insert("local".to_owned(), new_binding("/src/fresh", "fresh")?);
            }
            Self::DotfilesCheckpoint => {
                let binding = target_mut(snapshot, "demo", "local")?;
                binding.pending_hook = Some(Hook::Dotfiles);
                binding.dotfiles = Some(Dotfiles {
                    repository: "https://example.invalid/personal.git".to_owned(),
                    script: None,
                });
            }
            Self::RebuildJournal => {
                let name = naming::hashed_container_name("demo", "remote")?;
                let binding = target_mut(snapshot, "demo", "remote")?;
                binding.container_name = Some(name.clone());
                binding.rebuild = Some(RebuildJournal {
                    token: "0123456789abcdef0123456789abcdef".to_owned(),
                    original: "a".repeat(64),
                    was_running: true,
                    replacement: None,
                    committed: false,
                    container_name: Some(name),
                    image_command: false,
                });
            }
            Self::DeleteWithRetention | Self::ProviderAdd => {}
        }
        Ok(())
    }

    fn commit(self, store: &Store, snapshot: &Config) -> Result<()> {
        match self {
            Self::Insert => store
                .commit_target(snapshot, "fresh", "local", TargetWrite::Insert)
                .map(drop),
            Self::DotfilesCheckpoint => store
                .commit_target(snapshot, "demo", "local", TargetWrite::Update)
                .map(drop),
            Self::RebuildJournal => store
                .commit_target(snapshot, "demo", "remote", TargetWrite::Update)
                .map(drop),
            Self::DeleteWithRetention => store.commit_removal(
                "other",
                "local",
                Some(ComposeRetention {
                    key: OTHER_KEY.to_owned(),
                    project: OTHER_PROJECT.to_owned(),
                }),
            ),
            Self::ProviderAdd => store.commit(|config| {
                config.add_provider(
                    "spare",
                    Provider::Local {
                        podman: "/usr/bin/podman".into(),
                    },
                )
            }),
        }
    }

    fn verify(self, config: &Config) -> Result<()> {
        match self {
            Self::Insert => {
                let binding = target(config, "fresh", "local").context("insert was lost")?;
                ensure!(
                    binding.inherit_dotfiles,
                    "insert ignored the global dotfiles"
                );
            }
            Self::DotfilesCheckpoint => {
                let binding = target(config, "demo", "local").context("demo/local was lost")?;
                ensure!(binding.pending_hook == Some(Hook::Dotfiles));
                ensure!(binding.dotfiles.is_some(), "target dotfiles were lost");
            }
            Self::RebuildJournal => {
                let binding = target(config, "demo", "remote").context("demo/remote was lost")?;
                ensure!(binding.rebuild.is_some(), "rebuild journal was lost");
            }
            Self::DeleteWithRetention => {
                ensure!(!config.workspaces.contains_key("other"), "delete was lost");
                ensure!(
                    config
                        .retained_compose_projects
                        .get(OTHER_KEY)
                        .map(String::as_str)
                        == Some(OTHER_PROJECT),
                    "retention was lost"
                );
            }
            Self::ProviderAdd => {
                ensure!(
                    config.providers.contains_key("spare"),
                    "provider add was lost"
                );
            }
        }
        Ok(())
    }
}

fn verify_untouched(config: &Config, deleted: bool) -> Result<()> {
    ensure!(config.default_provider.as_deref() == Some("local"));
    ensure!(config.dotfiles.is_some(), "global dotfiles were lost");
    ensure!(
        config.retained_compose_projects.contains_key(RETAINED_KEY),
        "an earlier retained project was lost"
    );
    let remote = target(config, "demo", "remote").context("demo/remote was lost")?;
    ensure!(
        remote.git_ref.as_deref() == Some("main"),
        "sibling Git ref was lost"
    );
    ensure!(
        remote.checkout == Some(naming::hashed_checkout_leaf("demo", "remote")?),
        "sibling checkout was lost"
    );
    if !deleted {
        let other = target(config, "other", "local").context("other/local was lost")?;
        ensure!(other.compose.is_some(), "sibling Compose state was lost");
    }
    Ok(())
}

#[test]
fn stale_snapshots_commit_without_losing_each_others_changes_in_either_order() -> Result<()> {
    for first in CHANGES {
        for second in CHANGES {
            if first == second {
                continue;
            }
            let temp = TempDir::new()?;
            let store = store_with_base(&temp)?;
            // Both operations load before either commits.
            let mut early = store.load_locked()?;
            let mut late = store.load_locked()?;
            first.stage(&mut early)?;
            second.stage(&mut late)?;
            first.commit(&store, &early)?;
            second.commit(&store, &late)?;

            let saved = store.load()?;
            for change in [first, second] {
                change
                    .verify(&saved)
                    .with_context(|| format!("{first:?} then {second:?}"))?;
            }
            let deleted = [first, second].contains(&Change::DeleteWithRetention);
            verify_untouched(&saved, deleted)
                .with_context(|| format!("{first:?} then {second:?}"))?;
            let text = fs::read_to_string(store.path())?;
            ensure!(text.contains("targetOptions:"), "{text}");
        }
    }
    Ok(())
}

#[test]
fn removing_a_target_twice_succeeds_and_retention_is_idempotent() -> Result<()> {
    let temp = TempDir::new()?;
    let store = store_with_base(&temp)?;
    let retention = || ComposeRetention {
        key: OTHER_KEY.to_owned(),
        project: OTHER_PROJECT.to_owned(),
    };
    store.commit_removal("other", "local", Some(retention()))?;
    let once = fs::read(store.path())?;
    store.commit_removal("other", "local", Some(retention()))?;
    assert_eq!(fs::read(store.path())?, once);
    store.commit_removal("missing", "local", None)?;
    assert_eq!(fs::read(store.path())?, once);
    Ok(())
}

#[test]
fn the_first_commit_of_a_binding_refuses_a_target_configured_meanwhile() -> Result<()> {
    let temp = TempDir::new()?;
    let store = store_with_base(&temp)?;
    let mut first = store.load_locked()?;
    let mut second = store.load_locked()?;
    Change::Insert.stage(&mut first)?;
    Change::Insert.stage(&mut second)?;
    store.commit_target(&first, "fresh", "local", TargetWrite::Insert)?;
    let Err(error) = store.commit_target(&second, "fresh", "local", TargetWrite::Insert) else {
        bail!("a second insert replaced the target");
    };
    assert!(
        error
            .to_string()
            .contains("configured by another sshpod operation"),
        "{error}"
    );
    // Later checkpoints of the operation that inserted it are upserts.
    target_mut(&mut first, "fresh", "local")?.pending_hook = Some(Hook::PostStart);
    store.commit_target(&first, "fresh", "local", TargetWrite::Update)?;
    let saved = store.load()?;
    let binding = target(&saved, "fresh", "local").context("missing inserted target")?;
    assert_eq!(binding.pending_hook, Some(Hook::PostStart));
    Ok(())
}

#[test]
fn a_new_binding_inherits_dotfiles_from_the_configuration_on_disk() -> Result<()> {
    let temp = TempDir::new()?;
    let store = store_with_base(&temp)?;
    let mut snapshot = store.load_locked()?;
    Change::Insert.stage(&mut snapshot)?;
    store.commit(|config| {
        config.dotfiles = None;
        Ok(())
    })?;
    store.commit_target(&snapshot, "fresh", "local", TargetWrite::Insert)?;
    let saved = store.load()?;
    let binding = target(&saved, "fresh", "local").context("missing inserted target")?;
    assert!(!binding.inherit_dotfiles);
    Ok(())
}

#[test]
fn refuses_a_target_that_records_another_targets_names() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("config.yaml");
    fs::write(
        &path,
        "---
providers:
  local:
    type: local
    podman: /usr/bin/podman
  remote:
    type: ssh
    host: build
workspaces:
  foo.bar:
    targets:
      local:
        source: /src/foo
      remote:
        source: https://example.invalid/foo.git
targetOptions:
  foo.bar:
    local:
      containerName: sshpod-foo-bar-local
    remote:
      checkout: foo-bar-remote
",
    )?;
    let store = Store::new(path);
    let mut snapshot = store.load_locked()?;
    let mut alias = new_binding("/src/alias", "foo-bar")?;
    alias.container_name = Some("sshpod-foo-bar-local".to_owned());
    snapshot
        .workspaces
        .entry("foo-bar".to_owned())
        .or_default()
        .targets
        .insert("local".to_owned(), alias);
    let Err(error) = store.commit_target(&snapshot, "foo-bar", "local", TargetWrite::Insert) else {
        bail!("an aliased container name was recorded");
    };
    let message = error.to_string();
    assert!(
        message.contains("\"foo-bar\"") && message.contains("\"foo.bar\""),
        "{message}"
    );

    let mut snapshot = store.load_locked()?;
    let mut alias = new_binding("https://example.invalid/alias.git", "foo-bar")?;
    alias.container_name = None;
    alias.checkout = Some("foo-bar-remote".to_owned());
    snapshot
        .workspaces
        .entry("foo-bar".to_owned())
        .or_default()
        .targets
        .insert("remote".to_owned(), alias);
    let Err(error) = store.commit_target(&snapshot, "foo-bar", "remote", TargetWrite::Insert)
    else {
        bail!("an aliased checkout was recorded");
    };
    assert!(error.to_string().contains("checkout"), "{error}");
    assert!(!store.load()?.workspaces.contains_key("foo-bar"));
    Ok(())
}

#[test]
fn hashed_names_of_targets_that_sanitize_alike_never_collide() -> Result<()> {
    for (left, right) in [
        (("foo.bar", "local"), ("foo-bar", "local")),
        (("a", "b-c"), ("a-b", "c")),
    ] {
        assert_ne!(
            naming::hashed_container_name(left.0, left.1)?,
            naming::hashed_container_name(right.0, right.1)?
        );
        assert_ne!(
            naming::hashed_checkout_leaf(left.0, left.1)?,
            naming::hashed_checkout_leaf(right.0, right.1)?
        );
    }
    Ok(())
}
