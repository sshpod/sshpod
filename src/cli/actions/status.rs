//! Show runtime state and recovery guidance for one selected workspace target.

use crate::{
    cli::commands::OPTION_STYLE,
    config::{Hook, Store},
    workspace::{self, ObservedState, SetupState, Status},
};
use anyhow::Result;
use clap::builder::styling::AnsiColor;
use std::io::{self, Write};

use super::table::{self, Cell, Presentation};

/// Show the selected workspace target and observed runtime state.
///
/// # Errors
///
/// Returns an error when the provider, workspace, or output is unavailable.
pub fn execute(workspace: &str, provider: Option<&str>) -> Result<()> {
    execute_with_secrets(workspace, provider, false)
}

/// Include session file metadata when explicitly requested.
///
/// # Errors
/// Returns an error when inspection or writing the result fails.
pub fn execute_with_secrets(workspace: &str, provider: Option<&str>, secrets: bool) -> Result<()> {
    let status = workspace::status(&Store::discover()?, workspace, provider, secrets)?;
    print_status(workspace, &status, secrets, false)
}

/// Include a companion health snapshot in the requested status format.
///
/// # Errors
///
/// Returns an error when inspection, a running container's health collection,
/// or writing the selected output fails.
pub fn execute_with_health(
    workspace: &str,
    provider: Option<&str>,
    secrets: bool,
    json: bool,
) -> Result<()> {
    let status = workspace::status_with_health(&Store::discover()?, workspace, provider, secrets)?;
    if json {
        return super::json::write_value(&super::json::workspace_status(
            workspace, status, secrets, true,
        )?);
    }
    print_status(workspace, &status, secrets, true)
}

/// Shown for a managed checkout that was cloned without `--ref`.
const NO_RECORDED_REF: &str =
    "none recorded (sshpod pull --ref BRANCH records the checked-out branch)";

fn print_status(workspace: &str, status: &Status, secrets: bool, health: bool) -> Result<()> {
    let mut additional = status
        .secret_mappings
        .iter()
        .map(|entry| {
            (
                "Secret mapping",
                format!("{} -> {}", entry.client.display(), entry.to),
            )
        })
        .collect::<Vec<_>>();
    if secrets {
        additional.extend(secret_rows(status));
    }
    if health {
        additional.extend(status.workspace_health.as_ref().map_or_else(
            || vec![("Workspace health", "unavailable".into())],
            crate::companion::telemetry::HealthSnapshot::rows,
        ));
    }
    render(workspace, status, &additional)
}

fn render(workspace: &str, status: &Status, additional: &[(&'static str, String)]) -> Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let setup = setup_hint(workspace, status);
    let source = super::list::display_source(&status.source);
    let security = match &status.security_options {
        None => "unavailable".to_owned(),
        Some(options) if options.is_empty() => "none".to_owned(),
        Some(options) => options.join(", "),
    };
    let capabilities = match &status.observed_capability_additions {
        None => "unavailable".to_owned(),
        Some(capabilities) if capabilities.is_empty() => "none".to_owned(),
        Some(capabilities) => capabilities.join(", "),
    };
    let raw_run_args = match &status.recorded_raw_run_args {
        None => "unavailable".to_owned(),
        Some(options) if options.is_empty() => "none (recorded at creation)".to_owned(),
        Some(options) => format!(
            "{} (recorded at creation; effects not fully observed)",
            options.join(", ")
        ),
    };
    let list = |values: Option<Vec<String>>| match values {
        None => "unavailable".to_owned(),
        Some(values) if values.is_empty() => "none".to_owned(),
        Some(values) => values.join(", "),
    };
    let requested = list(status.ports.requested.clone());
    let published = list(
        status
            .ports
            .published
            .as_ref()
            .map(|bindings| bindings.iter().map(ToString::to_string).collect()),
    );
    let mapping = &status.identity.mapping;
    let recorded = mapping
        .recorded
        .as_ref()
        .map(crate::identity::Mapping::description);
    let started = status.started_at.map(|time| time.to_string());
    let uptime = status.uptime_seconds.map(format_uptime);
    let health = (status.observed == ObservedState::Running).then_some(
        status
            .health
            .as_deref()
            .unwrap_or("no health status reported"),
    );
    let rows = status_rows(workspace, status, &source)
        .chain([
            ("User mapping", recorded.as_deref().unwrap_or("unavailable")),
            (
                "Observed user namespace",
                mapping.observed.as_deref().unwrap_or("unavailable"),
            ),
        ])
        .chain((mapping.mismatch == Some(true)).then_some((
            "User mapping mismatch",
            "observed namespace differs from creation record",
        )))
        .chain(std::iter::once((
            "Recorded raw run args",
            raw_run_args.as_str(),
        )))
        .chain(std::iter::once((
            "Agent mount",
            match status.agent_mount {
                Some(true) => "present",
                Some(false) => "absent",
                None => "unavailable",
            },
        )))
        .chain(std::iter::once(("Security options", security.as_str())))
        .chain(std::iter::once((
            "Network mode",
            status.network_mode.unwrap_or("unavailable"),
        )))
        .chain(std::iter::once((
            "Observed capability additions",
            capabilities.as_str(),
        )))
        .chain([
            ("Requested ports", requested.as_str()),
            ("Published ports", published.as_str()),
        ])
        .chain(started.as_deref().map(|value| ("Started at", value)))
        .chain(uptime.as_deref().map(|value| ("Uptime", value)))
        .chain(health.map(|value| ("Health", value)))
        .chain(setup.as_deref().map(|value| ("Setup", value)));
    let rows = rows.chain(
        additional
            .iter()
            .map(|(label, value)| (*label, value.as_str())),
    );
    write_rows(&mut out, rows, Presentation::for_stdout(&stdout))?;
    Ok(())
}

fn secret_rows(status: &Status) -> Vec<(&'static str, String)> {
    let Some(inventory) = &status.secrets else {
        return vec![("Secrets", "unavailable".into())];
    };
    let mut rows = Vec::new();
    if inventory.skipped {
        rows.push(("Warning", super::secret::SKIPPED.into()));
    }
    if inventory.incomplete {
        rows.push((
            "Warning",
            "secret inspection incomplete, cannot access every tmpfs as the session user".into(),
        ));
    }
    if inventory.observations.is_empty() {
        let label = if inventory.incomplete {
            "unavailable"
        } else {
            "none"
        };
        rows.push(("Secrets", label.into()));
    }
    for set in &inventory.observations {
        rows.extend([
            ("Secrets", set.path.clone()),
            ("Current", if set.current { "yes" } else { "no" }.into()),
            ("Entries", set.entries.join(", ")),
            ("Published at", set.published_at.to_string()),
            ("Age", format_uptime(set.age_seconds)),
        ]);
    }
    rows
}

fn write_rows<'a>(
    out: &mut impl Write,
    rows: impl Iterator<Item = (&'static str, &'a str)>,
    presentation: Option<Presentation>,
) -> io::Result<()> {
    let rows = rows.map(|(field, value)| {
        let mut text = String::with_capacity(value.len());
        for ch in value.chars() {
            if ch.is_ascii_graphic() {
                text.push(ch);
            } else {
                text.extend(ch.escape_debug());
            }
        }
        (field, text)
    });
    if let Some(presentation) = presentation {
        let cells: Vec<_> = rows.map(|(field, value)| table_row(field, value)).collect();
        table::write(out, ["Field", "Value"], &cells, presentation)?;
    } else {
        for (field, value) in rows {
            writeln!(out, "{field}: {value}")?;
        }
    }
    Ok(())
}

fn format_uptime(seconds: i64) -> String {
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m {}s", seconds % 60)
    }
}

/// Include the selected provider so recovery works for workspaces with multiple targets.
fn setup_hint(workspace: &str, status: &Status) -> Option<String> {
    let command = status.setup.recovery(workspace, &status.provider)?;
    Some(match status.setup {
        SetupState::Complete | SetupState::PendingHooks => {
            format!("incomplete (run {command} to resume)")
        }
        SetupState::InterruptedRebuild => format!("interrupted (run {command} to recover)"),
        SetupState::PendingPurge => {
            format!("checkout purge pending (run {command} to finish it)")
        }
    })
}

fn table_row(field: &'static str, value: String) -> [Cell<'static>; 2] {
    let running = value == "running";
    let cell = Cell::new(value);
    let cell = match field {
        "State" if running => cell.styled(OPTION_STYLE),
        "State" => cell.styled(AnsiColor::Red.on_default()),
        "Setup" | "Pending hook" => cell.keep_end().styled(AnsiColor::Yellow.on_default()),
        "Source" | "Subdirectory" | "Dev Container" | "Secret mapping" | "Secrets" => {
            cell.keep_end()
        }
        _ => cell,
    };
    [Cell::new(field), cell]
}

fn status_rows<'a>(
    workspace: &'a str,
    status: &'a Status,
    source: &'a str,
) -> impl Iterator<Item = (&'static str, &'a str)> {
    [
        ("Workspace", workspace),
        ("Provider", status.provider.as_str()),
        ("Container", status.container.as_str()),
        ("State", status.state.as_str()),
        ("Source", source),
        (
            "Remote user",
            status
                .identity
                .user
                .as_deref()
                .unwrap_or(if status.identity.source.is_some() {
                    "container default"
                } else {
                    "unavailable"
                }),
        ),
        (
            "Remote user source",
            status.identity.source.unwrap_or("unavailable"),
        ),
        (
            "Image metadata",
            match status.identity.metadata {
                Some("legacy") => "legacy (rebuild to record image metadata)",
                Some(value) => value,
                None => "unavailable",
            },
        ),
    ]
    .into_iter()
    .chain(
        status
            .subdir_error
            .as_deref()
            .map(|error| ("Subdirectory verification", error)),
    )
    .chain(
        status
            .git_checkout_ref
            .as_deref()
            .or(status.git_ref.as_deref())
            // A clone made without --ref follows whatever branch is checked
            // out. Say so: the ref warnings below never apply to it.
            .or(status.git_branch.as_deref().map(|_| NO_RECORDED_REF))
            .map(|value| ("Git ref", value)),
    )
    .chain(
        status
            .git_ref
            .as_deref()
            .filter(|_| {
                status.git_checkout_ref.is_some() && status.git_checkout_ref != status.git_ref
            })
            .map(|value| ("Saved Git ref", value)),
    )
    .chain(
        status
            .git_branch
            .as_deref()
            .map(|value| ("Git branch", value)),
    )
    .chain(status.git_remote_ref.map(|value| ("Origin ref", value)))
    .chain(
        status
            .git_warnings
            .iter()
            .map(|value| ("Git warning", *value)),
    )
    .chain(
        status
            .subdir
            .as_deref()
            .map(|value| ("Subdirectory", value)),
    )
    .chain(
        status
            .pending_hook
            .map(|hook| ("Pending hook", Hook::name(hook))),
    )
    .chain(
        status
            .devcontainer
            .as_deref()
            .map(|path| ("Dev Container", path)),
    )
}

#[cfg(test)]
mod tests {
    use super::{AnsiColor, OPTION_STYLE, Presentation, table, table_row, write_rows};

    #[test]
    fn text_health_rows_escape_untrusted_issue_controls() -> anyhow::Result<()> {
        let snapshot = include_str!("../../../tests/fixtures/companion/health-snapshot.json")
            .replace("fixture issue", r"message\u001b[31m\ninjected");
        let snapshot = crate::companion::telemetry::HealthSnapshot::parse(snapshot.as_bytes())?;
        let mut out = Vec::new();
        let rows = snapshot.rows();
        write_rows(
            &mut out,
            rows.iter().map(|(label, value)| (*label, value.as_str())),
            None,
        )?;
        let out = String::from_utf8(out)?;
        assert!(
            out.contains(r"Health issue: cgroup (message\u{1b}[31m\ninjected)"),
            "{out:?}"
        );
        assert!(!out.contains('\u{1b}'));
        Ok(())
    }

    #[test]
    fn narrow_tables_keep_the_start_of_status_lists_and_the_end_of_paths() -> anyhow::Result<()> {
        let raw = "--shm-size, --pids-limit, --ulimit, --hostname (recorded at creation; effects not fully observed)";
        let source = "/a/very/long/path/to/a/workspace/on/the/provider/that/ends/in/the/checkout";
        let mut out = Vec::new();
        write_rows(
            &mut out,
            [
                ("Recorded raw run args", raw),
                ("Observed capability additions", "NET_RAW"),
                ("Source", source),
            ]
            .into_iter(),
            Some(Presentation {
                columns: 80,
                color: false,
            }),
        )?;
        let output = String::from_utf8(out)?;
        let mut rows = output
            .lines()
            .skip(2)
            .filter_map(|row| row.split_once(" | "));
        let (_, raw_value) = rows
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing raw run args"))?;
        assert!(raw_value.starts_with("--shm-size, --pids-limit, --ulimit, --hostname"));
        assert!(raw_value.ends_with('…'));
        assert_eq!(rows.next().map(|(_, value)| value), Some("NET_RAW"));
        let (_, path) = rows
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing source"))?;
        assert!(
            path.starts_with('…') && path.ends_with("/the/checkout"),
            "{path}"
        );
        Ok(())
    }

    #[test]
    fn remote_user_stays_on_one_row_in_both_presentations() -> anyhow::Result<()> {
        for presentation in [
            None,
            Some(Presentation {
                columns: 100,
                color: false,
            }),
        ] {
            let mut out = Vec::new();
            write_rows(
                &mut out,
                std::iter::once(("Remote user", "dev\n\r\x1b\u{202e}\u{200b}end")),
                presentation,
            )?;
            let output = String::from_utf8(out)?;
            let expected = r"dev\n\r\u{1b}\u{202e}\u{200b}end";
            if presentation.is_some() {
                assert_eq!(output.lines().count(), 3); // heading, separator, data
                assert_eq!(
                    output.lines().last(),
                    Some(format!("Remote user | {expected}").as_str())
                );
            } else {
                assert_eq!(output, format!("Remote user: {expected}\n"));
            }
        }
        Ok(())
    }

    #[test]
    fn colors_runtime_state_and_pending_setup_in_the_table() -> anyhow::Result<()> {
        for (field, value, style) in [
            ("State", "running", OPTION_STYLE),
            ("State", "exited", AnsiColor::Red.on_default()),
            ("State", "missing", AnsiColor::Red.on_default()),
            (
                "Setup",
                "incomplete (run sshpod up to resume)",
                AnsiColor::Yellow.on_default(),
            ),
        ] {
            let rows = [table_row(field, value.into())];
            for color in [true, false] {
                let mut output = Vec::new();
                table::write(
                    &mut output,
                    ["Field", "Value"],
                    &rows,
                    Presentation { columns: 80, color },
                )?;
                let output = String::from_utf8(output)?;
                if color {
                    assert!(output.contains(&format!("| {style}{value}{style:#}")));
                } else {
                    assert!(output.contains(&format!("| {value}")));
                    assert!(!output.contains('\x1b'));
                }
            }
        }
        Ok(())
    }
}
