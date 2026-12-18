use super::{Outcome, Support, UNIT_COMPLETE, UNIT_UNREADABLE, classify};

const OLD: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.7.1.service");
const EARLY: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.8.0.service");
const NEW: &str = include_str!("../../../../../tests/fixtures/podman-restart/v5.8.2.service");
const BACKPORT: &str =
    include_str!("../../../../../tests/fixtures/podman-restart/distribution.conf");

const PODMAN: &str = "/usr/bin/podman";

fn installed(template: &str) -> String {
    template.replace("@@PODMAN@@", PODMAN)
}

fn parse(version: &str, tail: &str) -> Support {
    Support::parse(Some(&format!("{PODMAN}\n{version}\n{tail}")))
}

#[test]
fn recognizes_the_upstream_startup_and_shutdown_changes_and_a_distribution_backport() {
    for (unit, expected) in [
        (installed(OLD), Support::AlwaysOnly),
        (installed(EARLY), Support::StopsAsUser),
        (installed(NEW), Support::Supported),
        (installed(&format!("{OLD}\n{BACKPORT}")), Support::Supported),
    ] {
        assert_eq!(classify(&unit, PODMAN), Some(expected), "{unit}");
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
        modern.replace(
            "Type=oneshot",
            "# /etc/containers/containers.conf controls the engine\nType=oneshot",
        ),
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
        let result = parse("podman version 5.8.2", &format!("{unit}{UNIT_COMPLETE}"));
        assert_eq!(result, Support::UnrecognizedUnit, "{unit:?}");
        assert_eq!(result.check(true, true).status, Outcome::Warn);
    }
}

#[test]
fn a_different_executable_makes_boot_policy_unknown() {
    let installed = installed(NEW);
    for unit in [
        installed.replace("ExecStart=/usr/bin/", "ExecStart=/opt/example/bin/"),
        installed.replace("ExecStop=/usr/bin/", "ExecStop=/opt/example/bin/"),
    ] {
        let support = parse("podman version 5.8.2", &format!("{unit}{UNIT_COMPLETE}"));
        assert_eq!(support, Support::ExecutableMismatch);
        assert_eq!(support.check(true, true).status, Outcome::Warn);
    }
}

#[test]
fn only_the_found_and_the_resolved_name_identify_the_executable() {
    let modern = installed(NEW);
    for (names, expected) in [
        ("/bin/podman /usr/bin/podman", Support::Supported),
        ("/usr/bin/podman /bin/podman", Support::Supported),
        // The probe sends two names at most; a third is not one of them.
        (
            "/bin/podman /opt/podman /usr/bin/podman",
            Support::ExecutableUnavailable,
        ),
        ("/bin/podman", Support::ExecutableMismatch),
    ] {
        assert_eq!(classify(&modern, names), Some(expected), "{names}");
    }
}

#[test]
fn malformed_executable_frames_do_not_establish_boot_support() {
    let unit = installed(NEW);
    for names in [
        "relative /usr/bin/podman",
        "/usr/bin/podman relative",
        "/usr/bin/podman /bin/podman /opt/podman",
        "/usr/bin/podman  /bin/podman",
        "/usr/bin/podman /bin/podman\t",
    ] {
        let tail = format!("{names}\npodman version 5.8.2\n{unit}{UNIT_COMPLETE}");
        assert_eq!(Support::parse(Some(&tail)), Support::ExecutableUnavailable);
    }
}

#[test]
fn an_unverified_executable_is_unknown_for_a_modern_unit() {
    let modern = installed(NEW);
    let tail = format!("\npodman version 5.8.2\n{modern}{UNIT_COMPLETE}");
    let support = Support::parse(Some(&tail));
    assert_eq!(support, Support::ExecutableUnavailable);
    let check = support.check(true, true);
    assert_eq!(check.status, Outcome::Warn);
    assert!(check.detail.contains("could not verify"));
}

#[test]
fn an_always_only_filter_is_reported_even_when_the_executable_differs() {
    let old = installed(OLD).replace(PODMAN, "/bin/podman");
    assert_eq!(
        parse("podman version 5.7.1", &format!("{old}{UNIT_COMPLETE}")),
        Support::AlwaysOnly
    );
}

#[test]
fn drop_ins_do_not_inherit_the_preceding_files_section() {
    let old = installed(OLD);
    let valid_drop_in = "# /usr/lib/systemd/system/podman-restart.service.d/10-timeout.conf\n[Service]\nTimeoutStopFailureMode=abort";
    let no_section = BACKPORT
        .replace("[Service]\n", "")
        .replace("10-boot.conf", "20-boot.conf");
    let cat = format!("{old}\n{valid_drop_in}\n{no_section}");
    assert_eq!(
        parse("podman version 5.8.2", &format!("{cat}{UNIT_COMPLETE}")),
        Support::UnrecognizedUnit
    );
}

#[test]
fn a_modern_unit_cannot_pass_with_an_older_or_unverified_binary() {
    let modern = format!("{}{UNIT_COMPLETE}", installed(NEW));
    for version in ["5.4.2", "5.8.0", "5.8.1", "5.8.2-rc1", "garbage", ""] {
        let support = parse(&format!("podman version {version}"), &modern);
        assert_eq!(support, Support::UnverifiedRelease, "{version}");
        assert_eq!(support.check(true, true).status, Outcome::Warn);
    }

    assert_eq!(parse("podman version 5.8.2", &modern), Support::Supported);
    let early = format!("{}{UNIT_COMPLETE}", installed(EARLY));
    assert_eq!(parse("podman version 5.8.1", &early), Support::StopsAsUser);
    assert_eq!(
        parse("podman version 5.7.1", &early),
        Support::UnverifiedRelease
    );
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
        let support = parse(output, UNIT_UNREADABLE);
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
