// SPDX-License-Identifier: MIT

use kylver_services::launcher::{DisplayRow, LauncherActionKind, MenuKind, RowSection};

use super::{SearchRow, SearchSection};

pub(super) fn command_section_headers_height(rows: &[SearchRow], scale: f32) -> f32 {
    let mut last_group: Option<&'static str> = None;
    let mut header_count = 0usize;
    for entry in rows {
        if entry.section == SearchSection::Command {
            let group = if entry.row.item_id == "cmd.run" {
                SearchSection::Command.title()
            } else if matches!(last_group, None | Some("HISTORY COMPLETIONS")) {
                "HISTORY COMPLETIONS"
            } else {
                "COMPLETIONS"
            };
            if last_group != Some(group) {
                header_count += 1;
                last_group = Some(group);
            }
        } else {
            last_group = None;
        }
    }
    if header_count == 0 {
        return 0.0;
    }
    let header_h = (28.0 * scale).round();
    header_count as f32 * (header_h + super::SEARCH_ROW_GAP)
}

pub(super) fn command_completion(entry: &SearchRow) -> Option<&str> {
    let row = &entry.row;
    if row.kind != MenuKind::Command || row.item_id == "cmd.run" {
        return None;
    }
    if !row.item_id.starts_with("cmd.path.") && !row.item_id.starts_with("cmd.history.") {
        return None;
    }
    let candidate = match &row.action_kind {
        LauncherActionKind::RunCommand { command, .. } if !command.trim().is_empty() => command,
        _ => &row.label,
    }
    .trim();
    (!candidate.is_empty()).then_some(candidate)
}

pub(super) fn group_results(raw: Vec<DisplayRow>) -> Vec<SearchRow> {
    let mut calculator = Vec::new();
    let mut command = Vec::new();
    let mut regular = Vec::new();
    let mut seen_app_ids = std::collections::HashSet::new();
    let mut seen_provider_ids = std::collections::HashSet::new();

    for row in raw {
        if !row.item_id.is_empty() {
            let is_new = if row.kind == MenuKind::App {
                seen_app_ids.insert(row.item_id.clone())
            } else {
                seen_provider_ids.insert((row.provider_id.clone(), row.item_id.clone()))
            };
            if !is_new {
                continue;
            }
        }
        let section = SearchSection::for_row(&row);
        let entry = SearchRow { section, row };
        match section {
            SearchSection::Calculator => calculator.push(entry),
            SearchSection::Command => command.push(entry),
            _ => regular.push(entry),
        }
    }

    let mut ordered = Vec::with_capacity(calculator.len() + command.len() + regular.len());
    ordered.extend(calculator);
    ordered.extend(command);
    ordered.extend(regular);
    ordered
}

impl SearchSection {
    fn for_row(row: &DisplayRow) -> Self {
        match (row.kind, row.section) {
            (MenuKind::Calculator, _) | (_, RowSection::Calculator) => Self::Calculator,
            (MenuKind::Command, _) | (_, RowSection::Command) => Self::Command,
            (_, RowSection::Windows) => Self::Windows,
            (_, RowSection::Apps) => Self::Apps,
            (_, RowSection::Recent) => Self::Recent,
            (
                _,
                RowSection::Pinned
                | RowSection::Main
                | RowSection::Drilldown
                | RowSection::Extension,
            ) => Self::System,
        }
    }
}
