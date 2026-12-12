use super::{ObservedNetworkMode, RuntimeObservation, parse_network_mode};
use serde_json::json;

#[test]
fn inspection_projects_adoption_feature_and_recovery_identity() {
    // SSH receives only this projection, so parsing labels from an unrestricted
    // fixture inspection alone cannot verify that they survive the transport.
    for field in [
        r#""sshpod.subdir-identity""#,
        r#""sshpod.feature-runtime""#,
        r#""sshpod.user-mapping""#,
        r#""Image":{{json .Image}}"#,
    ] {
        assert!(super::FORMAT.contains(field), "missing {field}");
    }
}

#[test]
fn lookup_projects_every_label_the_parser_reads() {
    // The parser destructures `LABELS`, so this covers every label it reads.
    for label in &super::LABELS {
        let selected = match label.limit {
            None => format!(r#" (eq $k "{}")"#, label.key),
            Some(limit) => format!(r#" (and (eq $k "{}") (le (len $v) {limit}))"#, label.key),
        };
        assert!(super::FORMAT.contains(&selected), "missing {}", label.key);
    }
    assert!(super::FORMAT.contains(r#"(and (eq $k "sshpod.agent-generation") (le (len $v) 16))"#));
}

#[test]
fn recorded_folder_must_be_absolute_and_free_of_control_characters() {
    for (folder, valid) in [
        ("/workspaces/project", true),
        ("/work tree/λ", true),
        ("/", true),
        ("", false),
        ("workspaces/project", false),
        ("./project", false),
        ("/work\ntree", false),
        ("/work\0tree", false),
        ("/work\x1b[31mtree", false),
        ("/work\u{9b}tree", false),
    ] {
        assert_eq!(super::valid_folder(folder), valid, "{folder:?}");
    }
}

#[test]
fn observed_userns_reports_only_recognized_mode_and_ids() {
    for (mode, expected) in [
        ("keep-id:gid=34,uid=12", "keep-id:uid=12,gid=34"),
        ("keep-id:other", "keep-id"),
        ("keep-id:uid=12,gid=34,size=4096", "keep-id"),
        ("ns:/private/namespace", "other"),
        ("", "default"),
    ] {
        assert_eq!(super::observed_userns(mode, None), expected, "{mode}");
    }
}

#[test]
fn observes_session_ids_from_podman_private_mappings() {
    for (output, expected) in [
        (
            br#"{"UsernsMode":"private","IDMappings":{"UidMap":["0:1:4242","4242:0:1","4243:4243:61294"],"GidMap":["0:1:4343","4343:0:1","4344:4344:61193"]}}"#.as_slice(),
            "keep-id:uid=4242,gid=4343",
        ),
        (
            br#"{"UsernsMode":"private","IDMappings":{"UidMap":["0:1:1000","1000:0:1","1001:1001:64536"],"GidMap":["0:1:1000","1000:0:1","1001:1001:64536"]}}"#,
            "keep-id:uid=1000,gid=1000",
        ),
        (br#"{"UsernsMode":"","IDMappings":null}"#, "default"),
        (br#"{"UsernsMode":"private","IDMappings":null}"#, "unknown"),
        (br#"{"UsernsMode":"private"}"#, "unknown"),
        (
            br#"{"UsernsMode":"keep-id:gid=34,uid=12","IDMappings":null}"#,
            "keep-id:uid=12,gid=34",
        ),
    ] {
        assert_eq!(
            RuntimeObservation::parse(output).userns_mode.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn rejects_malformed_ambiguous_or_excessive_id_maps() -> anyhow::Result<()> {
    let excessive: Vec<_> = (0..=340).map(|id| format!("{id}:{id}:1")).collect();
    for invalid in [
        json!({}),
        json!("12:0:1"),
        json!([]),
        json!(["12:0:2"]),
        json!(["12:0:1", "13:0:1"]),
        json!(["12:0:1", null]),
        json!(["12:0:1", "1:2"]),
        json!(["12:0:1", "1:2:3:4"]),
        json!(["12:0:1", ":2:3"]),
        json!(["12:0:1", "1:+2:3"]),
        json!(["12:0:1", "1:2:0"]),
        json!(["12:0:1", "1:2:4294967296"]),
        json!(excessive),
    ] {
        for field in ["UidMap", "GidMap"] {
            let mut mappings = json!({"UidMap":["12:0:1"],"GidMap":["34:0:1"]});
            let Some(slot) = mappings.get_mut(field) else {
                anyhow::bail!("ID mappings fixture is missing {field}");
            };
            slot.clone_from(&invalid);
            let output = serde_json::to_vec(&json!({
                "UsernsMode":"private", "IDMappings":mappings, "NetworkMode":"host"
            }))?;
            let observed = RuntimeObservation::parse(&output);
            assert_eq!(observed.userns_mode.as_deref(), Some("unknown"), "{field}");
            assert_eq!(observed.network_mode, Some(ObservedNetworkMode::Host));
        }
    }
    Ok(())
}

#[test]
fn raw_recording_accepts_only_bounded_versioned_option_names() -> anyhow::Result<()> {
    for (label, expected) in [
        (json!("v1:v1:test:"), Some(vec![])),
        (
            json!("v1:v1:test:--hostname,--ulimit,--cpus,--ulimit"),
            Some(vec!["--hostname", "--ulimit", "--cpus", "--ulimit"]),
        ),
        (json!(null), None),
        (json!([]), None),
        (json!(""), None),
        (json!("v1:--cpus"), None),
        (json!("v1:v1:other:--cpus"), None),
        (json!("v2:v1:test:--cpus"), None),
        (json!("v1:v1:test:--cpus=1"), None),
        (json!("v1:v1:test:--device"), None),
        (json!("v1:v1:test:--cpus,"), None),
        (json!("v1:v1:test:--cpus,--cpus"), None),
        (json!("v1:v1:test:--ulimit,--ulimit,--ulimit"), None),
        (json!("v1:v1:test:--hostname\n"), None),
        (json!("v1:v1:test:--hostname\u{1b}"), None),
        (json!("v1:v1:test:--hostname\0"), None),
        (json!("v1:v1:test:--höstname"), None),
        (json!(format!("v1:v1:test:{}", "x".repeat(257))), None),
    ] {
        let bytes = serde_json::to_vec(&json!({
            "Fingerprint":"v1:test", "RawRunArgs":label, "NetworkMode":"host", "SecurityOpt":[], "CapAdd":["NET_RAW"]
        }))?;
        let observation = RuntimeObservation::parse(&bytes);
        assert_eq!(observation.recorded_raw_run_args, expected, "{label}");
        assert_eq!(observation.network_mode, Some(ObservedNetworkMode::Host));
        assert_eq!(observation.security_options, Some(vec![]));
        assert_eq!(observation.cap_add, Some(vec!["NET_RAW".into()]));
    }
    assert_eq!(RuntimeObservation::parse(b"{}").recorded_raw_run_args, None);
    Ok(())
}

#[test]
fn observed_network_modes_classify_relay_and_publishing_eligibility_independently() {
    for (value, expected, permits_relay, publishes) in [
        ("host", ObservedNetworkMode::Host, false, false),
        ("HoSt", ObservedNetworkMode::Host, false, false),
        (
            "ns:/private/net",
            ObservedNetworkMode::NamespacePath,
            false,
            false,
        ),
        (
            "container:abc",
            ObservedNetworkMode::AnotherContainer,
            false,
            false,
        ),
        ("pod:shared", ObservedNetworkMode::Pod, false, false),
        ("pasta", ObservedNetworkMode::Pasta, true, true),
        ("slirp4netns", ObservedNetworkMode::Slirp4netns, true, true),
        ("bridge", ObservedNetworkMode::Bridge, true, true),
        ("private", ObservedNetworkMode::Private, true, true),
        ("default", ObservedNetworkMode::Default, true, true),
        // The relay policy keeps accepting these; publishing never does.
        ("none", ObservedNetworkMode::None, true, false),
        (
            "compose_project_default",
            ObservedNetworkMode::Other,
            true,
            false,
        ),
        (" ", ObservedNetworkMode::Other, true, false),
        ("Pasta", ObservedNetworkMode::Other, true, false),
    ] {
        let mode = ObservedNetworkMode::parse(value);
        assert_eq!(mode, expected, "{value}");
        assert_eq!(mode.is_separate(), permits_relay, "{value}");
        assert_eq!(mode.publishes(), publishes, "{value}");
    }
}

#[test]
fn observation_parser_keeps_network_availability_independent_of_other_fields() {
    for output in [
        b"not JSON".as_slice(),
        b"[]",
        b"{}",
        br#"{"NetworkMode":null}"#,
        br#"{"NetworkMode":42}"#,
        br#"{"NetworkMode":""}"#,
        br#"{"NetworkMode":"host""#,
    ] {
        assert_eq!(RuntimeObservation::parse(output).network_mode, None);
    }
    let observation = RuntimeObservation::parse(
        br#"{"NetworkMode":"host","SecurityOpt":42,"CapAdd":["NET_RAW"]}"#,
    );
    assert_eq!(observation.network_mode, Some(ObservedNetworkMode::Host));
    assert_eq!(observation.security_options, None);
    assert_eq!(observation.cap_add, Some(vec!["NET_RAW".to_owned()]));
}

#[test]
fn the_publishing_network_query_requires_exactly_one_mode() {
    assert_eq!(
        parse_network_mode(r#"{"NetworkMode":"pasta"}"#),
        Some(ObservedNetworkMode::Pasta)
    );
    assert_eq!(
        parse_network_mode(r#"{"NetworkMode":"host"}"#),
        Some(ObservedNetworkMode::Host)
    );
    for output in [
        // Contradictory duplicates in either order: no last value wins.
        r#"{"NetworkMode":"host","NetworkMode":"bridge"}"#,
        r#"{"NetworkMode":"bridge","NetworkMode":"host"}"#,
        r#"{"NetworkMode":"bridge","NetworkMode":"bridge"}"#,
        r#"["bridge"]"#,
        r#"{"NetworkMode":"bridge","Extra":1}"#,
        r#"{"NetworkMode":null}"#,
        r#"{"NetworkMode":""}"#,
        "{}",
        "",
    ] {
        assert_eq!(parse_network_mode(output), None, "{output}");
    }
}
