use super::*;
use crate::config::parse_allow;

mod capabilities;
mod raw;
mod security_options;
mod wiring;

fn grants(entries: &[&str]) -> Result<AllowList> {
    Ok(parse_allow(
        &entries.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
    )?)
}

fn approval(
    configured: &[&str],
    temporary: &[&str],
    command: ApprovalCommand,
) -> Result<RuntimeApproval> {
    let mut config: Config = serde_saphyr::from_str(
        "providers:\n  selected: {type: local}\n  other: {type: ssh, host: other, allow: [host-network]}\n",
    )?;
    config
        .providers
        .get_mut("selected")
        .context("provider")?
        .allow = grants(configured)?;
    RuntimeApproval::for_provider(
        &config,
        &Store::new("/client/config.yaml".into()),
        "selected",
        &grants(temporary)?,
        command,
    )
}

#[test]
fn classifies_standard_and_every_typed_elevated_request() -> Result<()> {
    assert!(classify(&RuntimeRequest::from(&RuntimeOptions::default()))?.is_empty());
    for setting in [
        "host-network",
        "raw-run-args",
        "selinux-label-disable",
        "seccomp-unconfined",
        "apparmor-unconfined",
        "cap-add:NET_RAW",
    ] {
        let expected = grants(&[setting])?;
        let request = RuntimeRequest {
            settings: expected.clone(),
            ..RuntimeRequest::default()
        };
        assert_eq!(classify(&request)?, expected);
        assert!(
            approval(&[], &[], ApprovalCommand::Create)?
                .check(&request)
                .is_err()
        );
        assert_eq!(
            approval(&[setting], &[], ApprovalCommand::Create)?.check(&request)?,
            expected
        );
    }
    Ok(())
}

#[test]
fn approval_unions_selected_provider_and_temporary_exact_grants() -> Result<()> {
    let request = RuntimeRequest {
        settings: grants(&["host-network", "cap-add:NET_RAW"])?,
        ..RuntimeRequest::default()
    };
    let complete = approval(
        &["host-network"],
        &["cap-add:CAP_net_raw", "seccomp-unconfined"],
        ApprovalCommand::Create,
    )?;
    assert_eq!(complete.check(&request)?, request.settings);
    // Another provider's host-network grant cannot authorize this provider.
    let empty = approval(&[], &[], ApprovalCommand::Create)?;
    let ApprovalError::Missing { settings, .. } =
        empty.check(&request).err().context("missing error")?
    else {
        anyhow::bail!("expected missing grants");
    };
    assert_eq!(settings, request.settings);
    let partial = approval(
        &["host-network"],
        &["cap-add:NET_ADMIN"],
        ApprovalCommand::Create,
    )?;
    let error = partial.check(&request).err().context("missing subset")?;
    assert_eq!(
        error.to_string(),
        "elevated runtime settings are not approved for provider \"selected\":\n  cap-add:NET_RAW: use --allow cap-add:NET_RAW --provider selected, or add \"cap-add:NET_RAW\" to providers.selected.allow in /client/config.yaml."
    );
    assert!(complete.check(&RuntimeRequest::default())?.is_empty());
    Ok(())
}

#[test]
fn missing_reports_are_complete_ordered_and_command_specific() -> Result<()> {
    let request = RuntimeRequest {
        settings: grants(&["host-network", "cap-add:NET_RAW", "selinux-label-disable"])?,
        ..RuntimeRequest::default()
    };
    let error = approval(&[], &[], ApprovalCommand::Attach)?
        .check(&request)
        .err()
        .context("missing error")?;
    let text = error.to_string();
    assert_eq!(text.lines().count(), 4);
    for setting in &request.settings {
        assert!(
            text.contains(&format!(
                "{setting}: rerun with sshpod up ... --allow {setting} --provider selected,"
            )),
            "{text}"
        );
    }
    let names: Vec<_> = text
        .lines()
        .skip(1)
        .filter_map(|line| line.split(": rerun").next())
        .collect();
    assert_eq!(
        names,
        [
            "  cap-add:NET_RAW",
            "  host-network",
            "  selinux-label-disable"
        ]
    );
    Ok(())
}

#[test]
fn forbidden_requests_precede_missing_or_even_constructed_grants() -> Result<()> {
    let mut policy = approval(&[], &[], ApprovalCommand::Create)?;
    let request = RuntimeRequest {
        settings: grants(&["cap-add:NET_RAW", "host-network"])?,
        privileged: true,
    };
    for granted in [false, true] {
        if granted {
            policy.grants.clone_from(&request.settings);
        }
        let error = policy.check(&request).err().context("forbidden error")?;
        assert_eq!(
            error.to_string(),
            "runtime setting \"privileged\" is always rejected; approval cannot enable it."
        );
    }
    Ok(())
}
