// SPDX-License-Identifier: MIT

//! Pointer and keyboard selection across the four selectable panes.

use kylver_services::launcher::{DisplayRow, MENU_TREE_PROVIDER_ID, RECENT_FILE_PROVIDER_ID};
use rune::{PointerPress, Tx};

use super::paging::{PageDirection, PageRequest};
use super::{
    HomeFocus, LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY, PAGE_STEP, PINNED_VIEWPORT_KEY, PinnedTile,
    QUERY_FIELD_KEY, StartMenuState, TreeRow, TreeRowKind, ViewMode, pinned_tile_key,
    row_element_key, tree_row_key,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pane {
    Menu,
    Pinned,
    Browse,
    Search,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PaneScrollRestore {
    pub(super) pane: Pane,
    pub(super) scroll_y: f32,
    pub(super) item_moved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectionKey {
    pub(super) provider_id: String,
    pub(super) item_id: String,
}

impl SelectionKey {
    pub(super) fn menu_tree(item_id: &str) -> Self {
        Self {
            provider_id: MENU_TREE_PROVIDER_ID.to_owned(),
            item_id: item_id.to_owned(),
        }
    }

    fn from_display_row(row: &DisplayRow) -> Self {
        Self {
            provider_id: row.provider_id.clone(),
            item_id: row.item_id.clone(),
        }
    }

    fn from_tree_row(row: &TreeRow) -> Self {
        let provider_id = match row.row_kind {
            TreeRowKind::Menu => MENU_TREE_PROVIDER_ID,
            TreeRowKind::RecentFolder
            | TreeRowKind::RecentFile(_)
            | TreeRowKind::RecentNotice(_) => RECENT_FILE_PROVIDER_ID,
        };
        Self {
            provider_id: provider_id.to_owned(),
            item_id: row.item_id.clone(),
        }
    }

    fn from_pinned_tile(tile: &PinnedTile) -> Self {
        Self {
            provider_id: MENU_TREE_PROVIDER_ID.to_owned(),
            item_id: tile.item_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedSelection {
    key: SelectionKey,
    label: String,
    index: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SavedSelections {
    menu: Option<SavedSelection>,
    pinned: Option<SavedSelection>,
    browse: Option<SavedSelection>,
    search: Option<SavedSelection>,
    active_pane: Option<Pane>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ReconcileOutcome {
    pub(super) active_survived: bool,
    pub(super) active_moved: bool,
    pub(super) active_disappeared: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PaneInvalidation {
    menu: Option<String>,
    pinned: Option<String>,
    browse: Option<String>,
    search: Option<String>,
}

impl PaneInvalidation {
    pub(super) fn get(&self, pane: Pane) -> Option<&str> {
        match pane {
            Pane::Menu => self.menu.as_deref(),
            Pane::Pinned => self.pinned.as_deref(),
            Pane::Browse => self.browse.as_deref(),
            Pane::Search => self.search.as_deref(),
        }
    }

    fn slot_mut(&mut self, pane: Pane) -> &mut Option<String> {
        match pane {
            Pane::Menu => &mut self.menu,
            Pane::Pinned => &mut self.pinned,
            Pane::Browse => &mut self.browse,
            Pane::Search => &mut self.search,
        }
    }

    pub(super) fn set(&mut self, pane: Pane, label: String) {
        *self.slot_mut(pane) = Some(label);
    }

    pub(super) fn take(&mut self, pane: Pane) -> Option<String> {
        self.slot_mut(pane).take()
    }

    pub(super) fn clear_all(&mut self) {
        self.menu = None;
        self.pinned = None;
        self.browse = None;
        self.search = None;
    }
}

pub(super) fn missing_selection_announcement(label: &str) -> String {
    format!("{label} is no longer available · select another item")
}

// One logical pixel plus tolerance for wl_fixed_t and fractional-scale rounding.
const KEYBOARD_POINTER_DEAD_ZONE: f32 = 1.0 + 0.01;

impl StartMenuState {
    fn underlying_pane(&self) -> Pane {
        match (&self.mode, self.home_focus) {
            (ViewMode::Browse { .. }, _) => Pane::Browse,
            (ViewMode::Home, HomeFocus::Menu) => Pane::Menu,
            (ViewMode::Home, HomeFocus::Pinned) => Pane::Pinned,
        }
    }

    pub(super) fn active_pane(&self) -> Pane {
        if self.is_searching() {
            Pane::Search
        } else {
            self.underlying_pane()
        }
    }

    fn pane_len(&self, pane: Pane) -> usize {
        match pane {
            Pane::Menu => self.tree_rows.len(),
            Pane::Pinned => self.pinned_tiles.len(),
            Pane::Browse => self.browse_rows.len(),
            Pane::Search => self.search_rows.len(),
        }
    }

    pub(super) fn pane_selection_ref(&self, pane: Pane) -> usize {
        self.selection_ref(pane)
    }

    fn selection_ref(&self, pane: Pane) -> usize {
        match pane {
            Pane::Menu => self.tree_selected,
            Pane::Pinned => self.pinned_selected,
            Pane::Browse => self.browse_selected,
            Pane::Search => self.search_selected,
        }
    }

    pub(super) fn selection(&mut self, pane: Pane) -> &mut usize {
        match pane {
            Pane::Menu => &mut self.tree_selected,
            Pane::Pinned => &mut self.pinned_selected,
            Pane::Browse => &mut self.browse_selected,
            Pane::Search => &mut self.search_selected,
        }
    }

    pub(super) fn pane_selection(&self, pane: Pane) -> Option<usize> {
        if self.selection_missing.get(pane).is_some() {
            return None;
        }
        let idx = self.selection_ref(pane);
        (idx < self.pane_len(pane)).then_some(idx)
    }

    #[must_use]
    pub fn is_tree_row_selected(&self, idx: usize) -> bool {
        self.home_focus == HomeFocus::Menu && self.pane_selection(Pane::Menu) == Some(idx)
    }

    #[must_use]
    pub fn is_pinned_tile_selected(&self, idx: usize) -> bool {
        self.home_focus == HomeFocus::Pinned && self.pane_selection(Pane::Pinned) == Some(idx)
    }

    #[must_use]
    pub fn is_browse_row_selected(&self, idx: usize) -> bool {
        self.pane_selection(Pane::Browse) == Some(idx)
    }

    #[must_use]
    pub fn is_search_row_selected(&self, idx: usize) -> bool {
        self.pane_selection(Pane::Search) == Some(idx)
    }

    #[must_use]
    pub fn active_selection_invalidated(&self) -> bool {
        self.selection_missing.get(self.active_pane()).is_some()
    }

    pub(super) fn missing_selection_label(&self, pane: Pane) -> Option<&str> {
        self.selection_missing.get(pane)
    }

    pub(super) fn clear_selection_missing(&mut self, pane: Pane) -> bool {
        let Some(label) = self.selection_missing.take(pane) else {
            return false;
        };
        let announcement = missing_selection_announcement(&label);
        if self.status_hint.as_deref() == Some(announcement.as_str()) {
            self.clear_status_hint();
        }
        true
    }

    pub(super) fn clear_all_selection_missing(&mut self) {
        self.selection_missing.clear_all();
    }

    pub fn select_tree_row(&mut self, idx: usize) {
        let prev_pane = self.active_pane();
        self.clear_selection_missing(Pane::Menu);
        self.focus_home_pane(prev_pane, Pane::Menu);
        self.keyboard_selection = false;
        self.tree_selected = idx;
    }

    pub fn select_pinned_tile(&mut self, idx: usize) {
        let prev_pane = self.active_pane();
        self.clear_selection_missing(Pane::Pinned);
        self.focus_home_pane(prev_pane, Pane::Pinned);
        self.keyboard_selection = false;
        self.pinned_selected = idx;
    }

    pub fn select_browse_row(&mut self, idx: usize) {
        self.clear_selection_missing(Pane::Browse);
        self.keyboard_selection = false;
        self.browse_selected = idx;
    }

    pub fn select_search_row(&mut self, idx: usize) {
        self.clear_selection_missing(Pane::Search);
        self.keyboard_selection = false;
        self.search_selected = idx;
    }

    pub(super) fn pane_entry_identity(
        &self,
        pane: Pane,
        idx: usize,
    ) -> Option<(SelectionKey, String)> {
        match pane {
            Pane::Menu => self
                .tree_rows
                .get(idx)
                .map(|row| (SelectionKey::from_tree_row(row), row.label.clone())),
            Pane::Pinned => self
                .pinned_tiles
                .get(idx)
                .map(|tile| (SelectionKey::from_pinned_tile(tile), tile.label.clone())),
            Pane::Browse => self
                .browse_rows
                .get(idx)
                .map(|row| (SelectionKey::from_display_row(row), row.label.clone())),
            Pane::Search => self.search_rows.get(idx).map(|entry| {
                (
                    SelectionKey::from_display_row(&entry.row),
                    entry.row.label.clone(),
                )
            }),
        }
    }

    pub(super) fn find_pane_key(&self, pane: Pane, key: &SelectionKey) -> Option<usize> {
        match pane {
            Pane::Menu => self
                .tree_rows
                .iter()
                .position(|row| SelectionKey::from_tree_row(row) == *key),
            Pane::Pinned => self
                .pinned_tiles
                .iter()
                .position(|tile| SelectionKey::from_pinned_tile(tile) == *key),
            Pane::Browse => self
                .browse_rows
                .iter()
                .position(|row| SelectionKey::from_display_row(row) == *key),
            Pane::Search => self
                .search_rows
                .iter()
                .position(|entry| SelectionKey::from_display_row(&entry.row) == *key),
        }
    }

    pub(super) fn capture_pane_selection(&self, pane: Pane) -> Option<SavedSelection> {
        if pane == Pane::Search && !self.is_searching() {
            return None;
        }
        let idx = self.pane_selection(pane)?;
        let (key, label) = self.pane_entry_identity(pane, idx)?;
        Some(SavedSelection {
            key,
            label,
            index: idx,
        })
    }

    pub(super) fn capture_selections(&self) -> SavedSelections {
        let underlying = self.underlying_pane();
        let searching = self.is_searching();
        let mut saved = SavedSelections {
            active_pane: Some(if searching { Pane::Search } else { underlying }),
            ..SavedSelections::default()
        };
        match underlying {
            Pane::Menu => saved.menu = self.capture_pane_selection(Pane::Menu),
            Pane::Pinned => saved.pinned = self.capture_pane_selection(Pane::Pinned),
            Pane::Browse => saved.browse = self.capture_pane_selection(Pane::Browse),
            Pane::Search => {}
        }
        if searching {
            saved.search = self.capture_pane_selection(Pane::Search);
        }
        saved
    }

    pub(super) fn rebuild_and_restore(&mut self, saved: SavedSelections) -> ReconcileOutcome {
        self.rebuild_all();
        self.restore_selections(&saved)
    }

    pub(super) fn restore_pane_selection(
        &mut self,
        pane: Pane,
        saved: Option<&SavedSelection>,
        announce_if_missing: bool,
    ) -> ReconcileOutcome {
        let Some(prev) = saved else {
            return ReconcileOutcome::default();
        };
        if let Some(new_idx) = self.find_pane_key(pane, &prev.key) {
            *self.selection(pane) = new_idx;
            return ReconcileOutcome {
                active_survived: announce_if_missing,
                active_moved: announce_if_missing && new_idx != prev.index,
                active_disappeared: false,
            };
        }
        // When the last pin disappears, clamp_selections moves focus back to Menu.
        // Transfer invalidation to Menu so returning to Pinned after pins reappear
        // does not re-announce the previously removed pin.
        if pane == Pane::Pinned && self.home_focus == HomeFocus::Menu {
            self.selection_missing.set(Pane::Menu, prev.label.clone());
        } else {
            self.selection_missing.set(pane, prev.label.clone());
        }
        if announce_if_missing {
            self.set_status_hint(missing_selection_announcement(&prev.label));
        }
        ReconcileOutcome {
            active_survived: false,
            active_moved: false,
            active_disappeared: announce_if_missing,
        }
    }

    fn restore_selections(&mut self, saved: &SavedSelections) -> ReconcileOutcome {
        let active = saved.active_pane;
        let mut outcome = ReconcileOutcome::default();
        for (pane, entry) in [
            (Pane::Menu, saved.menu.as_ref()),
            (Pane::Pinned, saved.pinned.as_ref()),
            (Pane::Browse, saved.browse.as_ref()),
            (Pane::Search, saved.search.as_ref()),
        ] {
            let res = self.restore_pane_selection(pane, entry, active == Some(pane));
            if active == Some(pane) {
                outcome = res;
            }
        }
        outcome
    }

    #[must_use]
    pub fn current_item_count(&self) -> usize {
        self.pane_len(self.active_pane())
    }

    pub(crate) fn active_listbox_key(&self) -> Option<&'static str> {
        if self.has_valid_context_menu() {
            return None;
        }
        let pane = self.active_pane();
        (self.pane_len(pane) > 0).then_some(viewport_key_for_pane(pane))
    }

    pub(crate) fn active_option_key(&self) -> Option<String> {
        if self.has_valid_context_menu() {
            return None;
        }
        let pane = self.active_pane();
        let idx = self.pane_selection(pane)?;
        match pane {
            Pane::Search | Pane::Browse => Some(row_element_key(idx)),
            Pane::Menu => self
                .tree_rows
                .get(idx)
                .map(|row| tree_row_key(&row.item_id)),
            Pane::Pinned => self
                .pinned_tiles
                .get(idx)
                .map(|tile| pinned_tile_key(&tile.item_id)),
        }
    }

    pub(crate) fn query_a11y_description(&self) -> String {
        if self.is_command_mode() {
            return "Run a program mode. Enter launches directly with arguments; Shift+Enter runs in terminal; Tab inserts a completion without running; Shift+Tab steps back".to_owned();
        }
        if let Some(scope) = self.search_scope_label().filter(|_| self.is_searching()) {
            return format!("Search results in {scope}. Tab and Shift+Tab step through results");
        }
        match self.active_pane() {
            Pane::Search => "Search results. Tab and Shift+Tab step through results".to_owned(),
            Pane::Browse => format!(
                "{} pane. Tab and Shift+Tab step through items",
                self.header_title()
            ),
            Pane::Menu if !self.pinned_tiles.is_empty() => {
                "Browse menu pane. Tab switches to Pinned".to_owned()
            }
            Pane::Menu => "Browse menu pane. Arrow keys navigate items".to_owned(),
            Pane::Pinned => "Pinned pane. Tab switches to Browse menu".to_owned(),
        }
    }

    pub(super) fn clamp_selections(&mut self) {
        for pane in [Pane::Menu, Pane::Pinned, Pane::Browse, Pane::Search] {
            let last = self.pane_len(pane).saturating_sub(1);
            let selected = self.selection(pane);
            *selected = (*selected).min(last);
        }
        if self.pinned_tiles.is_empty() {
            self.home_focus = HomeFocus::Menu;
        }
    }

    pub(super) fn reset_pointer_tracking(&mut self) {
        self.last_pointer_pos = None;
        self.keyboard_selection = false;
    }

    pub(super) fn guard_resting_pointer(&mut self) {
        self.keyboard_selection |= self.last_pointer_pos.is_some();
    }

    pub(super) fn guard_or_reset_pointer(&mut self) {
        if self.visible {
            self.guard_resting_pointer();
        } else {
            self.reset_pointer_tracking();
        }
    }

    fn pointer_moved(&mut self, pos: PointerPress) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        let next = (pos.x, pos.y);
        if self.keyboard_selection {
            let Some((x, y)) = self.last_pointer_pos else {
                self.last_pointer_pos = Some(next);
                return false;
            };
            if (pos.x - x).abs().max((pos.y - y).abs()) <= KEYBOARD_POINTER_DEAD_ZONE {
                return false;
            }
            self.last_pointer_pos = Some(next);
            self.keyboard_selection = false;
            return true;
        }
        if self.last_pointer_pos == Some(next) {
            return false;
        }
        self.last_pointer_pos = Some(next);
        true
    }

    fn focus_home_pane(&mut self, prev_pane: Pane, pane: Pane) {
        match pane {
            Pane::Menu => self.home_focus = HomeFocus::Menu,
            Pane::Pinned => self.home_focus = HomeFocus::Pinned,
            Pane::Browse | Pane::Search => return,
        }
        if prev_pane != pane && matches!(prev_pane, Pane::Menu | Pane::Pinned) {
            self.sync_announcement_for_pane_switch(prev_pane, pane);
        }
    }

    fn hover(&mut self, pane: Pane, idx: usize, pos: PointerPress) -> bool {
        if idx >= self.pane_len(pane) || !self.pointer_moved(pos) {
            return false;
        }
        let prev_pane = self.active_pane();
        let was_missing = self.clear_selection_missing(pane);
        let previous_focus = self.home_focus;
        self.focus_home_pane(prev_pane, pane);
        let previous = std::mem::replace(self.selection(pane), idx);
        was_missing || previous != idx || previous_focus != self.home_focus
    }

    /// Updates Home tree selection on genuine pointer motion.
    pub fn hover_tree_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Menu, idx, pos)
    }

    /// Updates Home pinned grid selection on genuine pointer motion.
    pub fn hover_pinned_tile(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Pinned, idx, pos)
    }

    /// Updates Browse selection on genuine pointer motion.
    pub fn hover_browse_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Browse, idx, pos)
    }

    /// Updates Search selection on genuine pointer motion.
    pub fn hover_search_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Search, idx, pos)
    }

    /// Moves selection by `delta` (`-1` up, `+1` down, or `±PAGE_STEP`) in the active view.
    pub fn step_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        let pane = self.active_pane();
        self.apply_selection_step(
            pane,
            SelectionStep {
                is_page: delta.abs() > 1,
                delta,
            },
            tx,
        );
    }

    pub fn page_selection(&mut self, forward: bool, tx: Option<&mut Tx>) {
        let pane = self.active_pane();
        let len = self.pane_len(pane);
        if len == 0 {
            return;
        }
        let delta = if pane == Pane::Pinned {
            self.pinned_page_step(self.selection_ref(pane), forward)
        } else if forward {
            PAGE_STEP
        } else {
            -PAGE_STEP
        };
        self.apply_selection_step(
            pane,
            SelectionStep {
                is_page: true,
                delta,
            },
            tx,
        );
    }

    fn pinned_page_step(&self, current: usize, forward: bool) -> isize {
        let fallback_row_h = (40.0 * self.look.font_scale().max(1.0)).round();
        let ids: Vec<&str> = self
            .pinned_tiles
            .iter()
            .map(|tile| tile.item_id.as_str())
            .collect();
        let direction = PageDirection::from_forward(forward);
        let step = self
            .pinned_metrics
            .page_step(PageRequest {
                ids: &ids,
                fallback_h: fallback_row_h,
                current,
                direction,
            })
            .unwrap_or_else(|| PAGE_STEP.unsigned_abs());
        let signed = isize::try_from(step).unwrap_or(isize::MAX).max(1);
        if forward { signed } else { -signed }
    }

    fn apply_selection_step(&mut self, pane: Pane, step: SelectionStep, tx: Option<&mut Tx>) {
        let len = self.pane_len(pane);
        if len == 0 {
            return;
        }
        let was_missing = self.clear_selection_missing(pane);
        let current = self.selection_ref(pane);
        let next = if was_missing {
            if step.delta < 0 { len - 1 } else { 0 }
        } else if step.is_page {
            clamp_step(current, len, step.delta)
        } else {
            wrap_step(current, len, step.delta)
        };
        *self.selection(pane) = next;
        self.keyboard_selection = true;
        if let Some(tx) = tx {
            self.scroll_pane_selection(pane, tx);
        }
    }

    pub(super) fn reveal_pending_pin(&mut self, tx: Option<&mut Tx>) -> bool {
        if !matches!(self.mode, ViewMode::Home) || self.is_searching() {
            return false;
        }
        let Some(tx) = tx else {
            return false;
        };
        let Some(item_id) = self.pending_reveal_pin.take() else {
            return false;
        };
        let Some(idx) = self
            .pinned_tiles
            .iter()
            .position(|tile| tile.item_id == item_id)
        else {
            return false;
        };
        self.reveal_pin_at(item_id, idx, tx)
    }

    fn reveal_pin_at(&mut self, item_id: String, idx: usize, tx: &mut Tx) -> bool {
        if self.home_focus == HomeFocus::Pinned {
            self.pinned_selected = idx;
            self.scroll_pin_selection(tx);
            return true;
        }
        if self.is_compact() {
            self.pending_reveal_pin = Some(item_id);
            return false;
        }
        tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, pinned_tile_key(&item_id));
        true
    }

    pub(crate) fn switch_home_focus(&mut self, focus: HomeFocus, tx: Option<&mut Tx>) {
        let prev_pane = self.active_pane();
        let next = if focus == HomeFocus::Pinned && self.pinned_tiles.is_empty() {
            HomeFocus::Menu
        } else {
            focus
        };
        self.home_focus = next;
        let next_pane = match next {
            HomeFocus::Menu => Pane::Menu,
            HomeFocus::Pinned => Pane::Pinned,
        };
        self.sync_announcement_for_pane_switch(prev_pane, next_pane);
        if let Some(tx) = tx {
            let revealed = next_pane == Pane::Pinned && self.reveal_pending_pin(Some(tx));
            if !revealed && self.selection_missing.get(next_pane).is_none() {
                self.scroll_pane_selection(next_pane, tx);
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    pub(super) fn sync_announcement_for_pane_switch(&mut self, prev: Pane, next: Pane) {
        if let Some(label) = self.selection_missing.get(next).map(str::to_owned) {
            self.set_status_hint(missing_selection_announcement(&label));
            return;
        }
        if let Some(prev_label) = self.selection_missing.get(prev) {
            let announcement = missing_selection_announcement(prev_label);
            if self.status_hint.as_deref() == Some(announcement.as_str()) {
                self.clear_status_hint();
            }
        }
    }

    pub(super) fn scroll_active_selection(&self, tx: &mut Tx) {
        let pane = self.active_pane();
        if self.pane_selection(pane).is_some() {
            self.scroll_pane_selection(pane, tx);
        }
    }

    pub(super) fn find_pane_item_id(&self, pane: Pane, item_id: &str) -> Option<usize> {
        match pane {
            Pane::Menu => self.tree_rows.iter().position(|row| row.item_id == item_id),
            Pane::Pinned => self
                .pinned_tiles
                .iter()
                .position(|tile| tile.item_id == item_id),
            Pane::Browse => self
                .browse_rows
                .iter()
                .position(|row| row.item_id == item_id),
            Pane::Search => self
                .search_rows
                .iter()
                .position(|entry| entry.row.item_id == item_id),
        }
    }

    pub(super) fn pane_scroll_offset(&self, pane: Pane) -> f32 {
        let raw = match pane {
            Pane::Menu => self.menu_bar.pos().offset[1],
            Pane::Pinned => self.pinned_bar.pos().offset[1],
            Pane::Browse | Pane::Search => self.list_bar.pos().offset[1],
        };
        finite_scroll_offset(raw)
    }

    pub(super) fn restore_pane_scroll(&self, target: PaneScrollRestore, tx: &mut Tx) {
        if target.item_moved {
            self.scroll_pane_selection(target.pane, tx);
        } else {
            tx.scroll_to_y(
                viewport_key_for_pane(target.pane),
                finite_scroll_offset(target.scroll_y),
            );
        }
    }

    pub(super) fn scroll_pane_selection(&self, pane: Pane, tx: &mut Tx) {
        match pane {
            Pane::Menu => self.scroll_menu_selection(tx),
            Pane::Pinned => self.scroll_pin_selection(tx),
            Pane::Browse => {
                tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(self.browse_selected))
            }
            Pane::Search => {
                tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(self.search_selected))
            }
        }
    }

    pub(super) fn scroll_menu_selection(&self, tx: &mut Tx) {
        if let Some(row) = self.tree_rows.get(self.tree_selected) {
            tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
        }
    }

    pub(super) fn scroll_pin_selection(&self, tx: &mut Tx) {
        if let Some(tile) = self.pinned_tiles.get(self.pinned_selected) {
            tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, pinned_tile_key(&tile.item_id));
        }
    }
}

#[derive(Clone, Copy)]
struct SelectionStep {
    is_page: bool,
    delta: isize,
}

pub(super) const fn viewport_key_for_pane(pane: Pane) -> &'static str {
    match pane {
        Pane::Menu => MENU_VIEWPORT_KEY,
        Pane::Pinned => PINNED_VIEWPORT_KEY,
        Pane::Browse | Pane::Search => LIST_VIEWPORT_KEY,
    }
}

pub(super) const fn finite_scroll_offset(y: f32) -> f32 {
    if y.is_finite() && y > 0.0 { y } else { 0.0 }
}

fn wrap_step(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        (current + len - 1) % len
    } else {
        (current + 1) % len
    }
}

fn clamp_step(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta.unsigned_abs()).min(len - 1)
    }
}
