use std::{ffi::OsStr, fmt::Write, fs, path::PathBuf, process};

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
    let observed = config
        .providers
        .get("local")
        .cloned()
        .context("missing local provider")?;
    assert!(config.delete_provider("local", &observed).is_err());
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
    let observed = config
        .providers
        .get("sandbox")
        .cloned()
        .context("missing sandbox provider")?;
    config.delete_provider("sandbox", &observed)?;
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
fn a_delayed_provider_delete_keeps_a_provider_re_added_meanwhile() -> anyhow::Result<()> {
    const CHANGED: &str =
        "provider \"sandbox\" changed while sshpod was deleting it; run the command again";
    let directory = test_path("re-added");
    let path = directory.join("config.yaml");
    fs::create_dir_all(&directory)?;
    fs::write(
        &path,
        "providers:\n  local:\n    type: local\n  sandbox:\n    type: ssh\n    host: sandbox\n",
    )?;
    let store = Store::new(path);
    // `provider delete` observes the provider without a lock, then pauses.
    let observed = store
        .load()?
        .providers
        .remove("sandbox")
        .context("missing sandbox provider")?;
    // Another process deletes the name and adds it back with a new target.
    fs::write(
        store.path(),
        "providers:\n  local:\n    type: local\n  sandbox:\n    type: ssh\n    host: elsewhere\nworkspaces:\n  fresh:\n    targets:\n      sandbox:\n        source: https://example.invalid/fresh.git\n",
    )?;
    let before = fs::read_to_string(store.path())?;

    let Err(error) = store.commit(|config| config.delete_provider("sandbox", &observed)) else {
        anyhow::bail!("deleted a provider re-added meanwhile");
    };
    assert_eq!(error.to_string(), CHANGED);
    assert_eq!(fs::read_to_string(store.path())?, before);
    let saved = store.load()?;
    assert_eq!(
        saved.provider("sandbox").and_then(Provider::host),
        Some("elsewhere")
    );
    assert!(
        saved
            .workspaces
            .get("fresh")
            .is_some_and(|workspace| workspace.targets.contains_key("sandbox"))
    );

    // A provider that is simply gone is refused the same way.
    fs::write(store.path(), "providers:\n  local:\n    type: local\n")?;
    let Err(error) = store.commit(|config| config.delete_provider("sandbox", &observed)) else {
        anyhow::bail!("deleted an absent provider");
    };
    assert_eq!(error.to_string(), CHANGED);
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

#[test]
fn provider_grants_round_trip_canonically_and_stay_scoped() -> anyhow::Result<()> {
    let config = parse(
        "allow-scopes",
        r#"
providers:
  local:
    type: local
    allow: [host-network, "cap-add:net_raw", "cap-add:CAP_NET_RAW"]
  remote:
    type: ssh
    host: vm
    sshArgs: ["-i", "identity file", "-A"]
    allow: [selinux-label-disable]
"#,
    )?;
    let local = config.provider_allow("local").context("local grants")?;
    assert_eq!(local.len(), 2);
    assert!(local.contains(&super::AllowSetting::HostNetwork));
    let remote = config.provider_allow("remote").context("remote grants")?;
    assert_eq!(remote.len(), 1);
    assert!(!remote.contains(&super::AllowSetting::HostNetwork));
    assert_eq!(
        config.provider("remote"),
        Some(&Provider::Ssh {
            host: "vm".into(),
            podman: default_ssh_podman(),
            ssh_args: vec!["-i".into(), "identity file".into(), "-A".into()],
        })
    );
    let directory = test_path("allow-roundtrip");
    let path = directory.join("config.yaml");
    config.save_to(&path)?;
    assert_eq!(Config::load_from(&path)?, config);
    let text = fs::read_to_string(&path)?;
    assert!(text.contains("cap-add:NET_RAW"), "{text}");
    assert!(!text.contains("CAP_NET_RAW"));
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn empty_grants_preserve_legacy_saved_bytes() -> anyhow::Result<()> {
    let directory = test_path("allow-legacy-bytes");
    let path = directory.join("config.yaml");
    let mut config = Config::default();
    config.add_provider(
        "local",
        Provider::Local {
            podman: default_local_podman(),
        },
    )?;
    config.add_provider(
        "remote",
        Provider::Ssh {
            host: "vm".into(),
            podman: "/usr/bin/podman".into(),
            ssh_args: vec!["-A".into()],
        },
    )?;
    config.save_to(&path)?;
    let baseline = fs::read_to_string(&path)?;
    assert_eq!(
        baseline,
        "---\nproviders:\n  local:\n    type: local\n  remote:\n    type: ssh\n    host: vm\n    podman: /usr/bin/podman\n    sshArgs:\n    - -A\n"
    );
    let with_empty = baseline
        .replace("type: local", "type: local\n    allow: []")
        .replace("host: vm", "host: vm\n    allow: []");
    fs::write(&path, with_empty)?;
    let loaded = Config::load_from(&path)?;
    loaded.save_to(&path)?;
    assert_eq!(fs::read_to_string(&path)?, baseline);
    assert_eq!(loaded, config);
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn strict_loader_rejects_malformed_grants_and_duplicate_keys() {
    for (index, value) in [
        "true",
        "host-network",
        "null",
        "{host-network: true}",
        "[true]",
        "[unknown]",
        "[HOST-NETWORK]",
        "[ｈｏｓｔ-network]",
        "[hоst-network]",
        "[cap-add:ＮＥＴ_RAW]",
        "[RAW-RUN-ARGS]",
        "[privileged]",
        "[cap-add:ALL]",
        "[cap-add:cap_sys_admin]",
        "[cap-add:]",
        "[\"host-network\\n\"]",
        "[\"host-network,seccomp-unconfined\"]",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            parse(
                &format!("allow-shape-{index}"),
                &format!("providers:\n  local:\n    type: local\n    allow: {value}\n")
            )
            .is_err(),
            "{value}"
        );
    }
    assert!(
        parse(
            "allow-duplicate-key",
            "providers:\n  local:\n    type: local\n    allow: []\n    allow: [host-network]\n"
        )
        .is_err()
    );
    assert!(
        parse(
            "allow-long",
            &format!(
                "providers:\n  local:\n    type: local\n    allow: [{}]\n",
                "a".repeat(65)
            )
        )
        .is_err()
    );
}

#[test]
fn provider_allow_requires_new_reader_but_empty_lists_do_not() -> anyhow::Result<()> {
    #[derive(serde::Deserialize)]
    struct LegacyConfig {
        providers: std::collections::BTreeMap<String, Provider>,
    }
    let old: LegacyConfig = serde_saphyr::from_str("providers:\n  local: {type: local}\n")?;
    assert_eq!(old.providers.len(), 1);
    assert!(
        serde_saphyr::from_str::<LegacyConfig>(
            "providers:\n  local: {type: local, allow: [host-network]}\n"
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn invalid_allow_diagnostics_do_not_echo_environment_defaults() -> anyhow::Result<()> {
    for (index, entry) in [
        "${localEnv:TOKEN:SENTINEL_DEFAULT}",
        "${env:TOKEN:SENTINEL_DEFAULT",
        "${containerEnv:TOKEN:SENTINEL_DEFAULT}",
    ]
    .into_iter()
    .enumerate()
    {
        let error = parse_error(
            &format!("allow-redaction-{index}"),
            &format!("providers:\n  local:\n    type: local\n    allow: ['{entry}']\n"),
        )?;
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("unknown allow entry"), "{diagnostic}");
        assert!(diagnostic.contains("config.yaml"), "{diagnostic}");
        assert!(!diagnostic.contains("SENTINEL_DEFAULT"), "{diagnostic}");
    }
    Ok(())
}

#[test]
fn invalid_allow_shape_does_not_echo_the_scalar() -> anyhow::Result<()> {
    let error = parse_error(
        "allow-scalar-redaction",
        "providers:\n  local:\n    type: local\n    allow: '${localEnv:TOKEN:SENTINEL_DEFAULT}'\n",
    )?;
    let diagnostic = format!("{error:#}");
    assert!(diagnostic.contains("sequence"), "{diagnostic}");
    assert!(!diagnostic.contains("SENTINEL_DEFAULT"), "{diagnostic}");
    Ok(())
}

#[test]
fn workspace_checkpoints_cannot_supply_provider_grants() -> anyhow::Result<()> {
    for (name, checkpoint) in [
        ("target", "        allow: [host-network]\n".to_owned()),
        (
            "rebuild",
            format!(
                "        rebuild:\n          token: '{}'\n          original: '{}'\n          wasRunning: false\n          committed: false\n          allow: [host-network]\n",
                "0".repeat(32),
                "a".repeat(64)
            ),
        ),
    ] {
        let error = parse_error(
            &format!("checkpoint-allow-{name}"),
            &format!(
                "providers:\n  local: {{type: local}}\nworkspaces:\n  demo:\n    targets:\n      local:\n        source: /checkout\n{checkpoint}"
            ),
        )?;
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains("unknown field `allow`"), "{diagnostic}");
    }
    Ok(())
}

#[test]
fn rebuild_journals_default_and_round_trip_the_image_command() -> anyhow::Result<()> {
    let journal = |extra: &str| {
        format!(
            "providers:\n  local: {{type: local}}\nworkspaces:\n  demo:\n    targets:\n      local:\n        source: /checkout\n        rebuild:\n          token: '{}'\n          original: '{}'\n          wasRunning: true\n          replacement: null\n          committed: false\n{extra}",
            "0".repeat(32),
            "a".repeat(64)
        )
    };
    let image_command = |config: &Config| {
        config
            .workspaces
            .get("demo")
            .and_then(|workspace| workspace.targets.get("local"))
            .and_then(|target| target.rebuild.as_ref())
            .map(|journal| journal.image_command)
    };
    // Journals written before the field existed never had such a replacement.
    let legacy = parse("journal-legacy", &journal(""))?;
    assert_eq!(image_command(&legacy), Some(false));
    let current = parse("journal-image", &journal("          imageCommand: true\n"))?;
    assert_eq!(image_command(&current), Some(true));

    let directory = test_path("journal-image-save");
    let path = directory.join("config.yaml");
    let store = Store::new(path.clone());
    store.save(&legacy)?;
    let legacy_saved = fs::read_to_string(&path)?;
    store.save(&current)?;
    let saved = fs::read_to_string(&path)?;
    let reloaded = Config::load_from(&path);
    fs::remove_dir_all(directory)?;
    assert!(!legacy_saved.contains("imageCommand"), "{legacy_saved}");
    assert!(saved.contains("imageCommand: true"), "{saved}");
    assert_eq!(reloaded?, current);
    Ok(())
}

const RECORDED: &str = "providers:
  remote:
    type: ssh
    host: my-alias
workspaces:
  a.b:
    targets:
      remote:
        source: git@example.invalid:org/demo.git
targetOptions:
  a.b:
    remote:
      containerName: sshpod-a-b-remote.fd8565313c1084fea8ce8807
      checkout: a-b-remote
";

#[test]
fn recorded_names_parse_and_survive_a_save() -> anyhow::Result<()> {
    let config = parse("recorded-names", RECORDED)?;
    let target = config
        .workspaces
        .get("a.b")
        .and_then(|workspace| workspace.targets.get("remote"))
        .context("missing target")?;
    assert_eq!(
        target.container_name.as_deref(),
        Some("sshpod-a-b-remote.fd8565313c1084fea8ce8807")
    );
    assert_eq!(target.checkout.as_deref(), Some("a-b-remote"));

    let directory = test_path("recorded-names-save");
    let path = directory.join("config.yaml");
    Store::new(path.clone()).save(&config)?;
    let saved = fs::read_to_string(&path)?;
    let reloaded = Config::load_from(&path);
    fs::remove_dir_all(directory)?;
    assert!(saved.contains("containerName: sshpod-a-b-remote.fd8565313c1084fea8ce8807"));
    assert!(saved.contains("checkout: a-b-remote"));
    assert_eq!(reloaded?, config);
    Ok(())
}

#[test]
fn compose_state_accepts_known_fingerprint_versions_and_survives_a_save() -> anyhow::Result<()> {
    let digest = "0123456789abcdef".repeat(4);
    let state = |fingerprint: &str| {
        format!(
            "{RECORDED}      compose:\n        project: sshpod-{}\n        file: /src/compose.yaml\n        fingerprint: {fingerprint}\n",
            "1".repeat(32)
        )
    };
    for version in [
        "compose-v1",
        "compose-v2",
        "compose-v3",
        "compose-features-v1",
    ] {
        let mut input = state(&format!("{version}:{digest}"));
        if version == "compose-features-v1" {
            writeln!(input, "        feature_image: {digest}")?;
        }
        let config = parse(version, &input)?;
        let directory = test_path(&format!("{version}-save"));
        let path = directory.join("config.yaml");
        Store::new(path.clone()).save(&config)?;
        let saved = fs::read_to_string(&path)?;
        let reloaded = Config::load_from(&path);
        fs::remove_dir_all(directory)?;
        let parsed: serde_json::Value = serde_saphyr::from_str(&saved)?;
        assert_eq!(
            parsed
                .pointer("/targetOptions/a.b/remote/compose/fingerprint")
                .and_then(serde_json::Value::as_str),
            Some(format!("{version}:{digest}").as_str())
        );
        assert_eq!(reloaded?, config);
    }
    for fingerprint in [
        format!("compose-v4:{digest}"),
        format!("compose-v3:{}", "0".repeat(63)),
        "compose-v3".to_owned(),
    ] {
        let error = parse_error("compose-invalid", &state(&fingerprint))?;
        assert!(
            format!("{error:#}").contains("invalid Compose state"),
            "{error:#}"
        );
    }
    Ok(())
}

#[test]
fn rejects_recorded_names_that_belong_to_another_target() -> anyhow::Result<()> {
    for (name, from, to, message) in [
        (
            "foreign-hashed-name",
            "sshpod-a-b-remote.fd8565313c1084fea8ce8807",
            "sshpod-a-b-remote.49edf62220f458b6712e0db7",
            "invalid recorded container name",
        ),
        (
            "arbitrary-name",
            "sshpod-a-b-remote.fd8565313c1084fea8ce8807",
            "other",
            "invalid recorded container name",
        ),
        (
            "foreign-hashed-leaf",
            "checkout: a-b-remote",
            "checkout: a-b-remote.49edf62220f458b6712e0db7",
            "invalid recorded checkout",
        ),
        (
            "traversing-leaf",
            "checkout: a-b-remote",
            "checkout: ../a-b-remote",
            "invalid recorded checkout",
        ),
        (
            "empty-leaf",
            "checkout: a-b-remote",
            "checkout: ''",
            "invalid recorded checkout",
        ),
    ] {
        let error = parse_error(name, &RECORDED.replace(from, to))?;
        assert!(format!("{error:#}").contains(message), "{name}: {error:#}");
    }
    let journal = RECORDED.replace(
        "        source: git@example.invalid:org/demo.git\n",
        "        source: git@example.invalid:org/demo.git\n        rebuild:\n          token: 0123456789abcdef0123456789abcdef\n          original: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n          wasRunning: true\n          replacement: null\n          committed: false\n          containerName: sshpod-a-b-remote.49edf62220f458b6712e0db7\n",
    );
    let error = parse_error("foreign-journal-name", &journal)?;
    assert!(format!("{error:#}").contains("invalid recorded container name"));
    let legacy_journal = journal.replace(
        "sshpod-a-b-remote.49edf62220f458b6712e0db7",
        "sshpod-a-b-remote",
    );
    let error = parse_error("mismatched-journal-name", &legacy_journal)?;
    assert!(
        format!("{error:#}").contains("but its rebuild journal names"),
        "{error:#}"
    );
    parse(
        "legacy-journal-name",
        &legacy_journal.replace(
            "containerName: sshpod-a-b-remote.fd8565313c1084fea8ce8807",
            "containerName: sshpod-a-b-remote",
        ),
    )?;
    let error = parse_error(
        "unnamed-journal-for-recorded-target",
        &legacy_journal.replace("          containerName: sshpod-a-b-remote\n", ""),
    )?;
    assert!(
        format!("{error:#}").contains("rebuild journal records no container name"),
        "{error:#}"
    );
    parse(
        "unrecorded-legacy-journal-name",
        &legacy_journal.replace(
            "      containerName: sshpod-a-b-remote.fd8565313c1084fea8ce8807\n",
            "",
        ),
    )?;
    Ok(())
}

#[test]
fn recorded_names_are_accepted_only_in_target_options() -> anyhow::Result<()> {
    let inline = RECORDED.replace(
        "        source: git@example.invalid:org/demo.git\n",
        "        source: git@example.invalid:org/demo.git\n        containerName: sshpod-a-b-remote\n",
    );
    parse_error("inline-container-name", &inline)?;
    Ok(())
}

const SUBDIR: &str = "providers:
  local:
    type: local
  remote:
    type: ssh
    host: my-alias
workspaces:
  api:
    targets:
      remote:
        source: git@example.invalid:org/monorepo.git
targetOptions:
  api:
    remote:
      checkout: api-remote
      subdir: services/api
      physicalSubdir: svc/api
";

#[test]
fn workspace_subdirectories_round_trip_through_target_options() -> anyhow::Result<()> {
    let config = parse("subdir", SUBDIR)?;
    let target = config
        .workspaces
        .get("api")
        .and_then(|workspace| workspace.targets.get("remote"))
        .context("missing target")?;
    assert_eq!(
        target.subdir.as_ref().map(super::WorkspaceSubdir::as_str),
        Some("services/api")
    );
    assert_eq!(
        target
            .physical_subdir
            .as_ref()
            .map(super::WorkspaceSubdir::as_str),
        Some("svc/api")
    );

    let directory = test_path("subdir-save");
    let path = directory.join("config.yaml");
    Store::new(path.clone()).save(&config)?;
    let saved = fs::read_to_string(&path)?;
    let reloaded = Config::load_from(&path);
    fs::remove_dir_all(directory)?;
    assert!(saved.contains("subdir: services/api"), "{saved}");
    assert!(saved.contains("physicalSubdir: svc/api"), "{saved}");
    assert_eq!(reloaded?, config);
    Ok(())
}

#[test]
fn rejects_hand_edited_workspace_subdirectories_before_provider_use() -> anyhow::Result<()> {
    for (name, from, to, message) in [
        (
            "subdir-traversal",
            "subdir: services/api",
            "subdir: ../outside",
            "`.` or `..` components",
        ),
        (
            "subdir-absolute",
            "subdir: services/api",
            "subdir: /srv/api",
            "relative to the checkout",
        ),
        (
            "subdir-trailing-slash",
            "subdir: services/api",
            "subdir: services/api/",
            "trailing slashes",
        ),
        (
            "physical-subdir-git",
            "physicalSubdir: svc/api",
            "physicalSubdir: .git/api",
            "Git metadata directory",
        ),
        (
            "subdir-control",
            "subdir: services/api",
            "subdir: \"api\\nother\"",
            "control characters",
        ),
        (
            "subdir-without-physical",
            "      physicalSubdir: svc/api\n",
            "",
            "targetOptions.api.remote.subdir is set without physicalSubdir; restore physicalSubdir",
        ),
        (
            "physical-without-subdir",
            "      subdir: services/api\n",
            "",
            "targetOptions.api.remote.physicalSubdir is set without subdir; restore subdir",
        ),
        (
            "subdir-on-file-url",
            "source: git@example.invalid:org/monorepo.git",
            "source: file:///srv/monorepo.git",
            "requires a network Git URL",
        ),
        (
            "subdir-on-url-with-user-info",
            "source: git@example.invalid:org/monorepo.git",
            "source: https://user:token@example.invalid/org/monorepo.git",
            "must omit user information",
        ),
        (
            "subdir-on-absolute-ssh-source",
            "source: git@example.invalid:org/monorepo.git",
            "source: /srv/monorepo",
            "only targets cloned from a Git URL",
        ),
        (
            "subdir-on-local-target",
            "api:\n    targets:\n      remote:\n",
            "api:\n    targets:\n      local:\n",
            "only targets cloned from a Git URL",
        ),
    ] {
        let yaml = if name == "subdir-on-local-target" {
            SUBDIR
                .replace(from, to)
                .replace("    remote:\n      checkout: api-remote\n", "    local:\n")
                .replace(
                    "source: git@example.invalid:org/monorepo.git",
                    "source: /srv/monorepo",
                )
        } else {
            SUBDIR.replace(from, to)
        };
        let error = format!("{:#}", parse_error(name, &yaml)?);
        assert!(error.contains(message), "{name}: {error}");
        assert!(!error.contains("delete"), "{name}: {error}");
        assert!(!error.contains("token"), "{name}: {error}");
    }
    let compose = SUBDIR.replace(
        "      subdir: services/api\n",
        "      subdir: services/api\n      compose:\n        project: sshpod-0123456789abcdef0123456789abcdef\n        file: /compose.yaml\n        fingerprint: compose-v2:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
    );
    let error = parse_error("subdir-with-compose", &compose)?;
    assert!(
        format!("{error:#}").contains("both a workspace subdirectory and Compose state"),
        "{error:#}"
    );
    let inline = SUBDIR.replace(
        "        source: git@example.invalid:org/monorepo.git\n",
        "        source: git@example.invalid:org/monorepo.git\n        subdir: services/api\n",
    );
    parse_error("inline-subdir", &inline)?;
    Ok(())
}

#[test]
fn managed_ssh_config_path_is_validated_and_round_trips() -> anyhow::Result<()> {
    let temp = super::TempDir::new()?;
    let path = temp.path().join("config.yaml");
    Config::default().save_to(&path)?;
    assert!(!std::fs::read_to_string(&path)?.contains("sshConfigPath"));
    for valid in [
        "/etc/sshpod/hosts",
        "~/.ssh/config.d/workspaces",
        "/path with spaces/hosts",
    ] {
        let config = Config {
            ssh_config_path: Some(valid.to_owned()),
            ..Config::default()
        };
        config.save_to(&path)?;
        assert_eq!(
            Config::load_from(&path)?.ssh_config_path.as_deref(),
            Some(valid)
        );
    }
    for invalid in [
        "",
        "relative",
        "~user/hosts",
        "~//",
        "/path/",
        "/path/.",
        "/a/../hosts",
        "~/../hosts",
        "/bad\npath",
        &format!("/{}", "é".repeat(512)),
    ] {
        let config = Config {
            ssh_config_path: Some(invalid.to_owned()),
            ..Config::default()
        };
        let error = config
            .validate()
            .err()
            .context("accepted an invalid sshConfigPath")?;
        assert!(error.to_string().contains("sshConfigPath"));
    }
    Ok(())
}

#[test]
fn validates_companion_release_overrides() -> anyhow::Result<()> {
    let absent = parse("companion-absent", "{}")?;
    assert!(absent.sshpod_agent.is_none());
    let local = parse(
        "companion-local",
        "sshpodAgent:\n  releaseDir: /srv/sshpod agent/releases\n",
    )?;
    assert_eq!(
        local.sshpod_agent.and_then(|agent| agent.release_dir),
        Some(PathBuf::from("/srv/sshpod agent/releases"))
    );
    for url in [
        "https://example.test",
        "https://example.test:8443/agent%20releases",
        "https://[2001:db8::1]/release",
        "https://example.test/team@org/agent",
    ] {
        let yaml = format!("sshpodAgent:\n  releaseBaseUrl: {url:?}\n");
        assert_eq!(
            parse("companion-url", &yaml)?
                .sshpod_agent
                .and_then(|agent| agent.release_base_url)
                .as_deref(),
            Some(url)
        );
    }

    for (field, value) in [
        ("releaseDir", ""),
        ("releaseDir", "relative/path"),
        ("releaseDir", "/opt/../escape"),
        ("releaseDir", "/opt/tab\t"),
        ("releaseDir", "/opt/control\u{0085}"),
        ("releaseBaseUrl", "http://example.test"),
        ("releaseBaseUrl", "https:///missing-host"),
        ("releaseBaseUrl", "https://bad_host.test"),
        ("releaseBaseUrl", "https://user:password@example.test"),
        ("releaseBaseUrl", "https://user%40example.test"),
        ("releaseBaseUrl", "https://example.test:65536"),
        ("releaseBaseUrl", "https://example.test/url?query"),
        ("releaseBaseUrl", "https://example.test/url#fragment"),
        ("releaseBaseUrl", "https://example.test/url with spaces"),
        ("releaseBaseUrl", "https://example.test/url\u{00a0}"),
        ("releaseBaseUrl", "https://example.test/url\u{007f}"),
        ("releaseBaseUrl", "https://example.test/%xyz"),
        ("unknown", "value"),
    ] {
        // JSON quoting preserves control characters as YAML escapes.
        let value = serde_json::to_string(value)?;
        let yaml = format!("sshpodAgent:\n  {field}: {value}\n");
        parse_error("companion-invalid", &yaml)?;
    }
    for yaml in [
        "sshpodAgent:\n  releaseDir: /releases\n  releaseBaseUrl: https://example.test\n"
            .to_owned(),
        format!("sshpodAgent:\n  releaseDir: /{}\n", "é".repeat(512)),
        format!(
            "sshpodAgent:\n  releaseBaseUrl: https://example.test/{}\n",
            "x".repeat(1024)
        ),
    ] {
        parse_error("companion-invalid", &yaml)?;
    }
    Ok(())
}
