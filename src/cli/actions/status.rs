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
    let status = workspace::status(&Store::discover()?, workspace, provider)?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let setup = setup_hint(workspace, &status);
    let source = super::list::display_source(&status.source);
    let started = status.started_at.map(|time| time.to_string());
    let uptime = status.uptime_seconds.map(format_uptime);
    let health = (status.observed == ObservedState::Running).then_some(
        status
            .health
            .as_deref()
            .unwrap_or("no health status reported"),
    );
    let rows = status_rows(workspace, &status, &source)
        .chain(started.as_deref().map(|value| ("Started at", value)))
        .chain(uptime.as_deref().map(|value| ("Uptime", value)))
        .chain(health.map(|value| ("Health", value)))
        .chain(setup.as_deref().map(|value| ("Setup", value)));
    if let Some(presentation) = Presentation::for_stdout(&stdout) {
        let cells: Vec<_> = rows.map(|(field, value)| table_row(field, value)).collect();
        table::write(&mut out, ["Field", "Value"], &cells, presentation)?;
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
    let provider = &status.provider;
    match status.setup {
        SetupState::Complete => None,
        SetupState::PendingHooks => Some(format!(
            "incomplete (run sshpod up {workspace} --provider {provider} to resume)"
        )),
        SetupState::InterruptedRebuild => Some(format!(
            "interrupted (run sshpod rebuild {workspace} --provider {provider} to recover)"
        )),
    }
}

fn table_row<'a>(field: &'a str, value: &'a str) -> [Cell<'a>; 2] {
    let cell = Cell::new(value);
    let cell = match (field, value) {
        ("State", "running") => cell.styled(OPTION_STYLE),
        ("State", _) => cell.styled(AnsiColor::Red.on_default()),
        ("Setup" | "Pending hook", _) => cell.keep_end().styled(AnsiColor::Yellow.on_default()),
        _ => cell.keep_end(),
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
    ]
    .into_iter()
    .chain(status.git_ref.as_deref().map(|value| ("Git ref", value)))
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
    use super::{AnsiColor, OPTION_STYLE, Presentation, table, table_row};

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
            let rows = [table_row(field, value)];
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
