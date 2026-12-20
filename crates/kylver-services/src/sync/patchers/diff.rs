// SPDX-License-Identifier: MIT

use std::fmt::Write as _;

const DIFF_CONTEXT_LINES: usize = 3;
const MAX_LCS_CELLS: usize = 2_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffEdit<'a> {
    Context(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

/// Generates a clean pure-Rust unified diff (`--- a/<path>` / `+++ b/<path>`) between `old` and
/// `new`. Returns an empty string when `old == new`.
#[must_use]
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }

    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let edits = compute_line_edits(&old_lines, &new_lines);

    let change_ranges = hunk_ranges(&edits);
    if change_ranges.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let _ = writeln!(out, "--- a/{path}");
    let _ = writeln!(out, "+++ b/{path}");
    for (start, end) in change_ranges {
        write_hunk(&mut out, &edits[..start], &edits[start..end]);
    }
    out
}

fn hunk_ranges(edits: &[DiffEdit<'_>]) -> Vec<(usize, usize)> {
    let mut change_ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, edit) in edits.iter().enumerate() {
        if !matches!(edit, DiffEdit::Context(_)) {
            let start = idx.saturating_sub(DIFF_CONTEXT_LINES);
            let end = (idx + DIFF_CONTEXT_LINES + 1).min(edits.len());
            if let Some(last) = change_ranges.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
            } else {
                change_ranges.push((start, end));
            }
        }
    }

    change_ranges
}

fn line_counts(edits: &[DiffEdit<'_>]) -> (usize, usize) {
    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for edit in edits {
        match edit {
            DiffEdit::Context(_) => {
                old_count += 1;
                new_count += 1;
            }
            DiffEdit::Remove(_) => old_count += 1,
            DiffEdit::Add(_) => new_count += 1,
        }
    }

    (old_count, new_count)
}

fn write_hunk(out: &mut String, before: &[DiffEdit<'_>], hunk: &[DiffEdit<'_>]) {
    let (old_before, new_before) = line_counts(before);
    let (old_count, new_count) = line_counts(hunk);
    // An empty side is anchored to the preceding line.
    let old_header_start = old_before + usize::from(old_count != 0);
    let new_header_start = new_before + usize::from(new_count != 0);

    let _ = writeln!(
        out,
        "@@ -{old_header_start},{old_count} +{new_header_start},{new_count} @@"
    );
    for edit in hunk {
        match edit {
            DiffEdit::Context(line) => {
                let _ = writeln!(out, " {line}");
            }
            DiffEdit::Remove(line) => {
                let _ = writeln!(out, "-{line}");
            }
            DiffEdit::Add(line) => {
                let _ = writeln!(out, "+{line}");
            }
        }
    }
}

fn compute_line_edits<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffEdit<'a>> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut edits = Vec::with_capacity(old.len() + new.len());
    edits.extend(old[..prefix].iter().copied().map(DiffEdit::Context));

    if old_mid.len().saturating_mul(new_mid.len()) > MAX_LCS_CELLS {
        append_replacement(&mut edits, old_mid, new_mid);
    } else {
        append_lcs_edits(&mut edits, old_mid, new_mid);
    }
    edits.extend(
        old[old.len() - suffix..]
            .iter()
            .copied()
            .map(DiffEdit::Context),
    );
    edits
}

fn append_replacement<'a>(edits: &mut Vec<DiffEdit<'a>>, old: &[&'a str], new: &[&'a str]) {
    edits.extend(old.iter().copied().map(DiffEdit::Remove));
    edits.extend(new.iter().copied().map(DiffEdit::Add));
}

fn lcs_lengths(old_mid: &[&str], new_mid: &[&str]) -> Vec<u32> {
    let m = old_mid.len();
    let n = new_mid.len();
    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];

    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    dp
}

fn append_lcs_edits<'a>(edits: &mut Vec<DiffEdit<'a>>, old_mid: &[&'a str], new_mid: &[&'a str]) {
    let dp = lcs_lengths(old_mid, new_mid);
    let cols = new_mid.len() + 1;
    let mut i = 0;
    let mut j = 0;
    while i < old_mid.len() && j < new_mid.len() {
        if old_mid[i] == new_mid[j] {
            edits.push(DiffEdit::Context(old_mid[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            edits.push(DiffEdit::Remove(old_mid[i]));
            i += 1;
        } else {
            edits.push(DiffEdit::Add(new_mid[j]));
            j += 1;
        }
    }
    append_replacement(edits, &old_mid[i..], &new_mid[j..]);
}
