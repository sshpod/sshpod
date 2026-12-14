use std::{collections::BTreeSet, error::Error};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    Document, FeatureManifest, FeatureMetadataError, FeatureRequest, FeatureRuntime,
    FeatureSetting, document, feature_name,
};
use crate::devcontainer::{
    RuntimeOptions, RuntimeOptionsTemplate, SecurityOption, capability::GrantableCapability,
    error::RuntimeOptionError,
};

#[test]
fn rejects_decoded_prototype_keys_at_every_manifest_depth() -> Result<()> {
    for (encoded, decoded) in [
        ("__proto__", "__proto__"),
        (r"\u005f_proto__", "__proto__"),
        ("constructor", "constructor"),
        (r"constr\u0075ctor", "constructor"),
        ("prototype", "prototype"),
        (r"proto\u0074ype", "prototype"),
    ] {
        for manifest in [
            format!(r#"{{"{encoded}":{{"dependsOn":{{"a":{{}}}}}}}}"#),
            format!(r#"{{"customizations":[{{"nested":{{"{encoded}":null}}}}]}}"#),
        ] {
            assert!(
                matches!(
                    FeatureManifest::parse("./tool", manifest.as_bytes()),
                    Err(FeatureMetadataError::PrototypeKey { key, .. }) if key == decoded
                ),
                "{manifest}"
            );
        }
    }
    let manifest = FeatureManifest::parse(
        "./tool",
        br#"{"x-note":["__proto__","constructor","prototype"],"init":true}"#,
    )?;
    assert_eq!(
        manifest
            .request
            .settings()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        ["init"]
    );
    Ok(())
}

#[test]
fn rejects_ten_thousand_nested_arrays_without_recursing() {
    let nested = format!("{}0{}", "[".repeat(10_000), "]".repeat(10_000));
    assert!(matches!(
        attribute_unlocked(nested.as_bytes(), None, &[]),
        Err(FeatureMetadataError::TooDeep(Document::Label))
    ));
    assert!(matches!(
        attribute_unlocked(b"[]", Some(nested.as_bytes()), &[]),
        Err(FeatureMetadataError::TooDeep(Document::BaseLabel))
    ));
    assert!(matches!(
        FeatureManifest::parse("./tool", nested.as_bytes()),
        Err(FeatureMetadataError::TooDeep(Document::Manifest))
    ));
}

#[test]
fn nesting_limit_counts_containers_but_not_strings_or_comments() -> Result<()> {
    for document in [Document::Label, Document::BaseLabel, Document::Manifest] {
        for depth in [128, 129] {
            let nested = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            let result = document::value(nested.as_bytes(), document);
            if depth == 128 {
                assert!(result.is_ok(), "{document}: {result:?}");
            } else {
                assert!(
                    matches!(result, Err(FeatureMetadataError::TooDeep(kind)) if kind == document)
                );
            }
            assert_eq!(
                document::entries(nested.as_bytes(), document).is_ok(),
                depth == 128
            );
        }
    }
    let brackets = "[{}]".repeat(10_000);
    let manifest = format!(
        "/* {brackets} */ {{\"x-note\":{}, // {brackets}\n\"init\":true}}",
        serde_json::to_string(&format!("\\\"{brackets}"))?
    );
    let manifest = FeatureManifest::parse("./tool", manifest.as_bytes())?;
    assert_eq!(
        manifest
            .request
            .settings()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        ["init"]
    );
    Ok(())
}
fn attribute_unlocked(
    label: &[u8],
    base: Option<&[u8]>,
    declared: &[&str],
) -> Result<FeatureRuntime, FeatureMetadataError> {
    FeatureRuntime::attribute(label, base, declared, &BTreeSet::new(), None)
}

fn base_label(base: &[Value]) -> Result<Option<Vec<u8>>> {
    Ok(if base.is_empty() {
        None
    } else {
        Some(serde_json::to_vec(base)?)
    })
}

fn attribute(entries: &Value, base: &[Value], declared: &[&str]) -> Result<FeatureRuntime> {
    Ok(attribute_unlocked(
        &serde_json::to_vec(entries)?,
        base_label(base)?.as_deref(),
        declared,
    )?)
}

/// The error with its causes, as the command line reports it.
fn chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn rejected_with_base(label: &[u8], base: Option<&[u8]>, declared: &[&str]) -> Result<String> {
    match attribute_unlocked(label, base, declared) {
        Ok(runtime) => bail!("accepted {runtime:?}"),
        Err(error) => Ok(chain(&error)),
    }
}

fn rejected(label: &[u8], base: &[Value], declared: &[&str]) -> Result<String> {
    rejected_with_base(label, base_label(base)?.as_deref(), declared)
}

fn rejected_entries(entries: &Value, base: &[Value], declared: &[&str]) -> Result<String> {
    rejected(&serde_json::to_vec(entries)?, base, declared)
}

fn manifest_error(bytes: &[u8]) -> Result<String> {
    match FeatureManifest::parse("./tool", bytes) {
        Ok(manifest) => bail!("accepted {manifest:?}"),
        Err(error) => Ok(chain(&error)),
    }
}

fn project(init: Option<bool>, cap_add: &[&str], security: &[&str]) -> Result<RuntimeOptions> {
    let owned = |values: &[&str]| values.iter().map(|&v| v.to_owned()).collect::<Vec<_>>();
    RuntimeOptionsTemplate::parse(&[], init, &owned(security), &owned(cap_add))
        .map_err(|errors| anyhow!("{errors:?}"))?
        .resolve_with(|_| bail!("no variables"))
        .map_err(|errors| anyhow!("{errors:?}"))
}

fn capability(name: &str) -> Result<GrantableCapability> {
    GrantableCapability::parse(name).ok_or_else(|| anyhow!("{name}"))
}

fn settings(runtime: &FeatureRuntime) -> Vec<(String, Vec<String>)> {
    runtime
        .requests()
        .map(|request| {
            (
                request.feature().to_owned(),
                request.settings().map(|s| s.to_string()).collect(),
            )
        })
        .collect()
}

#[test]
fn attributes_feature_entries_after_the_base_prefix_in_installation_order() -> Result<()> {
    let base = [
        json!({"remoteUser":"base"}),
        json!({"id":"inherited","capAdd":["SYS_ADMIN"]}),
    ];
    let runtime = attribute(
        &json!([
            {"remoteUser":"base"},
            {"id":"inherited","capAdd":["SYS_ADMIN"]},
            {"id":"second","capAdd":["NET_RAW"]},
            {"id":"inherited","capAdd":["CHOWN"]},
            {"id":"first","init":true,"customizations":{"tool":{"x":1}},"privileged":false},
            {"id":"inert"},
            {"remoteUser":"config","capAdd":["SYS_ADMIN"],"mounts":["x"]},
        ]),
        &base,
        &["first", "second", "inert", "inherited"],
    )?;
    assert_eq!(
        settings(&runtime),
        [
            (r#""second""#.to_owned(), vec!["capAdd NET_RAW".to_owned()]),
            (r#""inherited""#.to_owned(), vec!["capAdd CHOWN".to_owned()]),
            (r#""first""#.to_owned(), vec!["init".to_owned()]),
        ]
    );
    assert!(runtime.contributes());
    let inert = attribute(&json!([{"id":"a"}]), &[], &["a"])?;
    assert!(!inert.contributes());
    assert_eq!(
        inert.apply(&project(None, &[], &[])?),
        project(None, &[], &[])?
    );
    Ok(())
}

#[test]
fn attributes_locked_dependencies_and_requires_new_entries_for_direct_features() -> Result<()> {
    let locked = BTreeSet::from(["dependency".to_owned()]);
    let label = br#"[{"id":"dependency","init":true},{"id":"direct"}]"#;
    let runtime = FeatureRuntime::attribute(label, None, &["direct"], &locked, None)?;
    assert_eq!(
        settings(&runtime),
        [(r#""dependency""#.to_owned(), vec!["init".to_owned()])]
    );
    assert!(matches!(
        FeatureRuntime::attribute(label, None, &["missing"], &locked, None),
        Err(FeatureMetadataError::Undeclared { .. })
    ));
    assert!(matches!(
        FeatureRuntime::attribute(
            br#"[{"id":"dependency"}]"#,
            None,
            &["direct"],
            &locked,
            None
        ),
        Err(FeatureMetadataError::Missing { .. })
    ));
    assert!(matches!(
        FeatureRuntime::attribute(label, None, &["direct"], &BTreeSet::new(), None),
        Err(FeatureMetadataError::Undeclared { .. })
    ));
    Ok(())
}

#[test]
fn merges_init_as_or_and_capabilities_as_canonical_unions() -> Result<()> {
    let runtime = attribute(
        &json!([
            {"id":"a","init":true,"capAdd":["cap_net_raw","CHOWN"],"securityOpt":["label=disable"]},
            {"id":"b","init":false,"capAdd":["NET_RAW","CAP_CHOWN","Cap_Kill"],"securityOpt":["no-new-privileges","label=disable"]},
        ]),
        &[],
        &["b", "a"],
    )?;
    let merged = runtime.apply(&project(Some(false), &["chown"], &["no-new-privileges"])?);
    assert!(merged.init());
    assert_eq!(
        merged.cap_add(),
        [
            capability("CHOWN")?,
            capability("KILL")?,
            capability("NET_RAW")?
        ]
    );
    assert_eq!(
        merged.security_options(),
        [
            SecurityOption::LabelDisable,
            SecurityOption::NoNewPrivileges
        ]
    );
    let quiet = attribute(&json!([{"id":"a","init":false}]), &[], &["a"])?;
    assert!(quiet.apply(&project(Some(true), &[], &[])?).init());
    assert!(!quiet.apply(&project(None, &[], &[])?).init());
    assert_eq!(
        runtime
            .requests()
            .flat_map(FeatureRequest::settings)
            .collect::<Vec<_>>(),
        [
            FeatureSetting::Init,
            FeatureSetting::CapAdd(capability("CHOWN")?),
            FeatureSetting::CapAdd(capability("NET_RAW")?),
            FeatureSetting::SecurityOpt(SecurityOption::LabelDisable),
            FeatureSetting::CapAdd(capability("CHOWN")?),
            FeatureSetting::CapAdd(capability("KILL")?),
            FeatureSetting::CapAdd(capability("NET_RAW")?),
            FeatureSetting::SecurityOpt(SecurityOption::LabelDisable),
            FeatureSetting::SecurityOpt(SecurityOption::NoNewPrivileges),
        ]
    );
    Ok(())
}

#[test]
fn rejects_duplicate_keys_in_either_order_and_at_any_depth() -> Result<()> {
    for label in [
        r#"[{"id":"a","capAdd":["NET_RAW"],"capAdd":[]}]"#,
        r#"[{"id":"a","capAdd":[],"capAdd":["NET_RAW"]}]"#,
        r#"[{"id":"a","init":false,"init":true}]"#,
        r#"[{"id":"a","init":false,"in\u0069t":true}]"#,
        r#"[{"id":"a","\u0069nit":true,"init":false}]"#,
        r#"[{"id":"a","id":"b"}]"#,
        r#"[{"id":"a","customizations":{"tool":{"x":1,"x":2}}}]"#,
        r#"[{"remoteUser":"x","remoteUser":"y"},{"id":"a"}]"#,
    ] {
        let error = rejected(label.as_bytes(), &[], &["a", "b"])?;
        assert!(
            error.starts_with(
                "duplicate object key in Feature image devcontainer.metadata at line 1 column"
            ),
            "{label}: {error}"
        );
    }
    assert_eq!(
        rejected(b"[{\"id\":\"a\",\n  \"id\":\"a\"}]", &[], &["a"])?,
        "duplicate object key in Feature image devcontainer.metadata at line 2 column 3"
    );
    Ok(())
}

#[test]
fn rejects_a_base_label_with_a_duplicate_key_in_either_order() -> Result<()> {
    // A last-wins reading of either base would match the built prefix.
    for (base, built, column) in [
        (
            r#"[{"id":"tool","id":"other"}]"#,
            r#"[{"id":"other"},{"id":"tool","capAdd":["NET_RAW"]}]"#,
            15,
        ),
        (
            r#"[{"id":"other","id":"tool"}]"#,
            r#"[{"id":"tool"},{"id":"other","capAdd":["NET_RAW"]}]"#,
            16,
        ),
    ] {
        assert_eq!(
            rejected_with_base(built.as_bytes(), Some(base.as_bytes()), &["tool", "other"])?,
            format!(
                "duplicate object key in base image devcontainer.metadata at line 1 column {column}"
            ),
            "{base}"
        );
    }
    Ok(())
}

#[test]
fn compares_base_entries_losslessly_but_ignores_formatting() -> Result<()> {
    let mismatch = "Feature image devcontainer.metadata does not begin with the base image's entries, so Feature settings cannot be attributed";
    for (base, built) in [
        (r#"[{},{"id":"base"}]"#, r#"[{"id":"base"},{"id":"a"}]"#),
        (
            r#"[{"x":0.100000000000000001}]"#,
            r#"[{"x":0.1},{"id":"a"}]"#,
        ),
        (r#"[{"x":1.0}]"#, r#"[{"x":1},{"id":"a"}]"#),
        (r#"[{"a":1,"b":2}]"#, r#"[{"b":2,"a":1},{"id":"a"}]"#),
        (r#"[{"x":[{}]}]"#, r#"[{"x":[]},{"id":"a"}]"#),
    ] {
        assert_eq!(
            rejected_with_base(built.as_bytes(), Some(base.as_bytes()), &["a"])?,
            mismatch,
            "{base} {built}"
        );
    }
    for (base, built) in [
        (
            "[ {\"x\" : 0.100000000000000001 } ]",
            r#"[{"x":0.100000000000000001},{"id":"a","init":true}]"#,
        ),
        (
            r#"[{"x":"\u0041\n"}]"#,
            r#"[{"x":"A\u000a"},{"id":"a","init":true}]"#,
        ),
    ] {
        assert!(
            attribute_unlocked(built.as_bytes(), Some(base.as_bytes()), &["a"])?.contributes(),
            "{base} {built}"
        );
    }
    Ok(())
}

#[test]
fn accepts_single_object_labels_and_rejects_unattributed_shapes() -> Result<()> {
    let single = br#"{"id":"a","init":true}"#;
    assert!(attribute_unlocked(single, None, &["a"])?.contributes());
    let runtime = attribute_unlocked(
        br#"[{"remoteUser":"x"},{"id":"a","init":true}]"#,
        Some(br#"{"remoteUser":"x"}"#),
        &["a"],
    )?;
    assert!(runtime.contributes());
    assert_eq!(
        rejected(br#"[{"id":"a"},{},{"remoteUser":"x"}]"#, &[], &["a"])?,
        "Feature image devcontainer.metadata entry 1 has no Feature id and is not the final configuration entry"
    );
    assert_eq!(
        rejected(br#"[{"id":"a"}] // note"#, &[], &["a"])?,
        "invalid JSON in Feature image devcontainer.metadata at line 1 column 14"
    );
    let base: Vec<Value> = (0..128).map(|n| json!({"n":n})).collect();
    let mut entries = base.clone();
    entries.push(json!({"id":"a"}));
    assert_eq!(
        rejected_entries(&Value::Array(entries), &base, &["a"])?,
        "Feature image devcontainer.metadata exceeds 128 entries"
    );
    Ok(())
}

#[test]
fn rejects_malformed_and_null_values_with_the_property() -> Result<()> {
    let entry = "Feature image devcontainer.metadata entry 0: Feature \"a\": ";
    for (value, expected) in [
        (json!({"init":null}), "property \"init\" must be a boolean"),
        (
            json!({"init":"true"}),
            "property \"init\" must be a boolean",
        ),
        (
            json!({"privileged":null}),
            "property \"privileged\" must be a boolean",
        ),
        (
            json!({"capAdd":null}),
            "property \"capAdd\" must be an array of strings",
        ),
        (
            json!({"capAdd":"NET_RAW"}),
            "property \"capAdd\" must be an array of strings",
        ),
        (
            json!({"capAdd":[1]}),
            "property \"capAdd\" must be an array of strings",
        ),
        (
            json!({"securityOpt":[null]}),
            "property \"securityOpt\" must be an array of strings",
        ),
        (
            json!({"capAdd":["NET_RAW","SYS_ADMIN"]}),
            "invalid \"capAdd\" entry: /capAdd/1 \"SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
        ),
        (
            json!({"capAdd":["ALL"]}),
            "invalid \"capAdd\" entry: /capAdd/0 \"ALL\": runtime setting \"cap-add:ALL\" is always rejected; approval cannot enable it.",
        ),
        (
            json!({"capAdd":["NET_RAW,SYS_ADMIN"]}),
            "invalid \"capAdd\" entry: /capAdd/0 \"NET_RAW,SYS_ADMIN\": runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it.",
        ),
        (
            json!({"capAdd":["${localEnv:CAP}"]}),
            "invalid \"capAdd\" entry: /capAdd/0 \"${localEnv:CAP}\": capability names must be literal; variables are not supported",
        ),
        (
            json!({"securityOpt":["seccomp=/tmp/profile.json"]}),
            "invalid \"securityOpt\" entry: /securityOpt/0 \"seccomp=/tmp/profile.json\": unsupported security option; expected label=disable, no-new-privileges, seccomp=unconfined, or apparmor=unconfined",
        ),
        (
            json!({"securityOpt":[""]}),
            "invalid \"securityOpt\" entry: /securityOpt/0 \"\": empty value for \"securityOpt\"",
        ),
    ] {
        let mut object = value.as_object().cloned().unwrap_or_default();
        object.insert("id".into(), json!("a"));
        let error = rejected_entries(&json!([object]), &[], &["a"])?;
        assert_eq!(error, format!("{entry}{expected}"));
    }
    for (label, expected) in [
        (
            b"[{\"id\":\"a\"".as_slice(),
            "invalid JSON in Feature image devcontainer.metadata at line 1 column 10",
        ),
        (
            b"[{\"id\":\"\xff\"}]",
            "invalid JSON in Feature image devcontainer.metadata at line 1 column 9",
        ),
        (
            b"[1]",
            "Feature image devcontainer.metadata entry 0 must be an object",
        ),
        (
            b"null",
            "Feature image devcontainer.metadata entry 0 must be an object",
        ),
        (
            br#"[{"id":null}]"#,
            "Feature image devcontainer.metadata entry 0 has an invalid Feature id",
        ),
    ] {
        assert_eq!(rejected(label, &[], &["a"])?, expected);
    }
    Ok(())
}

#[test]
fn exposes_the_runtime_option_error_as_the_source() -> Result<()> {
    let Err(error) = attribute_unlocked(br#"[{"id":"a","capAdd":["SYS_ADMIN"]}]"#, None, &["a"])
    else {
        bail!("accepted SYS_ADMIN");
    };
    let source = error.source().ok_or_else(|| anyhow!("no source"))?;
    assert!(source.downcast_ref::<RuntimeOptionError>().is_some());
    assert!(!error.to_string().contains("SYS_ADMIN"), "{error}");
    Ok(())
}

#[test]
fn escapes_and_bounds_hostile_capability_and_security_option_text() -> Result<()> {
    let hostile = format!("\u{1b}[31m\n{}", "A".repeat(63 * 1024));
    for property in ["capAdd", "securityOpt"] {
        let error = rejected_entries(&json!([{"id":"a", property:[hostile]}]), &[], &["a"])?;
        assert!(!error.chars().any(char::is_control), "{error:?}");
        assert!(error.contains(r#""\u{1b}[31m\nAAA"#), "{error}");
        assert!(error.len() < 400, "{}", error.len());
    }
    Ok(())
}

#[test]
fn rejects_each_deferred_runtime_property_naming_the_feature() -> Result<()> {
    for (property, value) in [
        ("privileged", json!(true)),
        ("mounts", json!([])),
        (
            "mounts",
            json!([{"type":"volume","target":"/var//run/./sshpod-agent"}]),
        ),
        ("entrypoint", json!("/usr/local/share/init.sh")),
        ("entrypoint", json!(null)),
        ("entrypoint", json!("")),
        ("initializeCommand", json!("true")),
        ("onCreateCommand", json!("true")),
        ("updateContentCommand", json!("true")),
        ("postCreateCommand", json!(["true"])),
        ("postStartCommand", json!({"x":"true"})),
        ("postAttachCommand", json!("true")),
        ("waitFor", json!("postStartCommand")),
        ("containerEnv", json!({"A":"b"})),
        ("version", json!("1.0.0")),
        ("containerUser", json!("root")),
        ("allow", json!(["host-network"])),
        ("runArgs", json!(["--network=host"])),
    ] {
        let entries = json!([{"id":"ghcr.io/x/tool:1", property:value}]);
        assert_eq!(
            rejected_entries(&entries, &[], &["ghcr.io/x/tool:1"])?,
            format!(
                "Feature image devcontainer.metadata entry 0: Feature \"ghcr.io/x/tool:1\": unsupported property \"{property}\""
            )
        );
    }
    Ok(())
}

#[test]
fn bounds_entries_and_label_size_at_the_exact_limits() -> Result<()> {
    let base: Vec<Value> = (0..127).map(|n| json!({"n":n})).collect();
    let mut entries = base.clone();
    entries.push(json!({"id":"a","init":true}));
    assert!(attribute(&Value::Array(entries.clone()), &base, &["a"])?.contributes());
    entries.push(json!({"remoteUser":"config"}));
    assert_eq!(
        rejected_entries(&Value::Array(entries), &base, &["a"])?,
        "Feature image devcontainer.metadata exceeds 128 entries"
    );

    let mut label = serde_json::to_vec(&json!([{"id":"a","init":true}]))?;
    label.resize(64 * 1024, b' ');
    assert!(attribute_unlocked(&label, None, &["a"])?.contributes());
    label.push(b' ');
    assert_eq!(
        rejected(&label, &[], &["a"])?,
        "Feature image devcontainer.metadata exceeds 64 KiB"
    );
    Ok(())
}

#[test]
fn fails_closed_when_provenance_does_not_match_the_build() -> Result<()> {
    let base = [
        json!({"remoteUser":"base"}),
        json!({"id":"inherited","init":true}),
    ];
    let mismatch = "Feature image devcontainer.metadata does not begin with the base image's entries, so Feature settings cannot be attributed";
    for (entries, declared, expected) in [
        (json!([{"remoteUser":"other"},{"id":"inherited","init":true},{"id":"a"}]), vec!["a"], mismatch.to_owned()),
        (json!([{"id":"inherited","init":true},{"remoteUser":"base"},{"id":"a"}]), vec!["a"], mismatch.to_owned()),
        (json!([{"remoteUser":"base"}]), vec!["a"], mismatch.to_owned()),
        (json!([{"id":"a"}]), vec!["a"], mismatch.to_owned()),
        (
            json!([{"remoteUser":"base"},{"id":"inherited","init":true},{"id":"a"},{"id":"dependency","capAdd":["NET_RAW"]}]),
            vec!["a"],
            "Feature image devcontainer.metadata entry 3: Feature \"dependency\" is not declared by the project; transitive OCI Features require a complete frozen lockfile".to_owned(),
        ),
        (
            json!([{"remoteUser":"base"},{"id":"inherited","init":true},{"id":"a"}]),
            vec!["a", "b"],
            "Feature image devcontainer.metadata has no entry for declared Feature \"b\"".to_owned(),
        ),
        (
            json!([{"remoteUser":"base"},{"id":"inherited","init":true}]),
            vec!["inherited"],
            "Feature image devcontainer.metadata has no entry for declared Feature \"inherited\"".to_owned(),
        ),
        (
            json!([{"remoteUser":"base"},{"id":"inherited","init":true},{"id":"inherited"},{"id":"inherited","init":true}]),
            vec!["inherited"],
            "Feature image devcontainer.metadata entry 3: Feature \"inherited\" appears more than once, so its settings cannot be attributed".to_owned(),
        ),
        (
            json!([{"remoteUser":"base"},{"id":"inherited","init":true},{"remoteUser":"x"},{"id":"a"}]),
            vec!["a"],
            "Feature image devcontainer.metadata entry 2 has no Feature id and is not the final configuration entry".to_owned(),
        ),
    ] {
        assert_eq!(rejected_entries(&entries, &base, &declared)?, expected, "{entries}");
    }
    Ok(())
}

#[test]
fn escapes_hostile_feature_ids_and_property_names() -> Result<()> {
    let id = "./tool\u{1b}[2J\nforged\u{202e}";
    for (entries, declared) in [
        (json!([{"id":id,"mounts":[]}]), vec![id]),
        (json!([{"id":"a","bad\u{1b}[31m\nkey":true}]), vec!["a"]),
        (json!([{"id":id}]), vec!["a"]),
    ] {
        let error = rejected_entries(&entries, &[], &declared)?;
        assert!(
            !error.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{error:?}"
        );
        assert!(
            error.contains(r#""./tool\u{1b}[2J\nforged\u{202e}""#)
                || error.contains(r#""bad\u{1b}[31m\nkey""#),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn keeps_long_feature_references_distinguishable_and_bounded() -> Result<()> {
    let prefix = format!("ghcr.io/x/{}", "a".repeat(300));
    let (first, second) = (format!("{prefix}@sha256:1"), format!("{prefix}@sha256:2"));
    let runtime = attribute(
        &json!([
            {"id":first,"capAdd":["NET_RAW"]},
            {"id":second,"capAdd":["CHOWN"]},
        ]),
        &[],
        &[&first, &second],
    )?;
    let names: Vec<_> = runtime.requests().map(FeatureRequest::feature).collect();
    assert_eq!(names, [feature_name(&first), feature_name(&second)]);
    assert_ne!(names.first(), names.last());
    for name in names {
        assert!(name.len() < 300, "{name}");
        assert!(name.starts_with(r#""ghcr.io/x/aaa"#), "{name}");
    }
    let pinned = format!("ghcr.io/x/tool@sha256:{}", "f".repeat(64));
    assert_eq!(feature_name(&pinned), format!("\"{pinned}\""));
    Ok(())
}

#[test]
fn reads_local_manifests_as_jsonc_tolerating_build_only_properties() -> Result<()> {
    let manifest = FeatureManifest::parse(
        "./tool",
        br#"{
            // Descriptive and build-time fields stay in the manifest.
            "id":"tool", "version":"1.0.0", "name":"Tool", "description":"x",
            "documentationURL":"https://example.invalid", "licenseURL":"https://example.invalid",
            "keywords":["x"], "deprecated":false, "legacyIds":["old"],
            "options":{"x":{"type":"string","default":""}},
            "containerEnv":{"A":"b"}, "installsAfter":["ghcr.io/x/base"],
            /* A dependency the project must declare. */
            "dependsOn":{"ghcr.io/x/dep\n:1":{}},
            "init":true, "capAdd":["NET_RAW"], "privileged":false,
            "customizations":{}
        }"#,
    )?;
    assert_eq!(manifest.request.feature(), r#""./tool""#);
    assert_eq!(
        manifest
            .request
            .settings()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        ["init", "capAdd NET_RAW"]
    );
    assert_eq!(manifest.dependencies, ["ghcr.io/x/dep\n:1"]);
    for property in [
        "mounts",
        "entrypoint",
        "initializeCommand",
        "onCreateCommand",
        "postStartCommand",
        "waitFor",
        "runArgs",
        "containerUser",
        "remoteUser",
    ] {
        assert_eq!(
            manifest_error(&serde_json::to_vec(&json!({property:[]}))?)?,
            format!("Feature \"./tool\": unsupported property \"{property}\"")
        );
    }
    for (bytes, expected) in [
        (
            br#"{"init":true,"init":false}"#.as_slice(),
            "duplicate object key in devcontainer-feature.json at line 1 column 14",
        ),
        (
            b"{\"init\":true,\n /* x */ \"init\":false}",
            "duplicate object key in devcontainer-feature.json at line 2 column 10",
        ),
        (b"[]", "devcontainer-feature.json must contain an object"),
        (
            br#"{"privileged":true}"#,
            "Feature \"./tool\": unsupported property \"privileged\"",
        ),
        (
            br#"{"dependsOn":["ghcr.io/x/dep:1"]}"#,
            "Feature \"./tool\": property \"dependsOn\" must be an object",
        ),
        (
            br#"{"init":true,}"#,
            "invalid JSON in devcontainer-feature.json at line 1 column 13",
        ),
    ] {
        assert_eq!(manifest_error(bytes)?, expected);
    }
    let mut large = b"{}".to_vec();
    large.resize(1024 * 1024, b' ');
    FeatureManifest::parse("./tool", &large)?;
    large.push(b' ');
    assert_eq!(
        manifest_error(&large)?,
        "devcontainer-feature.json exceeds 1 MiB"
    );
    Ok(())
}

#[test]
fn reads_labels_as_strict_json_tokens() -> Result<()> {
    let escaped = br#"[{"id":"a","customizations":{"note":"\t"},"init":true}]"#;
    assert!(attribute_unlocked(escaped, None, &["a"])?.contributes());
    let malformed = "invalid JSON in Feature image devcontainer.metadata at line 1 column";
    for label in [
        "[{\"id\":\"a\",\"customizations\":{\"note\":\"\t\"}}]",
        "[{\"id\":\"a\",\u{a0}\"init\":true}]",
        "[{\"id\":\"a\"}]\u{2003}",
    ] {
        let error = rejected(label.as_bytes(), &[], &["a"])?;
        assert!(error.starts_with(malformed), "{label:?}: {error}");
    }
    let base = "[{\"remoteUser\":\"\tbase\"}]";
    let error = rejected_with_base(
        br#"[{"remoteUser":"\tbase"},{"id":"a"}]"#,
        Some(base.as_bytes()),
        &["a"],
    )?;
    assert!(
        error.starts_with("invalid JSON in base image devcontainer.metadata at line 1 column"),
        "{error}"
    );
    // Duplicate keys and exact number text still come from the token tree.
    assert_eq!(
        rejected(br#"[{"id":"a","init":true,"init":false}]"#, &[], &["a"])?,
        "duplicate object key in Feature image devcontainer.metadata at line 1 column 24"
    );
    assert_eq!(
        rejected_with_base(br#"[{"n":1.0},{"id":"a"}]"#, Some(br#"[{"n":1}]"#), &["a"])?,
        "Feature image devcontainer.metadata does not begin with the base image's entries, so Feature settings cannot be attributed"
    );
    Ok(())
}

#[test]
fn ignores_unknown_manifest_keys_but_not_in_label_entries() -> Result<()> {
    let manifest = FeatureManifest::parse(
        "./tool",
        br#"{"$schema":"https://example.invalid/s.json","x-note":{"capAdd":["SYS_ADMIN"]},
            "currentId":"tool","init":true}"#,
    )?;
    assert_eq!(
        manifest
            .request
            .settings()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        ["init"]
    );
    for property in ["$schema", "x-note", "currentId"] {
        assert_eq!(
            rejected_entries(&json!([{"id":"a", property:"x"}]), &[], &["a"])?,
            format!(
                "Feature image devcontainer.metadata entry 0: Feature \"a\": unsupported property \"{property}\""
            )
        );
    }
    for property in [
        "hostRequirements",
        "forwardPorts",
        "overrideCommand",
        "userEnvProbe",
    ] {
        assert_eq!(
            manifest_error(&serde_json::to_vec(&json!({property:{}}))?)?,
            format!("Feature \"./tool\": unsupported property \"{property}\"")
        );
    }
    Ok(())
}

#[test]
fn parses_capability_spellings_and_rejects_malformed_entries() -> Result<()> {
    let runtime = attribute(
        &json!([{"id":"a","init":false,"capAdd":["CAP_NET_RAW","cap_chown","NET_RAW"],"securityOpt":[]}]),
        &[],
        &["a"],
    )?;
    assert_eq!(
        settings(&runtime),
        [(
            r#""a""#.to_owned(),
            vec!["capAdd CHOWN".to_owned(), "capAdd NET_RAW".to_owned()]
        )]
    );
    assert!(!attribute(&json!([{"id":"a","init":false,"capAdd":[]}]), &[], &["a"])?.contributes());
    for capability in ["CAP_", "CAP_CAP_NET_RAW", " NET_RAW", "NET-RAW", ""] {
        let error = rejected_entries(&json!([{"id":"a","capAdd":[capability]}]), &[], &["a"])?;
        assert!(
            error.starts_with(
                "Feature image devcontainer.metadata entry 0: Feature \"a\": invalid \"capAdd\" entry: /capAdd/0 "
            ),
            "{capability:?}: {error}"
        );
    }
    let error = rejected_entries(&json!([{"id":"a","capAdd":["CAP_SYS_ADMIN"]}]), &[], &["a"])?;
    assert!(
        error.ends_with(
            "runtime setting \"cap-add:SYS_ADMIN\" is always rejected; approval cannot enable it."
        ),
        "{error}"
    );
    for value in [json!({}), json!([["NET_RAW"]]), json!(true)] {
        assert_eq!(
            rejected_entries(&json!([{"id":"a","capAdd":value}]), &[], &["a"])?,
            "Feature image devcontainer.metadata entry 0: Feature \"a\": property \"capAdd\" must be an array of strings"
        );
    }
    Ok(())
}

#[test]
fn records_applied_contributions_bound_to_the_fingerprint() -> Result<()> {
    let runtime = attribute(
        &json!([
            {"id":"a","capAdd":["NET_RAW"],"securityOpt":["no-new-privileges"]},
            {"id":"b","init":true,"capAdd":["CHOWN","NET_RAW"]},
        ]),
        &[],
        &["a", "b"],
    )?;
    let record = runtime.record("v1:f");
    assert_eq!(
        record,
        "v1:v1:f:init,capAdd CHOWN,capAdd NET_RAW,securityOpt no-new-privileges"
    );
    let recorded = FeatureRuntime::recorded(&record, "v1:f").ok_or_else(|| anyhow!("record"))?;
    let project = project(None, &[], &[])?;
    assert_eq!(recorded.apply(&project), runtime.apply(&project));
    let empty = FeatureRuntime::recorded("v1:v1:f:", "v1:f").ok_or_else(|| anyhow!("empty"))?;
    assert!(!empty.contributes());
    for forged in [
        "v1:v1:g:init".to_owned(),
        "v2:v1:f:init".to_owned(),
        "v1:v1:f:init,".to_owned(),
        "v1:v1:f:privileged".to_owned(),
        "v1:v1:f:capAdd SYS_ADMIN".to_owned(),
        "v1:v1:f:securityOpt seccomp=/tmp/profile.json".to_owned(),
        format!("v1:v1:f:{}", "init,".repeat(500)),
    ] {
        assert!(
            FeatureRuntime::recorded(&forged, "v1:f").is_none(),
            "{forged}"
        );
    }
    assert!(FeatureRuntime::recorded("v1::init", "").is_none());
    Ok(())
}
