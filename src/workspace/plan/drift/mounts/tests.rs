use super::*;

const WORKSPACE: &str = "type=bind,source=/src,target=/workspace";
const CACHE: &str = "type=volume,source=cache,target=/cache";
const HOME: &str = "type=volume,source=home,target=/home/dev";
const TOOLS: &str = "type=bind,source=/opt/tools,target=/tools,readonly";
const PROBE: &str = "type=volume,source=probe,target=/workspaces/probe";

/// The first value is the workspace mount. The value doubles as its digest.
fn entries<'a>(mounts: &[&'a str], described: bool) -> Vec<Entry<'a>> {
    mounts
        .iter()
        .enumerate()
        .map(|(index, mount)| Entry {
            position: Position::resolved(index),
            digest: mount,
            described: described.then(|| Described::parse(mount)).flatten(),
        })
        .collect()
}

fn lines(before: &[&str], after: &[&str]) -> Vec<String> {
    report(&entries(before, true), &entries(after, true))
}

/// As against a container recorded by sshpod 0.8.2: digests only.
fn legacy_lines(before: &[&str], after: &[&str]) -> Vec<String> {
    report(&entries(before, false), &entries(after, true))
}

fn report(before: &[Entry<'_>], after: &[Entry<'_>]) -> Vec<String> {
    changes(before, after)
        .into_iter()
        .map(|(name, detail)| format!("{name}: {detail}"))
        .collect()
}

#[test]
fn reads_both_spellings_and_keeps_private_option_values_out() {
    let mount = Described::parse(
        "dst=/data/,src=cache,type=volume,Z,ro=true,volume-opt=o=password=fixture-secret",
    );
    assert_eq!(
        mount.as_ref().map(ToString::to_string).as_deref(),
        Some("volume cache -> /data/ (Z,ro=true,volume-opt=<redacted>)")
    );
    let record = mount.as_ref().and_then(Described::record);
    assert!(
        record
            .as_deref()
            .is_some_and(|record| !record.contains("fixture-secret"))
    );
    assert_eq!(
        record.as_deref().and_then(Described::recorded).as_ref(),
        mount.as_ref()
    );
    assert_eq!(
        Described::parse("type=tmpfs,destination=/scratch,tmpfs-size=64m")
            .map(|mount| mount.to_string())
            .as_deref(),
        Some("tmpfs -> /scratch (tmpfs-size=64m)")
    );
    assert_eq!(
        Described::parse("source=/host dir,target=/data")
            .map(|mount| mount.to_string())
            .as_deref(),
        Some(r#"mount "/host dir" -> /data"#)
    );
}

#[test]
fn ambiguous_values_are_not_described() {
    for mount in [
        "type=volume,source=cache",
        "type=volume,source=cache,target=",
        "type=volume,source=cache,target",
        "type=volume,target=/a,dst=/b",
        "type=volume,source=a,src=b,target=/a",
        "type=bind,type=volume,target=/a",
        r#"type=bind,"source=/a,b",target=/a"#,
        "type=bind,source=/a,target=/a\u{1b}[2J",
    ] {
        assert_eq!(Described::parse(mount), None, "{mount}");
    }
}

#[test]
fn an_appended_or_inserted_mount_is_one_line() {
    let expected = vec!["mounts: + volume probe -> /workspaces/probe".to_owned()];
    let before = [WORKSPACE, CACHE, HOME, TOOLS];
    assert_eq!(
        lines(&before, &[WORKSPACE, CACHE, HOME, TOOLS, PROBE]),
        expected
    );
    assert_eq!(
        lines(&before, &[WORKSPACE, PROBE, CACHE, HOME, TOOLS]),
        expected
    );
    assert_eq!(
        legacy_lines(&before, &[WORKSPACE, CACHE, HOME, TOOLS, PROBE]),
        expected
    );
    assert_eq!(
        legacy_lines(&before, &[WORKSPACE, PROBE, CACHE, HOME, TOOLS]),
        expected
    );
}

#[test]
fn a_removed_mount_is_named_when_its_record_describes_it() {
    let before = [WORKSPACE, CACHE, HOME, TOOLS];
    let after = [WORKSPACE, CACHE, TOOLS];
    assert_eq!(
        lines(&before, &after),
        ["mounts: - volume home -> /home/dev"]
    );
    assert_eq!(
        legacy_lines(&before, &after),
        ["mounts: - earlier mounts[1] (not described in this container's record)"]
    );
}

#[test]
fn a_changed_mount_names_its_target_and_fields() {
    let before = [WORKSPACE, CACHE, HOME, TOOLS];
    let source = "type=volume,source=other,target=/home/dev";
    assert_eq!(
        lines(&before, &[WORKSPACE, CACHE, source, TOOLS]),
        ["mounts: /home/dev: source home -> other"]
    );
    assert_eq!(
        legacy_lines(&before, &[WORKSPACE, CACHE, source, TOOLS]),
        ["mounts: mounts[1] changed; now volume other -> /home/dev \
             (its earlier value was not recorded)"]
    );
    // The same mount moved and changed is still one line.
    assert_eq!(
        lines(&before, &[WORKSPACE, source, TOOLS, CACHE]),
        ["mounts: /home/dev: source home -> other"]
    );
    assert_eq!(
        lines(
            &before,
            &[
                WORKSPACE,
                CACHE,
                HOME,
                "type=volume,source=tools,target=/tools/"
            ]
        ),
        [
            "mounts: /tools/: type bind -> volume; source /opt/tools -> tools; \
             target /tools -> /tools/; options readonly -> none"
        ]
    );
}

#[test]
fn mounts_that_differ_only_in_options_or_spelling_are_changes() {
    let before = [WORKSPACE, TOOLS];
    assert_eq!(
        lines(
            &before,
            &[WORKSPACE, "type=bind,source=/opt/tools,target=/tools,ro,Z"]
        ),
        ["mounts: /tools: options readonly -> Z,ro"]
    );
    for after in [
        "target=/tools,source=/opt/tools,type=bind,readonly",
        "type=bind,src=/opt/tools,dst=/tools,readonly",
    ] {
        assert_eq!(
            lines(&before, &[WORKSPACE, after]),
            ["mounts: /tools: changed in spelling or in an option value sshpod does not print"]
        );
    }
    let secret = |value| format!("type=volume,source=share,target=/share,volume-opt={value}");
    let (old, new) = (secret("fixture-old"), secret("fixture-new"));
    let report = lines(&[WORKSPACE, &old], &[WORKSPACE, &new]);
    assert_eq!(
        report,
        ["mounts: /share: changed in spelling or in an option value sshpod does not print"]
    );
}

#[test]
fn repeated_targets_are_listed_instead_of_paired() {
    let twin = "type=volume,source=second,target=/cache";
    assert_eq!(
        lines(&[WORKSPACE, CACHE], &[WORKSPACE, CACHE, twin]),
        ["mounts: + volume second -> /cache"]
    );
    let third = "type=volume,source=third,target=/cache";
    assert_eq!(
        lines(&[WORKSPACE, CACHE, twin], &[WORKSPACE, third]),
        [
            "mounts: - volume cache -> /cache",
            "mounts: - volume second -> /cache",
            "mounts: + volume third -> /cache",
        ]
    );
    // Identical values cancel one for one.
    assert_eq!(
        lines(&[WORKSPACE, CACHE, CACHE], &[WORKSPACE, CACHE]),
        ["mounts: - volume cache -> /cache"]
    );
}

#[test]
fn reordering_alone_is_reported_once() {
    for report in [lines, legacy_lines] {
        assert_eq!(
            report(
                &[WORKSPACE, CACHE, HOME, TOOLS],
                &[WORKSPACE, TOOLS, CACHE, HOME]
            ),
            ["mounts: order changed"]
        );
        assert_eq!(
            report(&[WORKSPACE, CACHE, HOME], &[WORKSPACE, CACHE, HOME]),
            Vec::<String>::new()
        );
    }
}

#[test]
fn the_workspace_mount_pairs_with_itself() {
    let moved = "type=bind,source=/elsewhere,target=/workspace";
    assert_eq!(
        lines(&[WORKSPACE, CACHE], &[moved, CACHE]),
        ["workspaceMount: source /src -> /elsewhere"]
    );
    assert_eq!(
        legacy_lines(&[WORKSPACE, CACHE], &[moved, CACHE]),
        [
            "workspaceMount: changed; now bind /elsewhere -> /workspace \
             (its earlier value was not recorded)"
        ]
    );
    // A mount that takes the workspace target is still its own mount.
    let shadow = "type=volume,source=shadow,target=/workspace";
    assert_eq!(
        lines(&[WORKSPACE, CACHE], &[WORKSPACE, CACHE, shadow]),
        ["mounts: + volume shadow -> /workspace"]
    );
}

#[test]
fn undescribed_changes_fall_back_to_positions() {
    // Neither side can be paired by target: one removal, one addition.
    assert_eq!(
        legacy_lines(&[WORKSPACE, CACHE, HOME], &[WORKSPACE, HOME, PROBE]),
        [
            "mounts: + volume probe -> /workspaces/probe",
            "mounts: - earlier mounts[0] (not described in this container's record)",
        ]
    );
    let quoted = r#"type=bind,"source=/a,b",target=/quoted"#;
    assert_eq!(
        lines(&[WORKSPACE, CACHE], &[WORKSPACE, CACHE, quoted]),
        [
            "mounts: + mounts[1] (not described: its fields are quoted, repeated, unknown or supplied by a variable)"
        ]
    );
}

#[test]
fn printed_fields_cannot_emit_terminal_controls() {
    let hostile = Described {
        kind: Some("volume".into()),
        source: Some("name\u{202e}".into()),
        target: format!("/{}", "x".repeat(400)),
        options: vec!["ro\u{9b}".into()],
    };
    let line = hostile.to_string();
    assert!(!line.chars().any(|c| c.is_control() || c == '\u{202e}'));
    assert!(line.len() < 400, "{line}");
}

#[test]
fn option_values_show_only_in_the_forms_their_keys_define() {
    let shown = |options: &str| {
        Described::parse(&format!("type=bind,source=/src,target=/data,{options}"))
            .map(|mount| mount.to_string())
    };
    assert_eq!(
        shown("readonly=TRUE,bind-propagation=rslave,relabel=shared,consistency=cached").as_deref(),
        Some(
            "bind /src -> /data \
             (bind-propagation=rslave,consistency=cached,readonly=TRUE,relabel=shared)"
        )
    );
    assert_eq!(
        shown("tmpfs-mode=1777,tmpfs-size=64m,U=1").as_deref(),
        Some("bind /src -> /data (U=1,tmpfs-mode=1777,tmpfs-size=64m)")
    );
    // Podman ignores the consistency value and validates the others only
    // after this explanation, so free text under a known key stays private.
    for options in [
        "consistency=fixture-secret",
        "ro=fixture-secret",
        "bind-propagation=fixture-secret",
        "relabel=fixture-secret",
        "tmpfs-mode=fixture-secret",
        "tmpfs-mode=17778",
        "tmpfs-size=64mfixture-secret",
        "tmpfs-size=fixture-secret",
        "tmpfs-size=m",
        "subpath=fixture-secret",
        "idmap=fixture-secret",
        "readonly= true",
    ] {
        let key = options.split_once('=').map_or(options, |(key, _)| key);
        assert_eq!(
            shown(options),
            Some(format!("bind /src -> /data ({key}=<redacted>)")),
            "{options}"
        );
    }
    // An unquoted comma splits a value: what follows it is a field of its
    // own, with or without an equals sign, and is not a name Podman defines.
    assert_eq!(
        shown("consistency=cached,fixture-secret,fixture-name=fixture-secret,RO").as_deref(),
        Some("bind /src -> /data (<redacted>,RO,consistency=cached)")
    );
    assert_eq!(
        shown("Z,nosuid,volume-opt=o=fixture-secret").as_deref(),
        Some("bind /src -> /data (Z,nosuid,volume-opt=<redacted>)")
    );
    // Options of the other mount types keep their names as well.
    assert_eq!(
        shown("noswap,readwrite,mode=620,uid=5").as_deref(),
        Some("bind /src -> /data (mode=<redacted>,noswap,readwrite,uid=<redacted>)")
    );
    assert_eq!(
        shown("title=fixture-secret,digest=fixture-secret").as_deref(),
        Some("bind /src -> /data (digest=<redacted>,title=<redacted>)")
    );
    // Nor is a type that Podman does not have repeated.
    assert_eq!(
        Described::parse("type=fixture-secret,source=/src,target=/data"),
        None
    );
    // The digest still shows that such a value changed.
    assert_eq!(
        lines(
            &[
                WORKSPACE,
                "type=bind,source=/src,target=/data,consistency=first-secret"
            ],
            &[
                WORKSPACE,
                "type=bind,source=/src,target=/data,consistency=second-secret"
            ]
        ),
        ["mounts: /data: changed in spelling or in an option value sshpod does not print"]
    );
}

#[test]
fn targets_pair_as_podman_cleans_them() {
    // One container path in several spellings, the `dest` alias included.
    for spelling in ["/x/../cache", "/cache/", "//cache/.", "/../cache"] {
        assert_eq!(
            lines(
                &[WORKSPACE, CACHE],
                &[
                    WORKSPACE,
                    &format!("type=volume,source=other,dest={spelling}")
                ]
            ),
            [format!(
                "mounts: {spelling}: source cache -> other; target /cache -> {spelling}"
            )],
            "{spelling}"
        );
    }
    // Podman keeps a trailing space: that is another target, not an edit.
    assert_eq!(
        lines(
            &[WORKSPACE, CACHE],
            &[WORKSPACE, "type=volume,source=cache,target=/cache "]
        ),
        [
            "mounts: - volume cache -> /cache",
            "mounts: + volume cache -> \"/cache \"",
        ]
    );
}

#[test]
fn a_0_8_2_record_claims_no_more_than_positions() {
    // The earlier mount at the position may have had another target.
    assert_eq!(
        legacy_lines(&[WORKSPACE, CACHE], &[WORKSPACE, PROBE]),
        [
            "mounts: mounts[0] changed; now volume probe -> /workspaces/probe \
             (its earlier value was not recorded)"
        ]
    );
    // Each earlier mount that is gone has its own line.
    assert_eq!(
        legacy_lines(&[WORKSPACE, CACHE, HOME, PROBE], &[WORKSPACE]),
        [
            "mounts: - earlier mounts[0] (not described in this container's record)",
            "mounts: - earlier mounts[1] (not described in this container's record)",
            "mounts: - earlier mounts[2] (not described in this container's record)",
        ]
    );
}

#[test]
fn a_mount_whose_fields_come_from_a_variable_is_not_described() {
    // Expressions that stay inside a field's value keep the fields.
    for (template, resolved) in [
        (
            "type=bind,source=${localWorkspaceFolder}/data,target=/data",
            "type=bind,source=/src/data,target=/data",
        ),
        (
            "type=bind,source=${localEnv:FIXTURE:/a,b},target=/data",
            "type=bind,source=/elsewhere,target=/data",
        ),
        (
            "type=volume,source=${localEnv:A}-${localEnv:B},target=/data",
            "type=volume,source=x=y-z,target=/data",
        ),
        ("type=tmpfs,target=/scratch", "type=tmpfs,target=/scratch"),
    ] {
        assert!(keeps_fields(template, resolved), "{template}");
    }
    // A value that brings a separator, or stands where a name belongs,
    // could become a source or a target of its own.
    for (template, resolved) in [
        (
            "type=tmpfs,target=/data,tmpfs-mode=${localEnv:FIXTURE}",
            "type=tmpfs,target=/data,tmpfs-mode=1777,source=fixture-secret",
        ),
        (
            "type=tmpfs,target=/data,${localEnv:FIXTURE}",
            "type=tmpfs,target=/data,source=fixture-secret",
        ),
        (
            "type=tmpfs,target=/data,${localEnv:FIXTURE}=1",
            "type=tmpfs,target=/data,source=1",
        ),
        (
            "type=bind,source=${localEnv:FIXTURE:/a,b},target=/data",
            "type=bind,source=/a,b,target=/data",
        ),
        (
            "type=tmpfs,target=/data,tmpfs-mode=${localEnv:FIXTURE",
            "type=tmpfs,target=/data,tmpfs-mode=1777,source=fixture-secret",
        ),
        ("${localEnv:FIXTURE}", "type=bind,source=/s,target=/t"),
    ] {
        assert!(!keeps_fields(template, resolved), "{template}");
    }
}
