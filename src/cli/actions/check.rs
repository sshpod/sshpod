//! Render a read-only Dev Container compatibility report.

use std::io::{self, Write};

use anyhow::{Context, Result, ensure};

/// Inspect a Dev Container in the current checkout.
///
/// # Errors
///
/// Returns an error if the config is invalid, uses unsupported settings,
/// or the report cannot be written.
pub fn execute(config: Option<&str>) -> Result<()> {
    execute_with_provider(config, None)
}

/// Inspect the current checkout and optionally report provider readiness.
///
/// # Errors
///
/// Returns an error if the config is invalid, an unsupported property or a
/// provider problem is found, or the report cannot be written. Unmet or
/// unknown `hostRequirements` are advisory warnings and never an error.
pub fn execute_with_provider(config: Option<&str>, provider: Option<&str>) -> Result<()> {
    let report = crate::workspace::check_compatibility(&std::env::current_dir()?, config);
    let host_requirements = report
        .as_ref()
        .ok()
        .and_then(|report| report.host_requirements);
    let requirements = report.as_ref().map_or_else(
        |_| super::provider_doctor::Requirements::default(),
        |report| super::provider_doctor::Requirements {
            compose: report.needs_compose,
            features: report.needs_features,
            ..super::provider_doctor::Requirements::default()
        },
    );
    let compatibility = report.and_then(|mut report| {
        let settings = provider
            .map(|_| crate::config::Config::load())
            .transpose()?;
        let configured = provider
            .zip(settings.as_ref())
            .map(|(name, config)| {
                config
                    .provider_allow(name)
                    .with_context(|| format!("provider {name:?} does not exist"))
                    .map(|allow| (name, allow))
            })
            .transpose()?;
        report_subdir(
            &mut report,
            provider
                .zip(settings.as_ref())
                .and_then(|(name, config)| config.provider(name)),
        );
        report_compatibility(&report, configured)
    });
    let readiness = provider.map_or(Ok(()), |name| {
        super::provider_doctor::execute_for_requirements(
            name,
            false,
            requirements,
            host_requirements.as_ref(),
        )
    });
    compatibility.and(readiness)
}

/// An SSH target normally clones the current Git origin. A local target
/// can also clone a Git URL, so show the selector when it can be used.
fn report_subdir(
    report: &mut crate::workspace::Compatibility,
    provider: Option<&crate::provider::Provider>,
) {
    if !matches!(provider, Some(crate::provider::Provider::Ssh { .. })) {
        if provider.is_none()
            || report.needs_compose
            || report.subdir.as_ref().is_some_and(Result::is_err)
        {
            report.subdir = None;
        }
        return;
    }
    match &report.subdir {
        Some(Err(error)) => report.unsupported.push(format!(
            "this directory cannot be the --subdir of an SSH target: {error}"
        )),
        Some(Ok(_)) if report.needs_compose => report
            .unsupported
            .push("Compose in a cloned workspace subdirectory is not supported".into()),
        _ => {}
    }
}

fn report_compatibility(
    report: &crate::workspace::Compatibility,
    configured: Option<(&str, &crate::config::AllowList)>,
) -> Result<()> {
    write_compatibility(&mut io::stdout().lock(), report, configured)
}

fn write_compatibility(
    out: &mut impl Write,
    report: &crate::workspace::Compatibility,
    configured: Option<(&str, &crate::config::AllowList)>,
) -> Result<()> {
    writeln!(
        out,
        "Dev Container: {}",
        crate::diagnostics::bounded_quote(&report.config_path)
    )?;
    if let Some(Ok(subdir)) = &report.subdir {
        let hint = crate::provider::shell_quote(subdir.as_str());
        writeln!(
            out,
            "Workspace subdirectory: {} (a target cloned from this repository needs --subdir={hint})",
            crate::diagnostics::bounded_quote(subdir.as_str())
        )?;
    }
    for issue in &report.unsupported {
        writeln!(out, "Unsupported: {issue}")?;
    }
    if let Some(wait_for) = report.wait_for {
        writeln!(
            out,
            "Accepted: waitFor={}; sshpod waits through postStartCommand",
            wait_for.as_str()
        )?;
    }
    writeln!(
        out,
        "userEnvProbe: {} ({})",
        report.user_env_probe.mode.as_str(),
        report.user_env_probe.source.as_str()
    )?;
    if report.needs_compose {
        writeln!(out, "Image metadata is not applied to Compose workspaces.")?;
        if let Some(notice) = report.mapping_notice {
            writeln!(out, "{notice}")?;
        }
        writeln!(
            out,
            "Not covered: Compose service settings are not checked by the runtime approval policy"
        )?;
    } else {
        writeln!(
            out,
            "Image metadata: defaults read when the container is created"
        )?;
    }
    write_features(out, &report.features)?;
    for setting in &report.approval {
        if let Some((name, _)) = configured.filter(|(_, allow)| allow.contains(setting)) {
            writeln!(out, "Approved by provider {name:?}: {setting}")?;
        } else {
            writeln!(out, "Requires approval: {setting}")?;
        }
    }
    for mapping in &report.published_ports {
        writeln!(
            out,
            "Publishes on the provider's loopback: appPort {mapping}"
        )?;
    }
    for pending in &report.provider_checks {
        writeln!(out, "Needs provider: {pending}")?;
    }
    if report.reads_provider_variables {
        writeln!(
            out,
            "Note: ${{localEnv:NAME}} and ${{env:NAME}} read the selected provider's environment. On SSH that is the non-interactive remote command environment: login profiles are not sourced, and SendEnv/AcceptEnv decide which client variables arrive."
        )?;
    }
    write_raw_arguments(out, &report.raw_run_args)?;
    if let Some(warning) = report
        .host_requirements
        .as_ref()
        .and_then(crate::workspace::gpu_warning)
    {
        writeln!(out, "Warning: {warning}")?;
    }
    for diagnostic in &report.diagnostics {
        writeln!(
            out,
            "{}[{}] {}: {}",
            diagnostic.severity, diagnostic.code, diagnostic.path, diagnostic.message
        )?;
    }
    ensure!(
        report.unsupported.is_empty(),
        "unsupported Dev Container settings"
    );
    writeln!(out, "Static compatibility checks passed.")?;
    Ok(())
}

fn write_raw_arguments(out: &mut impl Write, arguments: &[(usize, String)]) -> Result<()> {
    for (index, argument) in arguments {
        write!(out, "Raw runtime option: runArgs[{index}] ")?;
        // Pending values are project text, not yet restricted by the value grammar.
        for ch in argument.chars() {
            if ch.is_control() {
                write!(out, "{}", ch.escape_default())?;
            } else {
                write!(out, "{ch}")?;
            }
        }
        writeln!(out)?;
    }
    if !arguments.is_empty() {
        writeln!(
            out,
            "Warning: raw runtime options require trusted configuration; effects are not fully observed."
        )?;
    }
    Ok(())
}

fn write_features(out: &mut impl Write, features: &crate::workspace::FeatureReport) -> Result<()> {
    for (feature, settings) in &features.requests {
        writeln!(
            out,
            "Feature {feature} requests runtime settings: {settings}"
        )?;
    }
    for feature in &features.unresolved {
        writeln!(out, "Feature {feature}: runtime metadata unresolved")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AllowSetting,
        devcontainer::{UserEnvProbe, WaitFor},
        workspace::{Compatibility, FeatureReport, ProbeSetting, ProbeSource},
    };

    const DEFAULT_PROBE: ProbeSetting = ProbeSetting {
        mode: UserEnvProbe::LoginInteractiveShell,
        source: ProbeSource::Default,
    };

    #[test]
    fn reports_supported_requirements_without_failing_on_missing_approval() -> Result<()> {
        let report = Compatibility {
            config_path: ".devcontainer.json".into(),
            unsupported: Vec::new(),
            provider_checks: Vec::new(),
            diagnostics: Vec::new(),
            needs_compose: false,
            mapping_notice: None,
            needs_features: false,
            approval: [AllowSetting::HostNetwork, AllowSetting::SelinuxLabelDisable].into(),
            features: FeatureReport::default(),
            raw_run_args: Vec::new(),
            wait_for: None,
            host_requirements: None,
            reads_provider_variables: false,
            user_env_probe: DEFAULT_PROBE,
            subdir: None,
            published_ports: Vec::new(),
        };
        let mut out = Vec::new();
        write_compatibility(&mut out, &report, None)?;
        assert_eq!(
            String::from_utf8(out)?,
            "Dev Container: \".devcontainer.json\"\nuserEnvProbe: loginInteractiveShell (default)\nImage metadata: defaults read when the container is created\nRequires approval: host-network\nRequires approval: selinux-label-disable\nStatic compatibility checks passed.\n"
        );
        let configured = [AllowSetting::HostNetwork].into();
        let mut out = Vec::new();
        write_compatibility(&mut out, &report, Some(("vm", &configured)))?;
        assert_eq!(
            String::from_utf8(out)?,
            "Dev Container: \".devcontainer.json\"\nuserEnvProbe: loginInteractiveShell (default)\nImage metadata: defaults read when the container is created\nApproved by provider \"vm\": host-network\nRequires approval: selinux-label-disable\nStatic compatibility checks passed.\n"
        );
        Ok(())
    }

    #[test]
    fn reports_the_subdirectory_an_ssh_target_needs() -> Result<()> {
        let mut report = Compatibility {
            config_path: ".devcontainer.json".into(),
            unsupported: Vec::new(),
            provider_checks: Vec::new(),
            diagnostics: Vec::new(),
            needs_compose: false,
            mapping_notice: None,
            needs_features: false,
            approval: crate::config::AllowList::new(),
            raw_run_args: Vec::new(),
            wait_for: None,
            host_requirements: None,
            reads_provider_variables: false,
            user_env_probe: DEFAULT_PROBE,
            subdir: None,
            published_ports: Vec::new(),
            features: FeatureReport::default(),
        };
        let ssh = crate::provider::Provider::Ssh {
            host: "fixture".into(),
            podman: "unused".into(),
            ssh_args: vec![],
        };
        let local = crate::provider::Provider::Local {
            podman: "unused".into(),
        };
        let nested = || crate::config::WorkspaceSubdir::from_argument("services/api/");
        let line = "Workspace subdirectory: \"services/api\" (a target cloned from this repository needs --subdir=services/api)\n";
        for (provider, expected) in [(None, false), (Some(&local), true), (Some(&ssh), true)] {
            report.subdir = Some(nested());
            report_subdir(&mut report, provider);
            let mut out = Vec::new();
            write_compatibility(&mut out, &report, None)?;
            let text = String::from_utf8(out)?;
            assert_eq!(
                text.matches("Workspace subdirectory").count(),
                usize::from(expected),
                "{text}"
            );
            if expected {
                assert!(
                    text.starts_with(&format!(
                        "Dev Container: \".devcontainer.json\"\n{line}userEnvProbe:"
                    )),
                    "{text}"
                );
            }
        }
        for (selector, hint) in [
            ("a b", "--subdir='a b'"),
            ("a'b", "--subdir='a'\"'\"'b'"),
            ("a;$(id)", "--subdir='a;$(id)'"),
            ("-lead", "--subdir=-lead"),
        ] {
            report.subdir = Some(crate::config::WorkspaceSubdir::from_argument(selector));
            let mut out = Vec::new();
            write_compatibility(&mut out, &report, None)?;
            assert!(String::from_utf8(out)?.contains(hint));
        }

        // Compose in a subdirectory is one unsupported line, on SSH only.
        report.needs_compose = true;
        report.subdir = Some(nested());
        report_subdir(&mut report, Some(&local));
        assert_eq!(report.unsupported, [] as [String; 0]);
        report.subdir = Some(nested());
        report_subdir(&mut report, Some(&ssh));
        let mut out = Vec::new();
        assert!(write_compatibility(&mut out, &report, None).is_err());
        let text = String::from_utf8(out)?;
        assert_eq!(text.matches("subdirectory").count(), 2, "{text}");
        assert!(
            text.contains(
                "Unsupported: Compose in a cloned workspace subdirectory is not supported\n"
            ),
            "{text}"
        );
        assert!(!text.contains("Static compatibility checks passed."));

        // A nested directory that no selector can name fails only for SSH.
        report.needs_compose = false;
        report.unsupported.clear();
        let invalid = || Some(Err(crate::config::InvalidSubdir::TooLong));
        report.subdir = invalid();
        report_subdir(&mut report, Some(&local));
        assert_eq!(report.unsupported, [] as [String; 0]);
        report.subdir = invalid();
        report_subdir(&mut report, Some(&ssh));
        let mut out = Vec::new();
        assert!(write_compatibility(&mut out, &report, None).is_err());
        let text = String::from_utf8(out)?;
        assert!(
            text.contains("Unsupported: this directory cannot be the --subdir of an SSH target: the workspace subdirectory is longer than 1024 bytes\n"),
            "{text}"
        );
        assert!(!text.contains("Workspace subdirectory:"), "{text}");
        Ok(())
    }

    #[test]
    fn reports_an_explicit_wait_for_as_accepted() -> Result<()> {
        let report = Compatibility {
            config_path: ".devcontainer.json".into(),
            unsupported: Vec::new(),
            provider_checks: Vec::new(),
            diagnostics: Vec::new(),
            needs_compose: false,
            mapping_notice: None,
            needs_features: false,
            approval: crate::config::AllowList::new(),
            features: FeatureReport::default(),
            raw_run_args: Vec::new(),
            wait_for: Some(WaitFor::Initialize),
            host_requirements: None,
            reads_provider_variables: false,
            user_env_probe: ProbeSetting {
                mode: UserEnvProbe::None,
                source: ProbeSource::Explicit,
            },
            subdir: None,
            published_ports: Vec::new(),
        };
        let mut out = Vec::new();
        write_compatibility(&mut out, &report, None)?;
        assert_eq!(
            String::from_utf8(out)?,
            "Dev Container: \".devcontainer.json\"\nAccepted: waitFor=initializeCommand; sshpod waits through postStartCommand\nuserEnvProbe: none (explicit)\nImage metadata: defaults read when the container is created\nStatic compatibility checks passed.\n"
        );
        Ok(())
    }
}
