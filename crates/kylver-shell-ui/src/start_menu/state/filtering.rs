// SPDX-License-Identifier: MIT

//! Query editing, command completion and ranked provider results.

use std::collections::BTreeMap;

use kylver_services::launcher::{
    DisplayRow, LauncherActionKind, MenuKind, ProviderRegistry, RowSection,
    parse_command_runner_query,
};
use rune::{TextEdit, Tx};

use super::guidance::{
    DisabledProvider, NoticeCopy, disabled_provider_for_query, no_match_message,
    scoped_source_notice, search_placeholder,
};
use super::selection::Pane;
use super::{HomeFocus, QUERY_FIELD_KEY, SearchRow, SearchSection, StartMenuState, ViewMode};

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

    #[must_use]
    pub fn search_scope_route(&self) -> Option<&str> {
        if self.is_command_mode() {
            return None;
        }
        match &self.mode {
            ViewMode::Browse { route, .. } => Some(route.as_str()),
            ViewMode::Home => None,
        }
    }

    #[must_use]
    pub fn search_scope_label(&self) -> Option<String> {
        self.search_scope_route().map(|_| self.header_title())
    }

    pub(crate) fn disabled_provider_notice(&self) -> Option<DisabledProvider> {
        disabled_provider_for_query(&self.query.text, &self.config)
    }

    pub(crate) fn scoped_source_notice(&self) -> Option<NoticeCopy> {
        let route = self.search_scope_route()?;
        scoped_source_notice(route, &self.config, self.effective_recent_status())
    }

    pub(crate) fn search_placeholder(&self) -> String {
        search_placeholder(
            &self.config,
            self.search_scope_route(),
            self.effective_recent_status(),
        )
    }

    pub(crate) fn no_match_message(&self) -> String {
        no_match_message(&self.config)
    }

    pub(super) fn is_empty_disabled_provider_search(&self) -> bool {
        self.is_searching()
            && self.search_rows.is_empty()
            && self.disabled_provider_notice().is_some()
    }

    pub(super) fn is_empty_scoped_search(&self) -> bool {
        self.is_searching() && self.search_scope_route().is_some() && self.search_rows.is_empty()
    }

    pub fn search_everywhere(&mut self, tx: Option<&mut Tx>) -> bool {
        if !self.is_searching() || self.search_scope_route().is_none() {
            return false;
        }
        let prev_pane = self.active_pane();
        let query = self.query.text.trim().to_owned();
        self.clear_selection_missing(Pane::Search);
        self.clear_selection_missing(Pane::Browse);
        self.nav_stack.clear();
        self.return_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.menu_scroll_stack.clear();
        self.recent_origin_scroll_y = None;
        self.clear_context_menu_raw();
        self.select_root();
        self.home_focus = HomeFocus::Menu;
        self.search_selected = 0;
        self.guard_resting_pointer();
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        self.sync_announcement_for_pane_switch(prev_pane, self.active_pane());
        self.set_status_hint(format!("Searching everywhere for \"{query}\""));
        if let Some(tx) = tx {
            self.scroll_active_selection(tx);
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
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
        self.guard_resting_pointer();
        self.clear_selection_missing(Pane::Search);
        self.clear_status_hint();
        self.clear_context_menu_raw();
        self.rebuild_all();
        self.sync_announcement_for_pane_switch(Pane::Search, self.active_pane());
        if let Some(tx) = tx {
            self.reveal_pending_pin(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Deletes the trailing word from the search query (`Ctrl+W`).
    pub fn delete_query_word(&mut self, mut tx: Option<&mut Tx>) {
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
        self.query = TextEdit::new(&s);
        self.on_query_changed_with_tx(tx.as_deref_mut());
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
        self.pop_query_char_with_tx(None)
    }

    pub(crate) fn pop_query_char_with_tx(&mut self, tx: Option<&mut Tx>) -> bool {
        if self.query.text.is_empty() {
            return false;
        }
        let mut next = self.query.text.clone();
        next.pop();
        self.query = TextEdit::new(&next);
        self.on_query_changed_with_tx(tx);
        true
    }

    /// Called whenever [`Self::query`] changes to update ranked search results and reset selection.
    pub fn on_query_changed(&mut self) {
        self.on_query_changed_with_tx(None);
    }

    pub(crate) fn on_query_changed_with_tx(&mut self, tx: Option<&mut Tx>) {
        self.clear_status_hint();
        self.clear_selection_missing(Pane::Search);
        self.clear_context_menu_raw();
        self.search_selected = 0;
        self.guard_resting_pointer();
        self.rebuild_search_rows();
        self.clamp_selections();
        if !self.is_searching() {
            self.sync_announcement_for_pane_switch(Pane::Search, self.active_pane());
            self.reveal_pending_pin(tx);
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

        let mut raw = self.launcher.search_with_registry(
            &self.provider_registry,
            scope,
            trimmed,
            &self.config,
        );
        if self.config.max_recent == 0 {
            raw.retain(|row| row.section != RowSection::Recent);
        }

        self.search_rows = group_results(raw);
    }

    /// Completes the highlighted `$PATH` executable or history item (or the top-ranked completion
    /// when the primary `cmd.run` row is highlighted) into [`Self::query`] as `"> <command> "`
    /// while in `>` command runner mode. Returns `true` when the query was updated.
    pub fn complete_command_runner(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(command) = self.command_completion_target() else {
            return false;
        };
        let next_query = format!("> {command} ");
        self.query.replace_text(next_query);
        self.on_query_changed();
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub(crate) fn command_completion_target(&self) -> Option<&str> {
        if !self.is_command_mode() {
            return None;
        }
        let candidate = self.command_runner_completion_candidate()?;
        (format!("> {candidate} ") != self.query.text).then_some(candidate)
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

const BEST_MATCHES_LIMIT: usize = 3;

fn group_results(raw: Vec<DisplayRow>) -> Vec<SearchRow> {
    let mut calculator = Vec::new();
    let mut command = Vec::new();
    let mut regular = Vec::new();

    for row in raw {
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

    if should_promote_best_matches(&regular) {
        let top_len = regular.len().min(BEST_MATCHES_LIMIT);
        let rest = regular.split_off(top_len);
        ordered.extend(regular.into_iter().map(|entry| SearchRow {
            section: SearchSection::BestMatches,
            row: entry.row,
        }));
        append_grouped_sections(&mut ordered, rest);
    } else {
        append_grouped_sections(&mut ordered, regular);
    }
    ordered
}

fn should_promote_best_matches(rows: &[SearchRow]) -> bool {
    let Some(first) = rows.first() else {
        return false;
    };
    let mut seen_sections = vec![first.section];
    let mut last_section = first.section;

    for entry in &rows[1..] {
        if entry.section != last_section {
            if seen_sections.contains(&entry.section) {
                return true;
            }
            seen_sections.push(entry.section);
            last_section = entry.section;
        }
    }
    false
}

fn append_grouped_sections(ordered: &mut Vec<SearchRow>, rows: Vec<SearchRow>) {
    let mut groups = BTreeMap::<SearchSection, Vec<SearchRow>>::new();
    for entry in rows {
        groups.entry(entry.section).or_default().push(entry);
    }
    let mut buckets: Vec<_> = groups.into_iter().collect();
    buckets.sort_by_key(|(section, items)| (items[0].row.score, *section));
    for (_, items) in buckets {
        ordered.extend(items);
    }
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
}
