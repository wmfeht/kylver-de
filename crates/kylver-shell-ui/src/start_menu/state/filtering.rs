// SPDX-License-Identifier: MIT

//! Query editing, command completion and ranked provider results.

use std::collections::BTreeMap;

use kylver_services::launcher::{
    DisplayRow, LauncherActionKind, MenuKind, ProviderRegistry, RowSection,
    parse_command_runner_query,
};
use rune::{TextEdit, Tx};

use super::selection::Pane;
use super::{QUERY_FIELD_KEY, SearchRow, SearchSection, StartMenuState, ViewMode};

impl StartMenuState {
    /// Replaces the search [`ProviderRegistry`] on this state and rebuilds ranked search rows.
    #[must_use]
    pub fn with_provider_registry(mut self, registry: ProviderRegistry) -> Self {
        self.set_provider_registry(registry);
        self
    }

    /// Replaces the active search [`ProviderRegistry`] in place and rebuilds ranked search rows.
    pub fn set_provider_registry(&mut self, registry: ProviderRegistry) {
        let saved = self.capture_pane_selection(Pane::Search);
        let active_search = self.active_pane() == Pane::Search;
        self.provider_registry = registry;
        self.rebuild_search_rows();
        self.clamp_selections();
        self.restore_pane_selection(Pane::Search, saved.as_ref(), active_search);
    }

    /// Returns `true` when the live search query is non-empty (activating full-width ranked search).
    #[must_use]
    pub fn is_searching(&self) -> bool {
        !self.query.text.trim().is_empty()
    }

    /// Returns `true` when the `>` command runner mode is enabled and active for the current query.
    #[must_use]
    pub fn is_command_mode(&self) -> bool {
        self.config.enable_command_runner && parse_command_runner_query(&self.query.text).is_some()
    }

    /// Returns the currently highlighted [`SearchRow`] when search mode is active.
    #[must_use]
    pub fn selected_search_row(&self) -> Option<&SearchRow> {
        if self.is_searching() {
            let idx = self.pane_selection(Pane::Search)?;
            self.search_rows.get(idx)
        } else {
            None
        }
    }

    /// Replaces the live search query text programmatically and rebuilds ranked search results.
    pub fn set_query(&mut self, query: &str) {
        self.query = TextEdit::new(query);
        self.on_query_changed();
    }

    /// Clears the active search query and returns focus to the underlying Home or Browse view.
    pub fn clear_query(&mut self, tx: Option<&mut Tx>) {
        if self.query.text.is_empty() {
            return;
        }
        self.query.clear();
        self.search_selected = 0;
        self.keyboard_selection = self.last_pointer_pos.is_some();
        self.clear_selection_missing(Pane::Search);
        self.clear_status_hint();
        self.context_menu = None;
        self.rebuild_all();
        self.sync_announcement_for_pane_switch(Pane::Search, self.active_pane());
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Deletes the trailing word from the search query (`Ctrl+W`).
    pub fn delete_query_word(&mut self, tx: Option<&mut Tx>) {
        if self.query.text.is_empty() {
            return;
        }
        let mut s = self.query.text.clone();
        while s.chars().last().is_some_and(char::is_whitespace) {
            s.pop();
        }
        while s.chars().last().is_some_and(|c| !c.is_whitespace()) {
            s.pop();
        }
        self.set_query(&s);
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Appends text into [`Self::query`] (used when keys arrive before `text_input` gains focus).
    pub fn append_query_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut next = self.query.text.clone();
        next.push_str(text);
        self.set_query(&next);
    }

    /// Removes the last Unicode scalar value from [`Self::query`].
    pub fn pop_query_char(&mut self) -> bool {
        if self.query.text.is_empty() {
            return false;
        }
        let mut next = self.query.text.clone();
        next.pop();
        self.set_query(&next);
        true
    }

    /// Called whenever [`Self::query`] changes to update ranked search results and reset selection.
    pub fn on_query_changed(&mut self) {
        self.clear_status_hint();
        self.clear_selection_missing(Pane::Search);
        self.context_menu = None;
        self.search_selected = 0;
        self.keyboard_selection = self.last_pointer_pos.is_some();
        self.rebuild_search_rows();
        self.clamp_selections();
        if !self.is_searching() {
            self.sync_announcement_for_pane_switch(Pane::Search, self.active_pane());
        }
    }

    pub(super) fn rebuild_browse_rows(&mut self) {
        let route = match &self.mode {
            ViewMode::Browse { route, .. } => route.as_str(),
            ViewMode::Home => self.active_menu.as_str(),
        };
        let mut rows =
            self.launcher
                .search_with_registry(&self.provider_registry, route, "", &self.config);
        if route == "recent" {
            rows.truncate(self.config.max_recent);
        }
        self.browse_rows = rows;
    }

    pub(super) fn rebuild_search_rows(&mut self) {
        let trimmed = self.query.text.trim();
        if trimmed.is_empty() {
            self.search_rows.clear();
            return;
        }

        let scope = match &self.mode {
            ViewMode::Home => "root",
            ViewMode::Browse { route, .. } => route.as_str(),
        };

        let raw = self.launcher.search_with_registry(
            &self.provider_registry,
            scope,
            trimmed,
            &self.config,
        );

        self.search_rows = group_results(raw);
    }

    /// Completes the highlighted `$PATH` executable or history item (or the top-ranked completion
    /// when the primary `cmd.run` row is highlighted) into [`Self::query`] as `"> <command> "`
    /// while in `>` command runner mode. Returns `true` when the query was updated.
    pub fn complete_command_runner(&mut self, tx: Option<&mut Tx>) -> bool {
        if !self.is_command_mode() {
            return false;
        }
        let Some(command) = self.command_runner_completion_candidate() else {
            return false;
        };
        let next_query = format!("> {command} ");
        if self.query.text == next_query {
            return false;
        }
        self.query.replace_text(next_query);
        self.on_query_changed();
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    fn command_runner_completion_candidate(&self) -> Option<&str> {
        if let Some(cmd) = self.selected_search_row().and_then(completion) {
            return Some(cmd);
        }
        let mut candidates = self.search_rows.iter().filter_map(completion);
        let first = candidates.next()?;
        if format!("> {first} ") != self.query.text {
            return Some(first);
        }
        candidates.find(|&cmd| cmd != first).or(Some(first))
    }
}

fn completion(entry: &SearchRow) -> Option<&str> {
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

fn group_results(raw: Vec<DisplayRow>) -> Vec<SearchRow> {
    let mut ordered = Vec::with_capacity(raw.len());
    let mut groups = BTreeMap::<SearchSection, Vec<SearchRow>>::new();
    for row in raw {
        let section = SearchSection::for_row(&row);
        groups
            .entry(section)
            .or_default()
            .push(SearchRow { section, row });
    }

    // Providers already rank rows within a section. Keep calculator and
    // command first, then compare the best result of each nonempty group.
    let mut buckets: Vec<_> = groups.into_iter().collect();
    buckets.sort_by_key(|(section, rows)| (section.tier(), rows[0].row.score, *section));
    for (_, rows) in buckets {
        ordered.extend(rows);
    }
    ordered
}

impl SearchSection {
    fn for_row(row: &DisplayRow) -> Self {
        match (row.kind, row.section) {
            (MenuKind::Calculator, _) | (_, RowSection::Calculator) => Self::Calculator,
            (MenuKind::Command, _) | (_, RowSection::Command) => Self::Command,
            _ if row.pinned => Self::Pinned,
            (_, RowSection::Pinned) => Self::Pinned,
            (_, RowSection::Windows) => Self::Windows,
            (_, RowSection::Apps) => Self::Apps,
            (_, RowSection::Recent) => Self::Recent,
            (_, RowSection::Main | RowSection::Drilldown | RowSection::Extension) => Self::System,
        }
    }

    const fn tier(self) -> u8 {
        match self {
            Self::Calculator => 0,
            Self::Command => 1,
            _ => 2,
        }
    }
}
