use std::{
    borrow::Cow,
    io::{self, IsTerminal, Stdout, Write},
};

use anstream::{AutoStream, ColorChoice};
use clap::builder::styling::{Effects, Style};
use rustix::termios::tcgetwinsize;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::cli::commands::OPTION_STYLE;

const SEPARATOR: &str = " | ";

#[derive(Clone, Copy)]
pub(super) struct Presentation {
    pub(super) columns: usize,
    pub(super) color: bool,
}

impl Presentation {
    pub(super) fn for_stdout(stdout: &Stdout) -> Option<Self> {
        stdout.is_terminal().then(|| Self {
            columns: tcgetwinsize(stdout).map_or(0, |size| usize::from(size.ws_col)),
            color: AutoStream::choice(stdout) != ColorChoice::Never,
        })
    }

    fn style(self, style: Style) -> Style {
        if self.color { style } else { Style::new() }
    }
}

pub(super) struct Cell<'a> {
    text: Cow<'a, str>,
    style: Style,
    keep_end: bool,
}

impl<'a> Cell<'a> {
    pub(super) fn new(text: impl Into<Cow<'a, str>>) -> Self {
        let text = text.into();
        let text = if text.chars().any(disrupts_table) {
            Cow::Owned(
                text.chars()
                    .map(|ch| if disrupts_table(ch) { '�' } else { ch })
                    .collect(),
            )
        } else {
            text
        };
        Self {
            text,
            style: Style::new(),
            keep_end: false,
        }
    }

    pub(super) fn styled(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub(super) fn keep_end(mut self) -> Self {
        self.keep_end = true;
        self
    }
}

pub(super) fn write<const N: usize>(
    out: &mut impl Write,
    headings: [&str; N],
    rows: &[[Cell<'_>; N]],
    presentation: Presentation,
) -> io::Result<()> {
    let minimums = headings.map(UnicodeWidthStr::width);
    let gaps = N.saturating_sub(1) * SEPARATOR.len();
    if presentation.columns > 0 && presentation.columns < minimums.iter().sum::<usize>() + gaps {
        return write_records(out, headings, rows, presentation);
    }

    let mut widths = minimums;
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.text.width());
        }
    }
    if presentation.columns > 0 {
        let mut excess = (widths.iter().sum::<usize>() + gaps).saturating_sub(presentation.columns);
        for (width, minimum) in widths.iter_mut().zip(minimums).rev() {
            let reduction = excess.min(*width - minimum);
            *width -= reduction;
            excess -= reduction;
        }
    }

    let header = presentation.style(OPTION_STYLE | Effects::BOLD);
    write!(out, "{header}")?;
    for (index, (heading, width)) in headings.iter().zip(widths).enumerate() {
        if index + 1 == N {
            write!(out, "{heading}")?;
        } else {
            let padding = width - heading.width();
            write!(out, "{heading}{:padding$}{SEPARATOR}", "")?;
        }
    }
    writeln!(out, "{header:#}")?;

    for (index, width) in widths.into_iter().enumerate() {
        if index > 0 {
            write!(out, "-+-")?;
        }
        write!(out, "{:-<width$}", "")?;
    }
    writeln!(out)?;

    for row in rows {
        for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
            let style = presentation.style(cell.style);
            let value = fit(&cell.text, width, cell.keep_end);
            write!(out, "{style}{value}{style:#}")?;
            if index + 1 < N {
                let padding = width.saturating_sub(value.width());
                write!(out, "{:padding$}{SEPARATOR}", "")?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

fn write_records<const N: usize>(
    out: &mut impl Write,
    headings: [&str; N],
    rows: &[[Cell<'_>; N]],
    presentation: Presentation,
) -> io::Result<()> {
    if presentation.columns < 3 {
        return writeln!(out, "…");
    }
    let header = presentation.style(OPTION_STYLE | Effects::BOLD);
    for (index, row) in rows.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        for (heading, cell) in headings.iter().zip(row) {
            let heading = fit(heading, presentation.columns.saturating_sub(2), false);
            let available = presentation.columns.saturating_sub(heading.width() + 2);
            let value = fit(&cell.text, available, cell.keep_end);
            let style = presentation.style(cell.style);
            writeln!(out, "{header}{heading}{header:#}: {style}{value}{style:#}")?;
        }
    }
    Ok(())
}

fn disrupts_table(ch: char) -> bool {
    ch.is_control()
        || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn fit(value: &str, width: usize, keep_end: bool) -> Cow<'_, str> {
    if value.width() <= width {
        return Cow::Borrowed(value);
    }
    if width == 0 {
        return Cow::Borrowed("");
    }
    let budget = width - 1;
    let mut used = 0;
    let mut fits = |ch: char| {
        used += ch.width().unwrap_or(0);
        used <= budget
    };
    if keep_end {
        let start = value
            .char_indices()
            .rev()
            .take_while(|&(_, ch)| fits(ch))
            .last()
            .map_or(value.len(), |(index, _)| index);
        Cow::Owned(format!("…{}", value.get(start..).unwrap_or_default()))
    } else {
        let end = value
            .char_indices()
            .find(|&(_, ch)| !fits(ch))
            .map_or(value.len(), |(index, _)| index);
        Cow::Owned(format!("{}…", value.get(..end).unwrap_or_default()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Cell, Presentation, write};
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn aligns_unicode_columns_and_neutralizes_terminal_controls() -> anyhow::Result<()> {
        let mut out = Vec::new();
        let rows = [
            [Cell::new("工具"), Cell::new("example")],
            [Cell::new("a"), Cell::new("one\ntwo\u{202e}three")],
        ];
        write(
            &mut out,
            ["Field", "Value"],
            &rows,
            Presentation {
                columns: 80,
                color: false,
            },
        )?;
        let text = String::from_utf8(out)?;
        assert!(text.contains("工具  | example"));
        assert!(text.contains("a     | one�two�three"));
        assert!(!text.contains('\x1b'));
        Ok(())
    }

    #[test]
    fn shows_labeled_fields_when_the_table_cannot_fit() -> anyhow::Result<()> {
        let mut out = Vec::new();
        let rows = [[
            Cell::new("example"),
            Cell::new("/long/path/工具").keep_end(),
        ]];
        write(
            &mut out,
            ["PROVIDER", "PODMAN"],
            &rows,
            Presentation {
                columns: 13,
                color: false,
            },
        )?;
        let text = String::from_utf8(out)?;
        assert!(text.lines().all(|line| line.width() <= 13), "{text}");
        assert_eq!(text, "PROVIDER: ex…\nPODMAN: …工具\n");
        Ok(())
    }
}
