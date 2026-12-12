use super::*;

#[test]
fn canonical_grants_deduplicate_and_match_exact_capabilities() -> anyhow::Result<()> {
    let grants = parse_allow(&[
        "cap-add:net_raw".into(),
        "cap-add:CAP_NET_RAW".into(),
        "host-network".into(),
        "host-network".into(),
    ])?;
    assert_eq!(grants.len(), 2);
    assert!(grants.contains(&"cap-add:NET_RAW".parse()?));
    assert!(!grants.contains(&"cap-add:NET_ADMIN".parse()?));
    assert_eq!(
        grants.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["cap-add:NET_RAW", "host-network"]
    );
    for entry in [
        "host-network",
        "raw-run-args",
        "selinux-label-disable",
        "seccomp-unconfined",
        "apparmor-unconfined",
        "cap-add:CHECKPOINT_RESTORE",
        "cap-add:BPF",
        "cap-add:PERFMON",
    ] {
        assert_eq!(entry.parse::<AllowSetting>()?.to_string(), entry);
    }
    Ok(())
}

#[test]
fn malformed_grants_never_authorize() {
    for entry in [
        "",
        "HOST-NETWORK",
        " host-network",
        "host-network ",
        "host-network\n",
        "*",
        "host-network,seccomp-unconfined",
        "cap-add:",
        "cap-add:*",
        "cap-add:NET_RAW,NET_ADMIN",
        "cap-add:unknown",
        "cap-add:CAP_CAP_NET_RAW",
        "cap-add:ＮＥＴ_RAW",
        "cap-add:NET_RAW;id",
        "cap-add:$(id)",
        "cap-add:NET_RAW\n",
        "cap-add:CAP_ NET_RAW",
        "privileged=true",
    ] {
        assert!(
            matches!(
                entry.parse::<AllowSetting>(),
                Err(AllowEntryError::Unknown(_))
            ),
            "{entry:?}"
        );
    }
}

#[test]
fn forbidden_grants_report_canonical_setting() {
    for (entry, canonical) in [
        ("privileged", "privileged"),
        ("cap-add:ALL", "cap-add:ALL"),
        ("cap-add:cap_all", "cap-add:ALL"),
        ("cap-add:sys_admin", "cap-add:SYS_ADMIN"),
        ("cap-add:CaP_sYs_AdMiN", "cap-add:SYS_ADMIN"),
        ("cap-add:21", "cap-add:SYS_ADMIN"),
        ("cap-add:CAP_21", "cap-add:SYS_ADMIN"),
        ("cap-add:NET_RAW,21", "cap-add:SYS_ADMIN"),
        ("cap-add: NET_RAW,ALL", "cap-add:ALL"),
        ("cap-add:NET_RAW,SYS_ADMIN", "cap-add:SYS_ADMIN"),
    ] {
        assert_eq!(
            entry.parse::<AllowSetting>(),
            Err(AllowEntryError::Forbidden(canonical))
        );
        assert_eq!(
            AllowEntryError::Forbidden(canonical).to_string(),
            format!("runtime setting {canonical:?} is always rejected; approval cannot enable it.")
        );
    }
}

#[test]
fn unknown_entry_diagnostics_are_bounded_escaped_and_redacted() -> anyhow::Result<()> {
    use anyhow::Context;
    for length in [64, 65, 8192] {
        let text = "x".repeat(length);
        let error = text
            .parse::<AllowSetting>()
            .err()
            .context("expected rejection")?;
        let AllowEntryError::Unknown(entry) = &error else {
            anyhow::bail!("wrong error")
        };
        assert!(entry.len() <= 67);
        assert_eq!(entry.ends_with("..."), length > 64);
    }
    for text in [
        "unknown\n\r\t\u{1b}\"",
        "${localEnv:TOKEN:SENTINEL_DEFAULT}",
        "${env:TOKEN:SENTINEL_DEFAULT",
        "${containerEnv:TOKEN:SENTINEL_DEFAULT}",
    ] {
        let error = text
            .parse::<AllowSetting>()
            .err()
            .context("expected rejection")?;
        let diagnostic = error.to_string();
        assert!(!diagnostic.chars().any(char::is_control), "{diagnostic}");
        assert!(!diagnostic.contains("SENTINEL_DEFAULT"));
        assert!(matches!(error, AllowEntryError::Unknown(_)));
    }
    Ok(())
}
