use std::{ffi::OsStr, fs, path::PathBuf, process};

use anyhow::Context;

use super::{Config, Store, store::config_path_from};
use crate::provider::{Provider, default_local_podman, default_ssh_podman};

fn test_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("sshpod-config-{}-{name}", process::id()))
}

fn parse(name: &str, yaml: &str) -> anyhow::Result<Config> {
    let directory = test_path(name);
    let path = directory.join("config.yaml");
    fs::create_dir_all(&directory)?;
    fs::write(&path, yaml)?;
    let result = Config::load_from(&path);
    fs::remove_dir_all(directory)?;
    result
}

fn parse_error(name: &str, yaml: &str) -> anyhow::Result<anyhow::Error> {
    match parse(name, yaml) {
        Ok(_) => anyhow::bail!("config {name} should be invalid"),
        Err(error) => Ok(error),
    }
}

#[test]
fn resolves_xdg_config_home() -> anyhow::Result<()> {
    assert_eq!(
        config_path_from(Some(OsStr::new("/xdg")), Some(OsStr::new("/home/me")))?,
        PathBuf::from("/xdg/sshpod/config.yaml")
    );
    Ok(())
}

#[test]
fn falls_back_to_home_for_missing_empty_or_relative_xdg() -> anyhow::Result<()> {
    let expected = PathBuf::from("/home/me/.config/sshpod/config.yaml");
    for xdg in [None, Some(OsStr::new("")), Some(OsStr::new("relative"))] {
        assert_eq!(
            config_path_from(xdg, Some(OsStr::new("/home/me")))?,
            expected
        );
    }
    Ok(())
}

#[test]
fn parses_minimal_local_provider_with_defaults() -> anyhow::Result<()> {
    let config = parse(
        "minimal-local",
        "defaultProvider: local\nproviders:\n  local:\n    type: local\n",
    )?;
    assert_eq!(
        config.provider("local"),
        Some(&Provider::Local {
            podman: default_local_podman()
        })
    );
    assert_eq!(
        config.default_provider()?.map(|(name, _)| name),
        Some("local")
    );
    Ok(())
}

#[test]
fn parses_minimal_ssh_provider_with_defaults() -> anyhow::Result<()> {
    let config = parse(
        "minimal-ssh",
        "providers:\n  sandbox:\n    type: ssh\n    host: sandbox\n",
    )?;
    assert_eq!(
        config.provider("sandbox"),
        Some(&Provider::Ssh {
            host: "sandbox".to_owned(),
            podman: default_ssh_podman(),
            ssh_args: Vec::new(),
        })
    );
    Ok(())
}

#[test]
fn parses_explicit_podman_and_ssh_arguments() -> anyhow::Result<()> {
    let config = parse(
        "explicit-fields",
        "providers:\n  local:\n    type: local\n    podman: /usr/bin/podman\n  infra-vm:\n    type: ssh\n    host: devops@infra\n    podman: docker\n    sshArgs:\n      - -A\n",
    )?;
    assert_eq!(config.providers.len(), 2);
    assert_eq!(
        config.provider("local").context("missing local")?.podman(),
        "/usr/bin/podman"
    );
    assert_eq!(
        config.provider("infra-vm"),
        Some(&Provider::Ssh {
            host: "devops@infra".to_owned(),
            podman: "docker".to_owned(),
            ssh_args: vec!["-A".to_owned()],
        })
    );
    Ok(())
}

#[test]
fn rejects_invalid_default_provider() -> anyhow::Result<()> {
    let error = parse_error(
        "invalid-default",
        "defaultProvider: missing\nproviders:\n  local:\n    type: local\n",
    )?;
    assert!(format!("{error:#}").contains("default provider \"missing\" does not exist"));
    Ok(())
}

#[test]
fn rejects_ssh_provider_without_host() -> anyhow::Result<()> {
    let error = parse_error("missing-host", "providers:\n  sandbox:\n    type: ssh\n")?;
    let diagnostic = format!("{error:#}");
    assert!(diagnostic.contains("host"), "{diagnostic}");
    Ok(())
}

#[test]
fn rejects_empty_provider_names_and_hosts() -> anyhow::Result<()> {
    let name_error = parse_error("empty-name", "providers:\n  \"\":\n    type: local\n")?;
    assert!(format!("{name_error:#}").contains("provider name"));

    let host_error = parse_error(
        "empty-host",
        "providers:\n  sandbox:\n    type: ssh\n    host: \"   \"\n",
    )?;
    assert!(format!("{host_error:#}").contains("requires \"host\""));
    Ok(())
}

#[test]
fn rejects_unknown_provider_fields_types_and_duplicate_names() {
    for (name, yaml) in [
        (
            "unknown-field",
            "providers:\n  local:\n    type: local\n    host: unexpected\n",
        ),
        ("unknown-type", "providers:\n  local:\n    type: plugin\n"),
        (
            "duplicate-provider",
            "providers:\n  local:\n    type: local\n  local:\n    type: local\n",
        ),
    ] {
        assert!(parse(name, yaml).is_err());
    }
}

#[test]
fn parses_yaml_11_boolean_spellings_as_strings() -> anyhow::Result<()> {
    for host in ["no", "yes", "on", "off", "n", "y"] {
        let config = parse(
            &format!("bool-host-{host}"),
            &format!("providers:\n  sandbox:\n    type: ssh\n    host: {host}\n"),
        )?;
        let Some(Provider::Ssh { host: parsed, .. }) = config.provider("sandbox") else {
            anyhow::bail!("expected an SSH provider for host spelling {host:?}");
        };
        assert_eq!(parsed, host);
    }
    Ok(())
}

#[test]
fn reports_malformed_yaml_with_path() -> anyhow::Result<()> {
    let error = parse_error("malformed", "providers: [\n")?;
    let diagnostic = format!("{error:#}");
    assert!(diagnostic.contains("failed to parse sshpod config"));
    assert!(diagnostic.contains("config.yaml"));
    Ok(())
}

#[test]
fn allows_future_top_level_sections() -> anyhow::Result<()> {
    let config = parse(
        "future-section",
        "providers:\n  local:\n    type: local\ndefaults:\n  futureValue: true\n",
    )?;
    assert!(config.provider("local").is_some());
    Ok(())
}

#[test]
fn yaml_round_trip_preserves_providers_and_workspaces() -> anyhow::Result<()> {
    let directory = test_path("round-trip");
    let path = directory.join("config.yaml");
    let mut config = Config {
        default_provider: Some("local".to_owned()),
        ..Config::default()
    };
    config.add_provider(
        "local",
        Provider::Local {
            podman: default_local_podman(),
        },
    )?;
    config.add_provider(
        "sandbox",
        Provider::Ssh {
            host: "sandbox".to_owned(),
            podman: default_ssh_podman(),
            ssh_args: vec!["-A".to_owned()],
        },
    )?;
    config.save_to(&path)?;
    assert!(path.exists());
    assert_eq!(Config::load_from(&path)?, config);
    let yaml = fs::read_to_string(&path)?;
    assert!(yaml.starts_with("---\n"));
    assert!(yaml.contains("defaultProvider: local"));
    assert!(yaml.contains("sshArgs:"));
    assert!(!yaml.contains("podman: podman"));
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn refuses_to_delete_the_default_provider() -> anyhow::Result<()> {
    let mut config = Config {
        default_provider: Some("local".to_owned()),
        ..Config::default()
    };
    config.add_provider(
        "local",
        Provider::Local {
            podman: default_local_podman(),
        },
    )?;
    assert!(config.delete_provider("local").is_err());
    assert!(config.provider("local").is_some());
    Ok(())
}

#[test]
fn missing_config_does_not_create_files_or_directories() -> anyhow::Result<()> {
    let directory = test_path("missing");
    let path = directory.join("sshpod/config.yaml");
    assert_eq!(Config::load_from(&path)?, Config::default());
    assert!(!directory.exists());
    Ok(())
}

#[test]
fn store_loads_workspace_provider_associations() -> anyhow::Result<()> {
    let directory = test_path("workspace");
    let path = directory.join("config.yaml");
    fs::create_dir_all(&directory)?;
    fs::write(
        &path,
        "providers:\n  local:\n    type: local\n  sandbox:\n    type: ssh\n    host: sandbox\nworkspaces:\n  permesi:\n    targets:\n      local:\n        source: /projects/permesi\n      sandbox:\n        source: git@github.com:permesi/permesi.git\n        devcontainer: .devcontainer/rust/devcontainer.json\n",
    )?;
    let mut config = Store::new(path).load()?;
    assert_eq!(config.providers.len(), 2);
    assert_eq!(
        config
            .workspaces
            .get("permesi")
            .context("missing permesi workspace")?
            .targets
            .len(),
        2
    );
    config.delete_provider("sandbox")?;
    assert_eq!(
        config
            .workspaces
            .get("permesi")
            .context("missing permesi workspace")?
            .targets
            .len(),
        1
    );
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn keeps_extended_target_fields_out_of_legacy_bindings() -> anyhow::Result<()> {
    #[derive(serde::Deserialize)]
    struct LegacyConfig {
        workspaces: std::collections::BTreeMap<String, LegacyWorkspace>,
    }

    #[derive(serde::Deserialize)]
    struct LegacyWorkspace {
        targets: std::collections::BTreeMap<String, LegacyTarget>,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct LegacyTarget {
        source: String,
        sync_from: Option<String>,
        sync_pending: Option<String>,
    }

    let content = r"
dotfiles:
  repository: https://example.invalid/files.git
providers:
  remote: {type: ssh, host: work}
workspaces:
  demo:
    targets:
      remote:
        source: git@example.invalid:demo.git
        gitRef: topic
        pendingHook: dotfiles
        inheritDotfiles: true
  old:
    targets:
      remote:
        source: /checkout
        syncFrom: /local-checkout
        syncPending: '0123456789abcdef0123456789abcdef'
";
    let mut config = serde_saphyr::from_str::<Config>(content)?;
    config.apply_target_options();
    config.validate()?;
    let serialized = serde_saphyr::to_string(&config.with_target_options())?;

    let legacy: LegacyConfig = serde_saphyr::from_str(&serialized)?;
    let get = |name| {
        legacy
            .workspaces
            .get(name)
            .and_then(|workspace| workspace.targets.get("remote"))
            .ok_or_else(|| anyhow::anyhow!("missing legacy target"))
    };
    assert_eq!(get("demo")?.source, "git@example.invalid:demo.git");
    assert_eq!(get("old")?.sync_from.as_deref(), Some("/local-checkout"));
    assert!(get("old")?.sync_pending.is_some());

    let mut reloaded: Config = serde_saphyr::from_str(&serialized)?;
    reloaded.apply_target_options();
    assert_eq!(reloaded, config);
    reloaded
        .dotfiles
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("missing dotfiles"))?
        .repository = "https://example.invalid/replacement.git".into();
    assert_eq!(
        reloaded
            .target_dotfiles("demo", "remote")
            .map(|dotfiles| dotfiles.repository.as_str()),
        Some("https://example.invalid/replacement.git"),
    );
    Ok(())
}
