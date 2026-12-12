use std::{fs, num::NonZeroU32, path::PathBuf, process};

use serde_json::{Value, json};
use sshpod::devcontainer::{
    self, AppPort, AutoForwardAction, ByteSize, ConfigOrigin, ContainerSource, ForwardPort,
    GpuDetails, GpuRequirement, HostRequirements, LifecycleCommand, LifecycleCommandValue, Mount,
    MountType, RawMount, RawMountObject, ShutdownAction, UserEnvProbe, ValidationIssue, WaitFor,
};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/devcontainers")
        .join(name)
        .join(".devcontainer/devcontainer.json")
}

fn load_fixture(
    name: &str,
) -> Result<devcontainer::NormalizedDevContainer, Box<dyn std::error::Error>> {
    Ok(devcontainer::load(fixture(name))?)
}

fn parse_inline(
    name: &str,
    contents: &[u8],
) -> Result<devcontainer::NormalizedDevContainer, Box<dyn std::error::Error>> {
    Ok(
        devcontainer::parse_bytes(ConfigOrigin::from_path(PathBuf::from(name), None), contents)?
            .validate()?,
    )
}

#[test]
fn parses_and_normalizes_image_build_and_compose_sources() -> Result<(), Box<dyn std::error::Error>>
{
    let image = load_fixture("minimal-image")?;
    assert_eq!(
        image.source,
        ContainerSource::Image("alpine:latest".to_owned())
    );
    assert_eq!(image.origin.config_path, fixture("minimal-image"));

    let build = load_fixture("dockerfile")?;
    let ContainerSource::Build(build) = build.source else {
        return Err("expected a build source".into());
    };
    assert_eq!(build.dockerfile, "Dockerfile");
    assert_eq!(build.context, "..");
    assert_eq!(build.target.as_deref(), Some("development"));
    assert_eq!(
        build.args.get("RUST_VERSION").map(String::as_str),
        Some("stable")
    );
    assert_eq!(build.cache_from, ["rust:latest"]);
    assert_eq!(build.options, ["--pull"]);

    let compose = load_fixture("compose")?;
    let ContainerSource::Compose(compose) = compose.source else {
        return Err("expected a Compose source".into());
    };
    assert_eq!(compose.files, ["compose.yml", "compose.dev.yml"]);
    assert_eq!(compose.service, "app");
    assert_eq!(
        compose.run_services,
        Some(vec!["app".to_owned(), "database".to_owned()])
    );
    Ok(())
}

#[test]
fn models_scalar_unions_legacy_builds_and_metadata_only_documents()
-> Result<(), Box<dyn std::error::Error>> {
    let legacy = parse_inline(
        "legacy.jsonc",
        br#"{
            "dockerFile":"Dockerfile",
            "context":"..",
            "build":{"cacheFrom":"base:latest"}
        }"#,
    )?;
    let ContainerSource::Build(build) = legacy.source else {
        return Err("expected a legacy build source".into());
    };
    assert_eq!(build.cache_from, ["base:latest"]);
    assert!(
        legacy
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "legacy-dockerfile")
    );

    let compose = parse_inline(
        "compose.jsonc",
        br#"{"dockerComposeFile":"compose.yml","service":"app","workspaceFolder":"/work"}"#,
    )?;
    assert!(matches!(
        compose.source,
        ContainerSource::Compose(ref source) if source.files == ["compose.yml"]
    ));

    let metadata = parse_inline(
        "metadata.jsonc",
        br#"{"customizations":{"example":{"enabled":true}}}"#,
    )?;
    assert_eq!(metadata.source, ContainerSource::Unspecified);
    Ok(())
}

#[test]
fn applies_only_context_independent_spec_defaults() -> Result<(), Box<dyn std::error::Error>> {
    let image = load_fixture("minimal-image")?;
    assert_eq!(image.runtime.override_command, Some(true));
    assert_eq!(
        image.runtime.shutdown_action,
        Some(ShutdownAction::StopContainer)
    );
    assert_eq!(image.lifecycle.wait_for, WaitFor::UpdateContent);
    assert_eq!(
        image.environment.user_env_probe,
        UserEnvProbe::LoginInteractiveShell
    );
    assert_eq!(image.environment.update_remote_user_uid, None);

    let compose = load_fixture("compose")?;
    assert_eq!(compose.runtime.override_command, Some(false));
    assert_eq!(
        compose.runtime.shutdown_action,
        Some(ShutdownAction::StopCompose)
    );

    let build = parse_inline(
        "default-context.jsonc",
        br#"{"build":{"dockerfile":"Dockerfile"}}"#,
    )?;
    assert!(matches!(
        build.source,
        ContainerSource::Build(ref source) if source.context == "."
    ));
    Ok(())
}

#[test]
fn parses_jsonc_without_modifying_comment_like_strings() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_fixture("jsonc-comments")?;
    assert_eq!(
        config.source,
        ContainerSource::Image("rust:latest".to_owned())
    );
    assert_eq!(
        config.environment.container.get("URL").map(String::as_str),
        Some("https://example.com/path/*literal*/")
    );
    Ok(())
}

#[test]
fn models_every_lifecycle_command_representation() -> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(
        load_fixture("lifecycle-string")?.lifecycle.post_create,
        Some(LifecycleCommand::Shell(ref command)) if command == "cargo build"
    ));
    assert!(matches!(
        load_fixture("lifecycle-array")?.lifecycle.post_create,
        Some(LifecycleCommand::Exec(ref command)) if command == &["cargo", "build"]
    ));

    let parallel = load_fixture("lifecycle-parallel")?;
    let Some(LifecycleCommand::Parallel(commands)) = parallel.lifecycle.post_create else {
        return Err("expected parallel lifecycle commands".into());
    };
    assert!(matches!(
        commands.get("dependencies"),
        Some(LifecycleCommandValue::Shell(command)) if command == "cargo fetch"
    ));
    assert!(matches!(
        commands.get("build"),
        Some(LifecycleCommandValue::Exec(command)) if command == &["cargo", "build"]
    ));
    Ok(())
}

#[test]
fn normalizes_string_and_object_mounts() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_fixture("mounts")?;
    assert_eq!(config.workspace.mounts.len(), 2);
    assert!(matches!(
        config.workspace.mounts.first(),
        Some(Mount::String(value)) if value == "type=volume,source=cache,target=/cache"
    ));
    assert!(matches!(
        config.workspace.mounts.get(1),
        Some(Mount::Object { kind: MountType::Bind, source: Some(source), target, read_only: false })
            if source == "${localWorkspaceFolder}/data" && target == "/data"
    ));
    Ok(())
}

#[test]
fn validates_a_raw_mount_object_constructed_outside_the_crate()
-> Result<(), Box<dyn std::error::Error>> {
    let mut parsed = devcontainer::parse_bytes(
        ConfigOrigin::from_path("hand-built.json".into(), None),
        br#"{"image":"base"}"#,
    )?;
    parsed
        .document
        .mounts
        .push(RawMount::Object(RawMountObject {
            kind: Some(MountType::Bind),
            source: Some("/host/data".into()),
            target: Some("/data".into()),
            extra: [("readonly".into(), json!(true))].into_iter().collect(),
            duplicate_readonly: false,
        }));

    assert_eq!(
        parsed.validate()?.workspace.mounts,
        [Mount::Object {
            kind: MountType::Bind,
            source: Some("/host/data".into()),
            target: "/data".into(),
            read_only: true,
        }]
    );
    Ok(())
}

#[test]
fn normalizes_readonly_bind_booleans_without_resolving_expressions()
-> Result<(), Box<dyn std::error::Error>> {
    for (name, expected) in [
        ("mounts-readonly-true", true),
        ("mounts-readonly-false", false),
    ] {
        let config = load_fixture(name)?;
        assert_eq!(
            config.workspace.mounts,
            [
                Mount::Object {
                    kind: MountType::Bind,
                    source: Some("${localEnv:XDG_RUNTIME_DIR}/secrets/vault-key".into()),
                    target: "${containerWorkspaceFolder}/vault-key".into(),
                    read_only: expected,
                },
                Mount::String(
                    "type=bind,source=${localEnv:XDG_RUNTIME_DIR}/secrets/vault-key,target=/run/secrets/vault-key,readonly".into()
                ),
            ],
            "{name}"
        );
        assert!(config.diagnostics.is_empty(), "{:?}", config.diagnostics);
    }
    Ok(())
}

#[test]
fn rejects_duplicate_readonly_keys_before_normalization() -> Result<(), Box<dyn std::error::Error>>
{
    for kind in ["bind", "volume"] {
        for values in [
            r#""readonly":true,"readonly":false"#,
            r#""readonly":"junk","readonly":true"#,
            r#""readonly":false,"readonly":false"#,
        ] {
            let document = format!(
                r#"{{"image":"base","mounts":[{{"type":"{kind}","source":"/s","target":"/t",{values}}}]}}"#
            );
            let errors = devcontainer::parse_bytes(
                ConfigOrigin::from_path("duplicates.json".into(), None),
                document.as_bytes(),
            )?
            .validate()
            .err()
            .ok_or("duplicate readonly must fail")?;
            assert_eq!(
                errors.issues,
                [ValidationIssue {
                    path: "/mounts/0/readonly".into(),
                    message: "`readonly` must appear only once".into(),
                }],
                "{kind}: {values}"
            );
        }
    }
    Ok(())
}

#[test]
fn rejects_nonboolean_readonly_with_mount_kind_specific_advice()
-> Result<(), Box<dyn std::error::Error>> {
    for kind in ["bind", "volume"] {
        let message = if kind == "volume" {
            r#"`readonly` is supported only on bind object mounts; omit it or use a string mount such as "type=volume,source=cache,target=/data,readonly""#
        } else {
            r#"`readonly` must be a boolean; use true or false, or a string mount such as "type=bind,source=/host/path,target=/data,readonly""#
        };
        for value in [
            json!("private-value"),
            json!(1),
            Value::Null,
            json!([]),
            json!({}),
        ] {
            let document = json!({"image":"base","mounts":[
                {"type":kind,"source":"/host/path","target":"/data","readonly":value}
            ]});
            let errors = devcontainer::parse_bytes(
                ConfigOrigin::from_path("readonly.json".into(), None),
                &serde_json::to_vec(&document)?,
            )?
            .validate()
            .err()
            .ok_or("nonboolean readonly must fail")?;
            assert_eq!(
                errors.issues,
                [ValidationIssue {
                    path: "/mounts/0/readonly".into(),
                    message: message.into(),
                }]
            );
            assert_eq!(
                errors.to_string(),
                format!(
                    "invalid Dev Container configuration \"readonly.json\"; /mounts/0/readonly: {message}"
                )
            );
        }
    }
    Ok(())
}

#[test]
fn reports_readonly_errors_at_the_later_mount_index() -> Result<(), Box<dyn std::error::Error>> {
    let errors = devcontainer::parse_bytes(
        ConfigOrigin::from_path("later-mount.json".into(), None),
        br#"{"image":"base","mounts":[
            "type=volume,source=cache,target=/cache",
            {"type":"bind","source":"/s","target":"/t","readonly":true},
            {"type":"bind","source":"/s","target":"/other","readonly":"true"}
        ]}"#,
    )?
    .validate()
    .err()
    .ok_or("nonboolean readonly on the third mount must fail")?;
    assert_eq!(
        errors.issues,
        [ValidationIssue {
            path: "/mounts/2/readonly".into(),
            message: r#"`readonly` must be a boolean; use true or false, or a string mount such as "type=bind,source=/host/path,target=/data,readonly""#.into(),
        }]
    );
    Ok(())
}

#[test]
fn accepts_unicode_dotted_and_dashed_environment_names() -> Result<(), Box<dyn std::error::Error>> {
    let names = ["N\u{e9}", "dotted.name", "dashed-name", "caf\u{e9}.pre-1"];
    let values = names
        .iter()
        .map(|name| ((*name).to_owned(), json!("value")))
        .collect::<serde_json::Map<_, _>>();
    let document = json!({"image": "base", "containerEnv": values, "remoteEnv": values});
    let config = parse_inline("names.json", &serde_json::to_vec(&document)?)?;
    for name in names {
        assert_eq!(
            config.environment.container.get(name).map(String::as_str),
            Some("value")
        );
    }
    Ok(())
}

#[test]
fn rejects_environment_names_podman_would_reinterpret_without_echoing_values()
-> Result<(), Box<dyn std::error::Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/devcontainers/invalid/environment-names.jsonc");
    let errors = devcontainer::parse(&path)?
        .validate()
        .err()
        .ok_or("invalid environment names must fail")?;
    let name = |property: &str, escaped: &str| ValidationIssue {
        path: format!("/{property}"),
        message: format!(
            "invalid variable name \"{escaped}\": names must be non-empty, must not contain '=', '*', whitespace, NUL, or control characters, and must not start with '#'"
        ),
    };
    let value = |pointer: &str| ValidationIssue {
        path: pointer.into(),
        message: "value must not contain NUL".into(),
    };
    assert_eq!(
        errors.issues,
        [
            name("containerEnv", ""),
            name("containerEnv", "#COMMENT"),
            name("containerEnv", "*"),
            name("containerEnv", "A B"),
            name("containerEnv", "A*"),
            name("containerEnv", "A=B"),
            name("containerEnv", "NUL\\u{0}"),
            value("/containerEnv/VALUE"),
            name("remoteEnv", "R*"),
            value("/remoteEnv/RV"),
            name("remoteEnv", "TAB\\tNAME"),
        ]
    );
    assert!(!errors.to_string().contains("secret"));
    Ok(())
}

#[test]
fn rejects_readonly_on_named_and_anonymous_volume_fixtures()
-> Result<(), Box<dyn std::error::Error>> {
    for name in [
        "mount-readonly-volume-true.jsonc",
        "mount-readonly-volume-false.jsonc",
    ] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/devcontainers/invalid")
            .join(name);
        let errors = devcontainer::parse(&path)?
            .validate()
            .err()
            .ok_or("volume readonly must fail")?;
        assert_eq!(errors.config_path, path);
        assert_eq!(errors.issues, [ValidationIssue {
            path: "/mounts/0/readonly".into(),
            message: r#"`readonly` is supported only on bind object mounts; omit it or use a string mount such as "type=volume,source=cache,target=/data,readonly""#.into(),
        }]);
    }
    Ok(())
}

#[test]
fn rejects_unknown_mount_keys_with_spelling_advice_and_escaped_pointers()
-> Result<(), Box<dyn std::error::Error>> {
    for (property, pointer, message) in [
        (
            "readOnly",
            "readOnly",
            r#"the sshpod extension is spelled lowercase `readonly`; use a bind object such as {"type":"bind","source":"/host/path","target":"/data","readonly":true}"#,
        ),
        (
            "READONLY",
            "READONLY",
            r#"the sshpod extension is spelled lowercase `readonly`; use a bind object such as {"type":"bind","source":"/host/path","target":"/data","readonly":true}"#,
        ),
        (
            "unexpected",
            "unexpected",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "--readonly",
            "--readonly",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "ro",
            "ro",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "readonly=true",
            "readonly=true",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "bad~/key",
            "bad~0~1key",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "",
            "",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
        (
            "r\u{e9}adonly",
            "r\u{e9}adonly",
            "property is not defined by the Dev Container schema; sshpod supports only `readonly` on bind object mounts",
        ),
    ] {
        let document = json!({"image":"base","mounts":[
            {"type":"bind","source":"/host/path","target":"/data","readonly":true,property:"private-value"}
        ]});
        let errors = devcontainer::parse_bytes(
            ConfigOrigin::from_path("unknown.json".into(), None),
            &serde_json::to_vec(&document)?,
        )?
        .validate()
        .err()
        .ok_or("unknown property must fail")?;
        assert_eq!(
            errors.issues,
            [ValidationIssue {
                path: format!("/mounts/0/{pointer}"),
                message: message.into(),
            }]
        );
    }
    Ok(())
}

#[test]
fn compose_files_keep_order_and_duplicates_but_reject_an_empty_list()
-> Result<(), Box<dyn std::error::Error>> {
    let listed = parse_inline(
        "compose-files.jsonc",
        br#"{"dockerComposeFile":["../compose.yml","dev.yml","../compose.yml"],"service":"app","workspaceFolder":"/work"}"#,
    )?;
    assert!(matches!(
        listed.source,
        ContainerSource::Compose(ref source)
            if source.files == ["../compose.yml", "dev.yml", "../compose.yml"]
    ));
    let errors = devcontainer::parse_bytes(
        ConfigOrigin::from_path("empty.json".into(), None),
        br#"{"dockerComposeFile":[],"service":"app","workspaceFolder":"/work"}"#,
    )?
    .validate()
    .err()
    .ok_or("an empty dockerComposeFile must fail")?;
    assert_eq!(
        errors.issues,
        [ValidationIssue {
            path: "/dockerComposeFile".into(),
            message: "`dockerComposeFile` must list at least one file".into(),
        }]
    );
    Ok(())
}

#[test]
fn aggregates_required_mount_fields_without_duplicate_readonly_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let errors = devcontainer::parse_bytes(
        ConfigOrigin::from_path("required.json".into(), None),
        br#"{"image":"base","mounts":[
            {"readonly":true},
            {"readonly":false},
            {"type":"bind","readonly":null}
        ]}"#,
    )?
    .validate()
    .err()
    .ok_or("missing required fields must fail")?;
    assert_eq!(errors.issues, [
        ValidationIssue { path: "/mounts/0/type".into(), message: "object mount requires `type`".into() },
        ValidationIssue { path: "/mounts/0/target".into(), message: "object mount requires `target`".into() },
        ValidationIssue { path: "/mounts/1/type".into(), message: "object mount requires `type`".into() },
        ValidationIssue { path: "/mounts/1/target".into(), message: "object mount requires `target`".into() },
        ValidationIssue { path: "/mounts/2/target".into(), message: "object mount requires `target`".into() },
        ValidationIssue { path: "/mounts/2/readonly".into(), message: r#"`readonly` must be a boolean; use true or false, or a string mount such as "type=bind,source=/host/path,target=/data,readonly""#.into() },
    ]);
    Ok(())
}

#[test]
fn readonly_does_not_extend_other_closed_objects() -> Result<(), Box<dyn std::error::Error>> {
    for (document, path) in [
        (
            json!({"build":{"dockerfile":"Dockerfile","readonly":true}}),
            "/build/readonly",
        ),
        (
            json!({"image":"base","hostRequirements":{"readonly":true}}),
            "/hostRequirements/readonly",
        ),
        (
            json!({"image":"base","secrets":{"TOKEN":{"readonly":true}}}),
            "/secrets/TOKEN/readonly",
        ),
        (
            json!({"image":"base","otherPortsAttributes":{"readonly":true}}),
            "/otherPortsAttributes/readonly",
        ),
    ] {
        let errors = devcontainer::parse_bytes(
            ConfigOrigin::from_path("closed.json".into(), None),
            &serde_json::to_vec(&document)?,
        )?
        .validate()
        .err()
        .ok_or("readonly is recognized only on mount objects")?;
        assert_eq!(
            errors.issues,
            [ValidationIssue {
                path: path.into(),
                message: "property is not defined by the current Dev Container schema".into(),
            }]
        );
    }
    Ok(())
}

#[test]
fn parses_environment_users_and_preserves_variables() -> Result<(), Box<dyn std::error::Error>> {
    let environment = load_fixture("environment")?;
    assert_eq!(environment.environment.remote.get("REMOVED"), Some(&None));
    assert_eq!(
        environment.environment.user_env_probe,
        UserEnvProbe::LoginShell
    );
    assert_eq!(environment.environment.update_remote_user_uid, Some(false));

    let variables = load_fixture("variables")?;
    assert_eq!(
        variables.source,
        ContainerSource::Image("${localEnv:DEVCONTAINER_IMAGE:alpine:latest}".to_owned())
    );
    assert_eq!(
        variables
            .environment
            .container
            .get("HOME_FROM_HOST")
            .map(String::as_str),
        Some("${localEnv:HOME}")
    );
    assert_eq!(
        variables.workspace.folder.as_deref(),
        Some("${containerWorkspaceFolder}")
    );
    Ok(())
}

#[test]
fn user_env_probe_accepts_each_mode_and_rejects_null() -> Result<(), Box<dyn std::error::Error>> {
    for mode in [
        UserEnvProbe::None,
        UserEnvProbe::LoginShell,
        UserEnvProbe::InteractiveShell,
        UserEnvProbe::LoginInteractiveShell,
    ] {
        let config = parse_inline(
            "probe.json",
            format!(r#"{{"image":"a","userEnvProbe":"{}"}}"#, mode.as_str()).as_bytes(),
        )?;
        assert_eq!(config.environment.user_env_probe, mode);
        assert!(config.explicitly_set.contains("userEnvProbe"));
    }
    let omitted = parse_inline("probe.json", br#"{"image":"a"}"#)?;
    assert_eq!(
        omitted.environment.user_env_probe,
        UserEnvProbe::LoginInteractiveShell
    );
    assert!(!omitted.explicitly_set.contains("userEnvProbe"));
    for value in [
        "null",
        r#""LoginShell""#,
        r#""""#,
        "true",
        r#"["loginShell"]"#,
    ] {
        let error = devcontainer::parse_bytes(
            ConfigOrigin::from_path(PathBuf::from("probe.json"), None),
            format!(r#"{{"image":"a","userEnvProbe":{value}}}"#).as_bytes(),
        )
        .err()
        .ok_or("invalid userEnvProbe must fail to parse")?;
        if value == "null" {
            assert!(error.to_string().contains("userEnvProbe"), "{error}");
        }
    }
    Ok(())
}

#[test]
fn parses_numeric_host_ports_and_port_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_fixture("ports")?;
    assert_eq!(
        config.ports.forward,
        [
            ForwardPort::Number(3000),
            ForwardPort::Host {
                host: "database".to_owned(),
                port: 5432
            }
        ]
    );
    assert!(matches!(
        config.ports.app.as_slice().first(),
        Some(AppPort::Number(port)) if port.as_u64() == Some(8080)
    ));
    assert_eq!(
        config
            .ports
            .attributes
            .get("3000")
            .and_then(|attributes| attributes.on_auto_forward),
        Some(AutoForwardAction::OpenBrowserOnce)
    );
    Ok(())
}

#[test]
fn preserves_feature_order_and_options() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_fixture("features")?;
    assert_eq!(config.features.declarations.len(), 2);
    assert_eq!(
        config
            .features
            .declarations
            .first()
            .map(|feature| feature.reference.as_str()),
        Some("ghcr.io/devcontainers/features/rust:1")
    );
    let first = config
        .features
        .declarations
        .first()
        .ok_or("expected the first Feature")?;
    assert_eq!(
        first.options.get("version"),
        Some(&serde_json::json!("stable"))
    );
    assert_eq!(
        config.features.override_install_order,
        [
            "ghcr.io/devcontainers/features/github-cli",
            "ghcr.io/devcontainers/features/rust"
        ]
    );
    Ok(())
}

#[test]
fn parses_all_current_base_schema_categories() -> Result<(), Box<dyn std::error::Error>> {
    let config = load_fixture("all-properties")?;
    assert_eq!(
        config.metadata.name.as_deref(),
        Some("Complete parser fixture")
    );
    assert_eq!(config.lifecycle.wait_for, WaitFor::PostCreate);
    assert_eq!(
        config.host_requirements,
        Some(HostRequirements {
            cpus: NonZeroU32::new(2),
            memory: Some(ByteSize::new(4_294_967_296)),
            storage: Some(ByteSize::new(34_359_738_368)),
            gpu: Some(GpuRequirement::Detailed(GpuDetails {
                cores: NonZeroU32::new(1),
                memory: Some(ByteSize::new(8_589_934_592)),
            })),
        })
    );
    assert!(config.metadata.customizations.contains_key("vscode"));
    assert!(config.metadata.secrets.contains_key("TOKEN"));
    assert!(config.metadata.additional_properties.is_some());
    Ok(())
}

fn host_document(requirements: &Value) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&json!({"image": "base", "hostRequirements": requirements}))
}

#[test]
fn normalizes_every_gpu_form() -> Result<(), Box<dyn std::error::Error>> {
    let detailed = GpuDetails {
        cores: NonZeroU32::new(4),
        memory: Some(ByteSize::new(536_870_912)),
    };
    for (gpu, expected) in [
        (json!(false), GpuRequirement::Disabled),
        (json!(true), GpuRequirement::Required),
        (json!("optional"), GpuRequirement::Optional),
        (json!({}), GpuRequirement::Detailed(GpuDetails::default())),
        (
            json!({"cores": 4, "memory": "512mb"}),
            GpuRequirement::Detailed(detailed),
        ),
    ] {
        let config = parse_inline("gpu.json", &host_document(&json!({ "gpu": gpu }))?)?;
        let gpu = config
            .host_requirements
            .and_then(|requirements| requirements.gpu);
        assert_eq!(gpu, Some(expected));
        assert_eq!(
            gpu.is_some_and(GpuRequirement::requested),
            expected != GpuRequirement::Disabled
        );
    }
    let config = parse_inline("empty.json", &host_document(&json!({}))?)?;
    assert_eq!(config.host_requirements, Some(HostRequirements::default()));
    Ok(())
}

#[test]
fn rejects_null_and_wrong_host_requirement_types_with_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let count = "must be a whole number from 1 to 4294967295";
    for (requirements, path, message) in [
        (
            json!(null),
            "/hostRequirements",
            "must be an object, not null",
        ),
        (json!([]), "/hostRequirements", "must be an object"),
        (
            json!({"cpus": null}),
            "/hostRequirements/cpus",
            "must not be null",
        ),
        (
            json!({"memory": null}),
            "/hostRequirements/memory",
            "must not be null",
        ),
        (
            json!({"storage": null}),
            "/hostRequirements/storage",
            "must not be null",
        ),
        (
            json!({"gpu": null}),
            "/hostRequirements/gpu",
            "must not be null",
        ),
        (
            json!({"gpu": {"cores": null}}),
            "/hostRequirements/gpu/cores",
            "must not be null",
        ),
        (
            json!({"gpu": {"memory": null}}),
            "/hostRequirements/gpu/memory",
            "must not be null",
        ),
        (json!({"cpus": "2"}), "/hostRequirements/cpus", count),
        (json!({"cpus": 1.5}), "/hostRequirements/cpus", count),
        (json!({"cpus": -1}), "/hostRequirements/cpus", count),
        (json!({"cpus": 1e30}), "/hostRequirements/cpus", count),
        (
            json!({"memory": 4}),
            "/hostRequirements/memory",
            "must be a string",
        ),
        (
            json!({"gpu": 1}),
            "/hostRequirements/gpu",
            "must be a boolean, \"optional\", or an object",
        ),
    ] {
        let error = devcontainer::parse_bytes(
            ConfigOrigin::from_path("host.json".into(), None),
            &host_document(&requirements)?,
        )
        .err()
        .ok_or("malformed hostRequirements must not parse")?
        .to_string();
        assert!(error.contains(&format!("{path}: {message}")), "{error}");
    }
    Ok(())
}

#[test]
fn rejects_duplicate_host_requirement_keys_with_paths() -> Result<(), Box<dyn std::error::Error>> {
    for (requirements, path) in [
        (r#"{"cpus":1,"cpus":2}"#, "/hostRequirements/cpus"),
        (
            r#"{"memory":"1gb","storage":"1gb","memory":"2gb"}"#,
            "/hostRequirements/memory",
        ),
        (r#"{"gpu":true,"gpu":false}"#, "/hostRequirements/gpu"),
        (
            r#"{"gpu":{"cores":1,"cores":2}}"#,
            "/hostRequirements/gpu/cores",
        ),
        (r#"{"x/y":1,"x/y":1}"#, "/hostRequirements/x~1y"),
    ] {
        let document = format!(r#"{{"image":"base","hostRequirements":{requirements}}}"#);
        let error = devcontainer::parse_bytes(
            ConfigOrigin::from_path("host.json".into(), None),
            document.as_bytes(),
        )
        .err()
        .ok_or("duplicate hostRequirements keys must not parse")?
        .to_string();
        assert!(
            error.contains(&format!("{path}: must appear only once")),
            "{requirements}: {error}"
        );
    }
    Ok(())
}

#[test]
fn reports_host_requirement_ranges_and_sizes_as_validation_issues()
-> Result<(), Box<dyn std::error::Error>> {
    let syntax = "must be decimal bytes or use a lowercase tb, gb, mb, or kb suffix";
    for (requirements, path, message) in [
        (
            json!({"cpus": 0}),
            "/hostRequirements/cpus",
            "must be at least 1",
        ),
        (
            json!({"cpus": 4_294_967_296_u64}),
            "/hostRequirements/cpus",
            "must be at most 4294967295",
        ),
        (
            json!({"gpu": {"cores": 0}}),
            "/hostRequirements/gpu/cores",
            "must be at least 1",
        ),
        (
            json!({"memory": "16777216tb"}),
            "/hostRequirements/memory",
            "exceeds the largest supported size of 18446744073709551615 bytes",
        ),
        (
            json!({"storage": "1.5gb"}),
            "/hostRequirements/storage",
            syntax,
        ),
        (json!({"memory": "4GB"}), "/hostRequirements/memory", syntax),
        (
            json!({"gpu": {"memory": "1g"}}),
            "/hostRequirements/gpu/memory",
            syntax,
        ),
        (
            json!({"gpu": {"vendor": "any"}}),
            "/hostRequirements/gpu/vendor",
            "property is not defined by the current Dev Container schema",
        ),
    ] {
        let errors = devcontainer::parse_bytes(
            ConfigOrigin::from_path("host.json".into(), None),
            &host_document(&requirements)?,
        )?
        .validate()
        .err()
        .ok_or("invalid hostRequirements must not validate")?;
        assert_eq!(
            errors.issues,
            [ValidationIssue {
                path: path.into(),
                message: message.into()
            }]
        );
    }
    Ok(())
}

#[test]
fn separates_parse_errors_from_aggregate_validation_errors()
-> Result<(), Box<dyn std::error::Error>> {
    let invalid_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/devcontainers/invalid");
    let malformed = devcontainer::parse(invalid_root.join("malformed.jsonc"));
    let message = malformed
        .err()
        .ok_or("expected malformed JSONC to fail")?
        .to_string();
    assert!(message.contains("malformed.jsonc"));
    assert!(message.contains("line"));
    assert!(message.contains("column"));

    let parsed = devcontainer::parse(invalid_root.join("conflicting-sources.jsonc"))?;
    let validation = parsed.validate();
    let message = validation
        .err()
        .ok_or("expected validation to fail")?
        .to_string();
    assert!(message.contains("mutually exclusive"));

    for fixture in ["invalid-port.jsonc", "invalid-mount.jsonc"] {
        let parsed = devcontainer::parse(invalid_root.join(fixture))?;
        assert!(
            parsed.validate().is_err(),
            "{fixture} should fail validation"
        );
    }
    Ok(())
}

#[test]
fn rejects_trailing_commas_and_malformed_known_property_types() {
    let trailing = devcontainer::parse_bytes(
        ConfigOrigin::from_path(PathBuf::from("trailing.jsonc"), None),
        br#"{"image":"alpine",}"#,
    );
    assert!(trailing.is_err());

    let invalid_type = devcontainer::parse_bytes(
        ConfigOrigin::from_path(PathBuf::from("type.jsonc"), None),
        br#"{"image":"alpine","forwardPorts":"3000"}"#,
    );
    let message = invalid_type
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(message.contains("expected a sequence"));
    assert!(message.contains("line"));
    assert!(message.contains("column"));
}

#[test]
fn preserves_unknown_top_level_properties_with_a_warning() -> Result<(), Box<dyn std::error::Error>>
{
    let parsed = devcontainer::parse_bytes(
        ConfigOrigin::from_path(PathBuf::from("future.jsonc"), None),
        br#"{"image":"alpine","futureProperty":{"enabled":true}}"#,
    )?;
    let config = parsed.validate()?;
    assert!(config.metadata.extensions.contains_key("futureProperty"));
    assert_eq!(config.diagnostics.len(), 1);
    assert_eq!(
        config
            .diagnostics
            .first()
            .map(|diagnostic| diagnostic.path.as_str()),
        Some("/futureProperty")
    );
    Ok(())
}

#[test]
fn discovery_returns_every_supported_candidate() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("sshpod-discovery-{}", process::id()));
    let primary = root.join(".devcontainer/devcontainer.json");
    let root_config = root.join(".devcontainer.json");
    let nested = root.join(".devcontainer/rust/devcontainer.json");
    for path in [&primary, &root_config, &nested] {
        let parent = path.parent().ok_or("test path has no parent")?;
        fs::create_dir_all(parent)?;
        fs::write(path, r#"{"image":"alpine"}"#)?;
    }
    let candidates = devcontainer::discover(&root)?;
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.relative_path.as_str())
            .collect::<Vec<_>>(),
        [
            ".devcontainer/devcontainer.json",
            ".devcontainer.json",
            ".devcontainer/rust/devcontainer.json"
        ]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}
