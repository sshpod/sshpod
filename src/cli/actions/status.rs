use crate::{
    cli::commands::OPTION_STYLE,
    config::Store,
    workspace::{self, Status},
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
    let rows = status_rows(workspace, &status);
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

fn table_row<'a>(field: &'a str, value: &'a str) -> [Cell<'a>; 2] {
    let cell = Cell::new(value);
    let cell = match (field, value) {
        ("State", "running") => cell.styled(OPTION_STYLE),
        ("State", _) => cell.styled(AnsiColor::Red.on_default()),
        ("Setup", _) => cell.keep_end().styled(AnsiColor::Yellow.on_default()),
        _ => cell.keep_end(),
    };
    [Cell::new(field), cell]
}

fn status_rows<'a>(
    workspace: &'a str,
    status: &'a Status,
) -> impl Iterator<Item = (&'static str, &'a str)> {
    [
        ("Workspace", workspace),
        ("Provider", status.provider.as_str()),
        ("Container", status.container.as_str()),
        ("State", status.state.as_str()),
        ("Source", status.source.as_str()),
    ]
    .into_iter()
    .chain(
        status
            .devcontainer
            .as_deref()
            .map(|path| ("Dev Container", path)),
    )
    .chain(
        status
            .setup_pending
            .then_some(("Setup", "incomplete (run sshpod up to resume)")),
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
