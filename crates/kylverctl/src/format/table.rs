// SPDX-License-Identifier: MIT

//! Plain-text tables and indented summary sections.

use std::fmt::Write as _;

pub(super) fn render_choices(
    heading: &str,
    names: Vec<String>,
    active: Option<&str>,
    empty: &str,
) -> String {
    if names.is_empty() {
        return empty.to_owned();
    }
    if let Some(active) = active {
        let rows: Vec<_> = names
            .into_iter()
            .map(|name| {
                let state = if name == active { "active" } else { "-" };
                vec![name, state.to_owned()]
            })
            .collect();
        format_table(&[heading, "STATE"], &rows)
    } else {
        let rows: Vec<_> = names.into_iter().map(|name| vec![name]).collect();
        format_table(&[heading], &rows)
    }
}

pub(super) fn append_section<T>(
    out: &mut String,
    label: &str,
    items: &[T],
    render: impl FnOnce(&[T]) -> String,
) {
    let _ = writeln!(out, "{label:<12}{}", items.len());
    if !items.is_empty() {
        append_indented(out, &render(items));
    }
}

pub(super) fn append_indented(out: &mut String, block: &str) {
    for line in block.lines() {
        let _ = writeln!(out, "  {line}");
    }
}

/// Renders an aligned plain-text table with 2-space column gutters and no trailing whitespace.
pub(super) fn format_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (idx, cell) in row.iter().take(cols).enumerate() {
            widths[idx] = widths[idx].max(cell.chars().count());
        }
    }

    let mut out = String::new();
    append_table_row(&mut out, headers.iter().copied(), &widths);
    for row in rows {
        out.push('\n');
        append_table_row(&mut out, row.iter().map(String::as_str), &widths);
    }
    out
}

fn append_table_row<'a>(out: &mut String, cells: impl Iterator<Item = &'a str>, widths: &[usize]) {
    for (idx, (cell, &width)) in cells.zip(widths).enumerate() {
        if idx > 0 {
            out.push_str("  ");
        }
        out.push_str(cell);
        if idx + 1 < widths.len() {
            // Dynamic format widths are limited to u16, but IPC cells can be wider.
            let padding = width.saturating_sub(cell.chars().count());
            out.extend(std::iter::repeat_n(' ', padding));
        }
    }
}
