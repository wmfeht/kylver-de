// SPDX-License-Identifier: MIT

use super::{COMMAND_RUNNER_PROVIDER_ID, CommandHistoryEntry, CommandHistoryStore};
use crate::launcher::model::{AppBadge, DisplayRow, LauncherActionKind, MenuKind, RowSection};
use crate::launcher::search::fuzzy_subsequence_score;
use kylver_core::parse_exec_argv;
use std::cmp::Ordering;
use std::collections::HashSet;

const MAX_EMPTY_HISTORY_ROWS: usize = 15;
const MAX_MATCHING_HISTORY_ROWS: usize = 15;
const MAX_PATH_COMPLETIONS: usize = 12;
const PRIMARY_RUN_SCORE: i64 = -90_000;
const EMPTY_HISTORY_BASE_SCORE: i64 = -80_000;
const MATCH_HISTORY_BASE_SCORE: i64 = -50_000;
const PATH_EXACT_SCORE: i64 = 1_000;
const PATH_PREFIX_BASE_SCORE: i64 = 10_000;
const PATH_FUZZY_BASE_SCORE: i64 = 50_000;

fn format_history_detail(entry: &CommandHistoryEntry) -> String {
    let runs = entry.run_count.max(1);
    if entry.terminal {
        format!("History completion · Run {runs}× · Terminal · Tab inserts · Enter runs")
    } else {
        format!("History completion · Run {runs}× · Tab inserts · Enter runs")
    }
}

fn history_match_tier(needle: &str, command_lower: &str) -> Option<i64> {
    if command_lower == needle {
        return Some(0);
    }
    if command_lower.starts_with(needle) {
        return Some(10);
    }
    if command_lower
        .split_whitespace()
        .any(|word| word.starts_with(needle))
    {
        return Some(18);
    }
    if command_lower.contains(needle) {
        return Some(30);
    }
    if needle.contains(char::is_whitespace)
        && needle
            .split_whitespace()
            .all(|token| command_lower.contains(token))
    {
        return Some(40);
    }
    fuzzy_subsequence_score(needle, command_lower)
}

enum CommandSource<'a> {
    Direct(&'a str),
    History(usize, &'a CommandHistoryEntry),
    Executable(&'a str),
}

impl CommandSource<'_> {
    fn item_id(&self) -> String {
        match self {
            Self::Direct(_) => "cmd.run".to_owned(),
            Self::History(idx, _) => format!("cmd.history.{idx}"),
            Self::Executable(exe) => format!("cmd.path.{exe}"),
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Direct(command) => {
                let argv = parse_exec_argv(command);
                match argv.split_first() {
                    Some((program, args)) if !program.trim().is_empty() && args.is_empty() => {
                        format!("Direct launch: {program} · No shell")
                    }
                    Some((program, args)) if !program.trim().is_empty() => {
                        let rendered_args = args
                            .iter()
                            .map(|arg| format!("{arg:?}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("Direct launch: {program} · args: [{rendered_args}] · No shell")
                    }
                    _ => "Direct launch · program name is empty · No shell".to_owned(),
                }
            }
            Self::History(_, entry) => format_history_detail(entry),
            Self::Executable(_) => "$PATH completion · Tab inserts · Enter runs".to_owned(),
        }
    }

    fn row(self, score: i64) -> DisplayRow {
        let (command, terminal) = match self {
            Self::Direct(command) | Self::Executable(command) => (command, false),
            Self::History(_, entry) => (entry.command.as_str(), entry.terminal),
        };
        let label = match self {
            Self::Direct(_) => format!("Run `{command}`"),
            _ => command.to_owned(),
        };
        DisplayRow {
            provider_id: COMMAND_RUNNER_PROVIDER_ID.to_owned(),
            item_id: self.item_id(),
            kind: MenuKind::Command,
            badge: AppBadge::None,
            icon: "terminal".to_owned(),
            app_icon: String::new(),
            icon_path: None,
            app_id: String::new(),
            label,
            original_label: String::new(),
            icon_override: None,
            color_override: None,
            target: String::new(),
            detail: self.detail(),
            path: "Run a program".to_owned(),
            child_count: 0,
            action_kind: LauncherActionKind::RunCommand {
                command: command.to_owned(),
                terminal,
            },
            pinned: false,
            score,
            section: RowSection::Command,
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
            last_launched: None,
        }
    }
}

pub(crate) fn score_path_executable(needle: &str, exe_lower: &str) -> Option<i64> {
    let len_diff = i64::try_from(exe_lower.len().saturating_sub(needle.len()))
        .unwrap_or(1_000)
        .min(1_000);
    if exe_lower == needle {
        return Some(PATH_EXACT_SCORE);
    }
    if exe_lower.starts_with(needle) {
        return Some(PATH_PREFIX_BASE_SCORE.saturating_add(len_diff));
    }
    let fuzzy = fuzzy_subsequence_score(needle, exe_lower)?;
    Some(
        PATH_FUZZY_BASE_SCORE
            .saturating_add(fuzzy.saturating_mul(100))
            .saturating_add(len_diff),
    )
}

/// Builds ranked command-runner [`DisplayRow`] items for a stripped command `body` using
/// `history` and `$PATH` `executables`.
///
/// - When `body` is empty (after trimming), returns up to 15 most-recently-used entries from
///   `history`.
/// - When `body` is non-empty, always emits the primary direct-run row (`item_id: "cmd.run"`,
///   `score: -90_000`), followed by matching history entries boosted by recency and `run_count`,
///   and (when `body` is a single token containing no whitespace) up to 12 deduplicated `$PATH`
///   executable completions (prefix matches first, then fuzzy subsequence matches).
#[must_use]
pub fn build_command_runner_rows(
    body: &str,
    history: &CommandHistoryStore,
    executables: &[String],
) -> Vec<DisplayRow> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return history
            .entries
            .iter()
            .take(MAX_EMPTY_HISTORY_ROWS)
            .enumerate()
            .map(|(idx, entry)| {
                let offset = i64::try_from(idx).unwrap_or(i64::MAX / 4);
                CommandSource::History(idx, entry)
                    .row(EMPTY_HISTORY_BASE_SCORE.saturating_add(offset))
            })
            .collect();
    }

    let mut ranking = Ranking {
        rows: vec![CommandSource::Direct(trimmed).row(PRIMARY_RUN_SCORE)],
        needle: trimmed.to_lowercase(),
    };
    let emitted = ranking.append_history(history);
    if !trimmed.chars().any(char::is_whitespace) {
        ranking.append_completions(executables, &emitted);
    }
    ranking.finish()
}

struct Ranking {
    rows: Vec<DisplayRow>,
    needle: String,
}

impl Ranking {
    fn finish(mut self) -> Vec<DisplayRow> {
        self.rows.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                .then_with(|| a.item_id.cmp(&b.item_id))
        });
        self.rows
    }

    fn append_history<'a>(&mut self, history: &'a CommandHistoryStore) -> HashSet<&'a str> {
        let mut history_matches: Vec<(i64, usize, &CommandHistoryEntry)> = Vec::new();
        for (idx, entry) in history.entries.iter().enumerate() {
            let cmd_lower = entry.command.to_lowercase();
            let Some(tier) = history_match_tier(&self.needle, &cmd_lower) else {
                continue;
            };
            let recency_penalty = i64::try_from(idx).unwrap_or(100).min(100) * 6;
            let freq_bonus = i64::from(entry.run_count.min(50)) * 8;
            let score = MATCH_HISTORY_BASE_SCORE
                .saturating_add(tier.saturating_mul(100))
                .saturating_add(recency_penalty)
                .saturating_sub(freq_bonus);
            history_matches.push((score, idx, entry));
        }

        history_matches.sort_by(|(score_a, idx_a, entry_a), (score_b, idx_b, entry_b)| {
            score_a
                .cmp(score_b)
                .then_with(|| idx_a.cmp(idx_b))
                .then_with(|| entry_a.command.cmp(&entry_b.command))
        });
        history_matches.truncate(MAX_MATCHING_HISTORY_ROWS);

        let mut emitted_history_commands = HashSet::with_capacity(history_matches.len());
        for (score, idx, entry) in history_matches {
            emitted_history_commands.insert(entry.command.as_str());
            self.rows
                .push(CommandSource::History(idx, entry).row(score));
        }
        emitted_history_commands
    }

    fn append_completions(
        &mut self,
        executables: &[String],
        emitted_history_commands: &HashSet<&str>,
    ) {
        let mut path_candidates: Vec<(i64, &str)> = Vec::new();
        for exe in executables {
            if emitted_history_commands.contains(exe.as_str()) {
                continue;
            }
            let exe_lower = exe.to_lowercase();
            if let Some(score) = score_path_executable(&self.needle, &exe_lower) {
                path_candidates.push((score, exe.as_str()));
            }
        }

        path_candidates.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| {
                match name_a.to_lowercase().cmp(&name_b.to_lowercase()) {
                    Ordering::Equal => name_a.cmp(name_b),
                    other => other,
                }
            })
        });
        path_candidates.truncate(MAX_PATH_COMPLETIONS);

        for (score, exe) in path_candidates {
            self.rows.push(CommandSource::Executable(exe).row(score));
        }
    }
}
