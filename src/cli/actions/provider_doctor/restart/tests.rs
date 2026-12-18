use super::{Outcome, Support, UNIT_COMPLETE, VERSION, VERSION_COMPLETE, classify};

const OLD: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.7.1.service");
const EARLY: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.8.0.service");
const NEW: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.8.2.service");
const BACKPORT: &str =
    include_str!("../../../../../tests/fixtures/podman-restart/distribution.conf");

fn installed(template: &str) -> String {
    template.replace("@@PODMAN@@", "/usr/bin/podman")
}

#[test]
fn recognizes_the_upstream_startup_and_shutdown_changes_and_a_distribution_backport() {
    for (unit, expected) in [
        (installed(OLD), Support::AlwaysOnly),
        (installed(EARLY), Support::StopsAsUser),
        (installed(NEW), Support::Supported),
        (installed(&format!("{OLD}\n{BACKPORT}")), Support::Supported),
    ] {
        assert_eq!(classify(&unit), Some(expected), "{unit}");
    }
}

#[test]
fn does_not_infer_support_from_an_unrecognized_unit_or_a_restrictive_override() {
    let modern = installed(NEW);
    let cases = [
        String::new(),
        "garbage".to_owned(),
        modern.replace("/usr/bin/podman", "/bin/sh -c /usr/bin/podman"),
        modern.replace("true\nExecStop", "true --filter label=some-label\nExecStop"),
        modern.replace("true\nExecStop", "true\u{a0}\nExecStop"),
        modern.replace("start --all", "start \\\n --all"),
        modern.replace("start --all", "start\0 --all"),
        modern.replace("start --all", "start --all --latest"),
        modern.replace("$LOGGING", "$OTHER"),
        modern.replace("--log-level=info", "--remote"),
        modern.replace(
            "Type=oneshot",
            "Type=oneshot\nEnvironmentFile=-/etc/default/podman",
        ),
        format!("{modern}\n[Service]\nExecStart=/usr/bin/false\n"),
        format!("{modern}\n[Service]\nExecStart=\n"),
        format!("{modern}\n[Service]\nExecStartPre=/usr/bin/false\n"),
        format!("{modern}\n[Service]\nUser=example\n"),
        format!("{modern}\n[Unit]\nConditionPathExists=/example\n"),
        format!("{modern}\n[Service]\nExecStop=\nExecStop=/usr/bin/podman stop --all\n"),
    ];
    for unit in cases {
        let result = Support::parse(Some(&format!("{unit}{UNIT_COMPLETE}")));
        assert_eq!(result, Support::UnrecognizedUnit, "{unit:?}");
        assert_eq!(result.check(true, true).status, Outcome::Warn);
    }
}

#[test]
fn an_unreadable_unit_uses_the_version_as_an_advisory_only() {
    for (output, version, detail) in [
        ("podman version 5.7.1", Some((5, 7, 1)), "older than 5.8.0"),
        ("podman version 5.8.0", Some((5, 8, 0)), "5.8.0 and 5.8.1"),
        ("podman version 5.8.2", Some((5, 8, 2)), "since 5.8.2"),
        ("podman version 6.0.0+ds1", Some((6, 0, 0)), "since 5.8.2"),
        (
            "podman version 6.0.0-rc1",
            None,
            "determine the Podman release",
        ),
        ("garbage", None, "determine the Podman release"),
    ] {
        let support = Support::parse(Some(&format!("{VERSION}{output}\n{VERSION_COMPLETE}")));
        assert_eq!(support, Support::Unreadable(version));
        let row = support.check(true, true);
        assert_eq!(row.status, Outcome::Warn);
        assert!(row.detail.starts_with("unknown"));
        assert!(row.detail.contains(detail), "{}", row.detail);
    }
    assert_eq!(Support::parse(None), Support::Unknown);
    assert_eq!(Support::Supported.check(true, false).status, Outcome::Warn);
    assert_eq!(Support::Supported.check(false, false).status, Outcome::Skip);
}
