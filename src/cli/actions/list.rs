//! Render the configured workspace targets and their observed states.

use std::{
    borrow::Cow,
    io::{self, Write},
};

use anyhow::{Context, Result};
use clap::builder::styling::{AnsiColor, Style};

use crate::{
    cli::commands::OPTION_STYLE,
    config::Store,
    workspace::{self, ObservedState, TargetStatus, WorkspaceStatus},
};

use super::table::{self, Cell, Presentation};

const HEADERS: [&str; 4] = ["WORKSPACE", "PROVIDER", "STATE", "SOURCE"];

/// Print configured workspaces and their state on each provider.
///
/// # Errors
///
/// Returns an error when configuration cannot be read or output cannot be written.
pub fn execute() -> Result<()> {
    let store = Store::discover()?;
    let workspaces = workspace::list(&store)?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if let Some(presentation) = Presentation::for_stdout(&stdout) {
        write_table(&mut out, &workspaces, presentation)
    } else {
        write_tsv(&mut out, &workspaces)
    }
    .and_then(|()| out.flush())
    .context("failed to write workspace list")
}

fn write_tsv(out: &mut impl Write, workspaces: &[WorkspaceStatus]) -> io::Result<()> {
    writeln!(out, "WORKSPACE\tPROVIDERS\tSTATUS")?;
    for workspace in workspaces {
        let providers = workspace
            .targets
            .iter()
            .map(|target| target.provider.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let states = workspace
            .targets
            .iter()
            .map(|target| format!("{}:{}", state_label(target.state), target.provider))
            .collect::<Vec<_>>()
            .join(",");
        writeln!(out, "{}\t{providers}\t{states}", workspace.workspace)?;
    }
    Ok(())
}

pub(super) const fn state_label(state: ObservedState) -> &'static str {
    match state {
        ObservedState::Running => "running",
        ObservedState::Stopped => "stopped",
        ObservedState::Missing => "not-created",
        ObservedState::Unreachable => "unreachable",
        ObservedState::Error => "error",
    }
}

fn table_state(target: &TargetStatus) -> (&'static str, Style) {
    match target.state {
        ObservedState::Running if target.setup_pending => {
            ("setup pending", AnsiColor::Yellow.on_default())
        }
        ObservedState::Running => ("running", OPTION_STYLE),
        ObservedState::Stopped => ("stopped", AnsiColor::Yellow.on_default()),
        ObservedState::Missing => ("not-created", Style::new()),
        ObservedState::Unreachable | ObservedState::Error => {
            (state_label(target.state), AnsiColor::Red.on_default())
        }
    }
}

fn write_table(
    out: &mut impl Write,
    workspaces: &[WorkspaceStatus],
    presentation: Presentation,
) -> io::Result<()> {
    if workspaces.is_empty() {
        return writeln!(
            out,
            "No workspaces yet. Run sshpod up <workspace> from a project checkout."
        );
    }

    let rows: Vec<_> = workspaces
        .iter()
        .flat_map(|workspace| {
            workspace.targets.iter().map(|target| {
                let (state, style) = table_state(target);
                [
                    Cell::new(workspace.workspace.as_str()),
                    Cell::new(target.provider.as_str()),
                    Cell::new(state).styled(style),
                    Cell::new(display_source(&target.source)).keep_end(),
                ]
            })
        })
        .collect();
    table::write(out, HEADERS, &rows, presentation)
}

pub(super) fn display_source(source: &str) -> Cow<'_, str> {
    // Transport URLs may carry credentials. Keep these parts out of the table.
    let trimmed = source.trim_start();
    match trimmed.split_once("://") {
        Some((scheme, rest))
            if scheme
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && scheme
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'.' | b'-')) =>
        {
            let address = rest.split(['?', '#']).next().unwrap_or_default();
            let (authority, path) = address
                .split_once('/')
                .map_or((address, None), |(authority, path)| (authority, Some(path)));
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            // An unescaped delimiter in a password can make part of the
            // user info look like a host and port.
            let suffix = rest.strip_prefix(authority).unwrap_or_default();
            if host.contains(':') && suffix.contains('@') {
                Cow::Owned(format!("{scheme}://…"))
            } else if host == authority && rest == address {
                Cow::Borrowed(trimmed)
            } else if let Some(path) = path {
                Cow::Owned(format!("{scheme}://{host}/{path}"))
            } else {
                Cow::Owned(format!("{scheme}://{host}"))
            }
        }
        _ => Cow::Borrowed(source),
    }
}

#[cfg(test)]
mod tests {
    use super::{Presentation, display_source, write_table, write_tsv};
    use crate::{
        cli::commands::OPTION_STYLE,
        workspace::{ObservedState, TargetStatus, WorkspaceStatus},
    };
    use clap::builder::styling::Effects;
    use unicode_width::UnicodeWidthStr;

    fn workspaces() -> [WorkspaceStatus; 1] {
        [WorkspaceStatus {
            workspace: "test-project".to_owned(),
            targets: vec![
                TargetStatus {
                    provider: "local".to_owned(),
                    state: ObservedState::Running,
                    source: "/home/example/projects/工具".to_owned(),
                    setup_pending: true,
                },
                TargetStatus {
                    provider: "remote".to_owned(),
                    state: ObservedState::Missing,
                    source: "git@github.com:example/test.git".to_owned(),
                    setup_pending: false,
                },
            ],
        }]
    }

    #[test]
    fn shows_separate_targets_and_fits_a_narrow_terminal() -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_table(
            &mut out,
            &workspaces(),
            Presentation {
                columns: 55,
                color: false,
            },
        )?;
        let table = String::from_utf8(out)?;
        assert!(table.lines().all(|line| line.width() <= 55), "{table}");
        assert!(!table.contains('\x1b'));
        assert!(table.contains("local"));
        assert!(table.contains("setup pending"));
        assert!(table.contains("not-created"));
        assert!(table.contains('…'));
        assert!(table.lines().any(|line| line.ends_with("test.git")));
        assert_eq!(table.matches("test-project").count(), 2);
        Ok(())
    }

    #[test]
    fn preserves_tab_separated_output_when_redirected() -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_tsv(&mut out, &workspaces())?;
        assert_eq!(
            String::from_utf8(out)?,
            "WORKSPACE\tPROVIDERS\tSTATUS\ntest-project\tlocal,remote\trunning:local,not-created:remote\n"
        );
        Ok(())
    }

    #[test]
    fn shows_a_green_header_when_color_is_enabled() -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_table(
            &mut out,
            &workspaces(),
            Presentation {
                columns: 80,
                color: true,
            },
        )?;
        let table = String::from_utf8(out)?;
        let header = OPTION_STYLE | Effects::BOLD;
        assert!(table.starts_with(&format!("{header}WORKSPACE")));
        assert!(!table.contains('\t'));
        Ok(())
    }

    #[test]
    fn keeps_repository_names_and_removes_credentials() {
        assert_eq!(
            display_source("https://user:example@example.invalid/team/repo.git?token=example#ref"),
            "https://example.invalid/team/repo.git"
        );
        assert_eq!(
            display_source("ssh://user:example@example.invalid/team/repo.git?token=example"),
            "ssh://example.invalid/team/repo.git"
        );
        assert_eq!(
            display_source("  git+https://user:example@example.invalid/?token=example"),
            "git+https://example.invalid/"
        );
        for malformed in [
            "https://user:exa?mple@example.invalid/repo",
            "https://user:exa/mple@example.invalid/repo",
            "https://user:123#mple@example.invalid/repo",
        ] {
            assert_eq!(display_source(malformed), "https://…");
        }
        assert_eq!(
            display_source("https://example.invalid/team/a@b.git"),
            "https://example.invalid/team/a@b.git"
        );
        assert_eq!(
            display_source("git@github.com:example/test.git"),
            "git@github.com:example/test.git"
        );
    }
}
