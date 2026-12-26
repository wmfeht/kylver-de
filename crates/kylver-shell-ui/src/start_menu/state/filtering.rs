// SPDX-License-Identifier: MIT

//! Query editing, command completion and ranked provider results.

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

pub struct ProviderResultBatch<'a> {
    pub registry_generation: u64,
    pub query_generation: u64,
    pub query: &'a str,
    pub rows: Vec<DisplayRow>,
}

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
        self.runtime_extras.registry_arc = None;
        self.query_generation = self.query_generation.wrapping_add(1);
        self.sync_provider_diagnostics(self.provider_registry.diagnostics().clone());
        self.guard_resting_pointer();
        self.rebuild_search_rows();
        self.clamp_selections();
        self.restore_pane_selection(Pane::Search, saved.as_ref(), active_search);
    }

    pub fn set_pending_registry(&mut self, slot: super::SharedPendingRegistry) {
        self.runtime_extras.pending_registry = Some(slot);
    }

    pub fn set_async_dispatcher(&mut self, dispatcher: kylver_shell_core::ShellDispatcher) {
        self.runtime_extras.async_dispatcher = Some(dispatcher);
    }

    pub fn poll_async_search(&mut self) -> bool {
        let mut changed = false;
        let incoming_registry = self
            .runtime_extras
            .pending_registry
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut g| g.take()));
        if let Some(registry) = incoming_registry {
            self.set_provider_registry(registry);
            changed = true;
        }
        let latest = self
            .runtime_extras
            .async_search
            .as_ref()
            .and_then(super::async_search::AsyncSearchWorker::drain_latest);
        if let Some(res) = latest {
            let applied = self.apply_provider_results_for_registry(ProviderResultBatch {
                registry_generation: res.registry_generation,
                query_generation: res.query_generation,
                query: &res.query,
                rows: res.rows,
            });
            if applied {
                let mut merged_diag = res.diagnostics;
                for c in &self.launcher.provider_diagnostics.conflicts {
                    merged_diag.upsert_conflict(c.clone());
                }
                self.sync_provider_diagnostics(merged_diag);
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn sync_provider_diagnostics(
        &mut self,
        diagnostics: kylver_services::launcher::LauncherProviderDiagnostics,
    ) {
        let active_keys = diagnostics.conflict_dedup_keys();
        for conflict in &diagnostics.conflicts {
            let key = conflict.dedup_key();
            if self.runtime_extras.notified_conflict_keys.insert(key) {
                self.queue_action(kylver_shell_core::ShellAction::NotifyLauncherConflict {
                    sync_tag: conflict.notification_sync_tag(),
                    summary: conflict.summary.clone(),
                });
            }
        }
        self.runtime_extras
            .notified_conflict_keys
            .retain(|key| active_keys.contains(key));
        if self.runtime_extras.last_reported_diagnostics != diagnostics {
            self.runtime_extras.last_reported_diagnostics = diagnostics.clone();
            self.queue_action(kylver_shell_core::ShellAction::ReportLauncherDiagnostics(
                diagnostics.clone(),
            ));
        }
        self.runtime_extras.provider_diagnostics = diagnostics;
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
        self.home_focus = HomeFocus::Pinned;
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
        self.query_generation = self.query_generation.wrapping_add(1);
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
        self.query_generation = self.query_generation.wrapping_add(1);
        if self.is_searching() {
            self.edit_pins = false;
        }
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

    fn is_current_provider_response(&self, generation: u64, query: &str) -> bool {
        if generation != self.query_generation || !self.is_searching() {
            return false;
        }
        query.trim() == self.query.text.trim()
    }

    pub fn apply_provider_results(
        &mut self,
        generation: u64,
        query: &str,
        rows: Vec<DisplayRow>,
    ) -> bool {
        self.apply_provider_results_for_registry(ProviderResultBatch {
            registry_generation: self.provider_registry.generation(),
            query_generation: generation,
            query,
            rows,
        })
    }

    pub fn apply_provider_results_for_registry(&mut self, batch: ProviderResultBatch<'_>) -> bool {
        if batch.registry_generation != self.provider_registry.generation()
            || !self.is_current_provider_response(batch.query_generation, batch.query)
        {
            return false;
        }
        let saved = self.capture_pane_selection(Pane::Search);
        let active_search = self.active_pane() == Pane::Search;
        let mut filtered = batch.rows;
        if self.config.max_recent == 0 {
            filtered.retain(|row| row.section != RowSection::Recent);
        }
        self.search_rows = group_results(filtered);
        self.guard_resting_pointer();
        self.clamp_selections();
        self.restore_pane_selection(Pane::Search, saved.as_ref(), active_search);
        true
    }

    pub(super) fn rebuild_browse_rows(&mut self) {
        let route = match &self.mode {
            ViewMode::Browse { route, .. } => route.as_str(),
            ViewMode::Home => self.active_menu.as_str(),
        };
        let mut rows =
            self.launcher
                .search_with_registry(&self.provider_registry, route, "", &self.config);
        if route == "root" {
            rows.retain(|row| row.section != RowSection::Pinned);
        }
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
        let now_unix = self.now_override.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        });
        let features = kylver_services::launcher::SearchFeatures::new(
            self.config.show_open_windows,
            self.config.enable_calculator,
            self.config.enable_command_runner,
        );

        if self.provider_registry.has_async_providers() {
            let req = AsyncSearchRequest {
                scope: scope.to_owned(),
                trimmed: trimmed.to_owned(),
                features,
                now_unix,
            };
            self.dispatch_async_search(req);
            return;
        }

        let (mut raw, runtime_diag) = {
            let ctx = kylver_services::launcher::SearchContext::new(
                &self.launcher,
                scope,
                trimmed,
                features,
            )
            .with_now(now_unix);
            self.provider_registry.search_with_diagnostics(&ctx)
        };
        if self.config.max_recent == 0 {
            raw.retain(|row| row.section != RowSection::Recent);
        }
        let mut merged_diag = runtime_diag;
        for c in &self.launcher.provider_diagnostics.conflicts {
            merged_diag.upsert_conflict(c.clone());
        }
        self.sync_provider_diagnostics(merged_diag);

        self.search_rows = group_results(raw);
    }

    fn dispatch_async_search(&mut self, req: AsyncSearchRequest) {
        let mut static_diag = self.provider_registry.diagnostics().clone();
        for c in &self.launcher.provider_diagnostics.conflicts {
            static_diag.upsert_conflict(c.clone());
        }
        self.sync_provider_diagnostics(static_diag);

        if self.runtime_extras.async_search.is_none() {
            self.runtime_extras.async_search = super::async_search::AsyncSearchWorker::spawn();
        }
        let Some(worker) = self.runtime_extras.async_search.as_ref() else {
            return;
        };
        let registry = self
            .runtime_extras
            .registry_arc
            .get_or_insert_with(|| std::sync::Arc::new(self.provider_registry.clone()))
            .clone();
        let snapshot = self
            .runtime_extras
            .launcher_arc
            .get_or_insert_with(|| std::sync::Arc::new(self.launcher.clone()))
            .clone();
        worker.submit(super::async_search::AsyncSearchJob {
            registry_generation: registry.generation(),
            query_generation: self.query_generation,
            registry,
            snapshot,
            scope: req.scope,
            query: req.trimmed,
            features: req.features,
            now_unix: req.now_unix,
            dispatcher: self.runtime_extras.async_dispatcher.clone(),
        });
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

struct AsyncSearchRequest {
    scope: String,
    trimmed: String,
    features: kylver_services::launcher::SearchFeatures,
    now_unix: u64,
}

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
