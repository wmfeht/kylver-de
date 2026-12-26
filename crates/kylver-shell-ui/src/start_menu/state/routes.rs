// SPDX-License-Identifier: MIT

//! Route identity, breadcrumb history, and Home folder navigation.

use kylver_services::launcher::{BuiltInMenuRoute, MenuTree, ResolvedRoute};
use kylver_shell_core::ShellAction;
use rune::Tx;

use super::selection::{Pane, finite_scroll_offset};
use super::{
    HomeFocus, LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY, QUERY_FIELD_KEY, StartMenuState, TreeRowKind,
    ViewMode,
};

impl StartMenuState {
    #[must_use]
    pub fn is_nested_view(&self) -> bool {
        match self.mode {
            ViewMode::Browse { .. } => true,
            ViewMode::Home => self.is_in_subfolder() || self.recent_expanded,
        }
    }

    /// Display title for the active Browse view.
    #[must_use]
    pub fn header_title(&self) -> String {
        match &self.mode {
            ViewMode::Home => "Kylver".to_owned(),
            ViewMode::Browse { route, breadcrumbs } => {
                if let Some(last) = breadcrumbs.last() {
                    last.clone()
                } else {
                    route_display_label(&self.launcher.menu_tree, route)
                }
            }
        }
    }

    /// Returns the canonical route key for the currently visible view/folder.
    #[must_use]
    pub fn current_route_key(&self) -> String {
        match &self.mode {
            ViewMode::Home => canonical_key_for_route(&self.menu_folder),
            ViewMode::Browse { route, .. } => canonical_key_for_route(route),
        }
    }

    /// Navigates to `route` (accepting built-in aliases like `"root"`, `"apps"`, `"windows"`,
    /// `"recent"`, `"themes"`, `"power"`, dotted submenu paths like `"appearance.themes"`, or JSON
    /// route objects).
    pub fn open_route(&mut self, route: &str, tx: Option<&mut Tx>) {
        let resolved = self.launcher.resolve_route(route);
        self.apply_resolved_route(resolved, tx);
    }

    pub(super) fn apply_resolved_route(&mut self, resolved: ResolvedRoute, tx: Option<&mut Tx>) {
        let canonical_key = canonical_key_for_resolved(&resolved);
        self.reset_navigation();

        let mut preselect_browse_item = None;
        match resolved {
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Themes) => {
                self.emit_modal_redirect("kylver.theme-picker", serde_json::json!({}), tx);
                return;
            }
            ResolvedRoute::BuiltInRoute(route) => self.open_builtin(route),
            ResolvedRoute::Submenu(path) => self.open_submenu_path(&path),
            ResolvedRoute::Action {
                item_id,
                parent_path,
                ..
            } => {
                self.open_submenu_path(&parent_path);
                if !parent_path.is_empty() {
                    preselect_browse_item = Some(item_id);
                }
            }
            ResolvedRoute::ModalRedirect { modal_id, args } => {
                self.emit_modal_redirect(&modal_id, args, tx);
                return;
            }
        }

        self.active_route_key = Some(canonical_key);
        self.rebuild_all();

        if let Some(item_id) = preselect_browse_item
            && let Some(idx) = self
                .browse_rows
                .iter()
                .position(|row| row.item_id == item_id)
        {
            self.browse_selected = idx;
        }

        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    pub(super) fn open_route_from_current(
        &mut self,
        route: &str,
        origin_item_id: Option<&str>,
        tx: Option<&mut Tx>,
    ) {
        let resolved = self.launcher.resolve_route(route);
        match resolved {
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Themes) => {
                self.emit_modal_redirect("kylver.theme-picker", serde_json::json!({}), tx);
            }
            ResolvedRoute::ModalRedirect { modal_id, args } => {
                self.emit_modal_redirect(&modal_id, args, tx);
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root) => self.return_home(tx),
            other => self.push_and_open_resolved(other, origin_item_id, tx),
        }
    }

    fn push_and_open_resolved(
        &mut self,
        resolved: ResolvedRoute,
        origin_item_id: Option<&str>,
        tx: Option<&mut Tx>,
    ) {
        let origin = self.capture_nav_origin(origin_item_id);
        let canonical_key = canonical_key_for_resolved(&resolved);
        let target = resolved_browse_target(&self.launcher.menu_tree, &resolved);
        let Some((route, preselect)) = target else {
            self.return_home(tx);
            return;
        };

        let stack = self.push_nav_origin(origin);
        self.prepare_browse_transition();
        self.enter_browse_route(&route, stack);
        self.finish_browse_entry(canonical_key, preselect, tx);
    }

    pub(super) fn push_browse_from_row(
        &mut self,
        target: &str,
        origin_item_id: &str,
        tx: Option<&mut Tx>,
    ) {
        let origin = self.capture_nav_origin(Some(origin_item_id));
        let stack = self.push_nav_origin(origin);
        self.prepare_browse_transition();
        self.enter_browse_route(target, stack);
        let canonical_key = self.current_route_key();
        self.finish_browse_entry(canonical_key, None, tx);
    }

    fn prepare_browse_transition(&mut self) {
        self.query.clear();
        self.clear_status_hint();
        self.clear_selection_missing(Pane::Search);
        self.clear_selection_missing(Pane::Browse);
        self.clear_context_menu_raw();
        self.guard_or_reset_pointer();
        self.release_scrollbars();
        self.browse_selected = 0;
    }

    fn finish_browse_entry(
        &mut self,
        canonical_key: String,
        preselect: Option<String>,
        tx: Option<&mut Tx>,
    ) {
        self.active_route_key = Some(canonical_key);
        self.rebuild_all();
        if let Some(item_id) = preselect
            && let Some(idx) = self
                .browse_rows
                .iter()
                .position(|row| row.item_id == item_id)
        {
            self.browse_selected = idx;
        }
        if let Some(tx) = tx {
            tx.scroll_to_y(LIST_VIEWPORT_KEY, 0.0);
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    fn emit_modal_redirect(
        &mut self,
        modal_id: &str,
        args: serde_json::Value,
        tx: Option<&mut Tx>,
    ) {
        self.select_root();
        self.active_route_key = Some(canonical_key_for_route("root"));
        self.queue_action(ShellAction::open_modal_with_args(modal_id, args));
        if self.visible {
            self.dismiss(tx);
        } else {
            self.rebuild_all();
        }
    }

    fn reset_navigation(&mut self) {
        self.nav_stack.clear();
        self.return_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.menu_scroll_stack.clear();
        self.recent_origin_scroll_y = None;
        self.query.clear();
        self.clear_status_hint();
        self.clear_all_selection_missing();
        self.clear_context_menu_raw();
        self.guard_or_reset_pointer();
        self.release_scrollbars();
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = 0;
        self.pinned_selected = 0;
        self.browse_selected = 0;
        self.search_selected = 0;
    }

    pub(super) fn select_root(&mut self) {
        self.active_menu = "root".to_owned();
        self.mode = ViewMode::Home;
    }

    fn open_builtin(&mut self, route: BuiltInMenuRoute) {
        match route {
            BuiltInMenuRoute::Root => self.select_root(),
            BuiltInMenuRoute::Apps | BuiltInMenuRoute::Windows | BuiltInMenuRoute::Recent => {
                self.enter_browse_route(route.as_str(), vec!["root".to_owned()]);
            }
            BuiltInMenuRoute::Themes => {
                // Handled via emit_modal_redirect in apply_resolved_route.
                self.select_root();
            }
            BuiltInMenuRoute::Power => {
                let target = if self.launcher.menu_tree.get("session").is_some() {
                    "session"
                } else {
                    "power"
                };
                self.enter_browse_route(target, vec!["root".to_owned()]);
            }
        }
    }

    pub(super) fn enter_browse_route(&mut self, route: &str, nav_stack: Vec<String>) {
        let breadcrumbs = breadcrumbs_for_route(&self.launcher.menu_tree, route);
        self.active_menu = route.to_owned();
        self.nav_stack = nav_stack;
        self.mode = ViewMode::Browse {
            route: route.to_owned(),
            breadcrumbs,
        };
    }

    fn open_submenu_path(&mut self, path: &[String]) {
        let Some((target, parents)) = path.split_last() else {
            self.select_root();
            self.nav_stack.clear();
            return;
        };
        let mut stack = Vec::with_capacity(path.len());
        stack.push("root".to_owned());
        stack.extend_from_slice(parents);
        self.enter_browse_route(target, stack);
    }

    /// Switches into the full nested Kylver browser (Apps, Windows, Recent, Appearance, Utilities, Settings, Session).
    pub fn open_browse_root(&mut self, tx: Option<&mut Tx>) {
        let origin = self.capture_nav_origin(None);
        let stack = self.push_nav_origin(origin);
        self.prepare_browse_transition();
        self.active_menu = "root".to_owned();
        self.nav_stack = stack;
        self.mode = ViewMode::Browse {
            route: "root".to_owned(),
            breadcrumbs: vec!["All apps".to_owned()],
        };
        self.finish_browse_entry("browse:all".to_owned(), None, tx);
    }

    /// Switches into the full `Apps` browser route.
    pub fn open_all_apps(&mut self, tx: Option<&mut Tx>) {
        let origin_item_id = self.current_selection_item_id();
        self.open_route_from_current("apps", origin_item_id.as_deref(), tx);
    }

    fn current_selection_item_id(&self) -> Option<String> {
        let pane = self.active_pane();
        let idx = self.pane_selection(pane)?;
        self.pane_entry_identity(pane, idx)
            .map(|(key, _)| key.item_id)
    }

    /// Returns to [`ViewMode::Home`] at root and clears the search query.
    pub fn return_home(&mut self, tx: Option<&mut Tx>) {
        let prev_pane = self.active_pane();
        self.query.clear();
        self.clear_selection_missing(Pane::Search);
        self.clear_selection_missing(Pane::Browse);
        self.clear_selection_missing(Pane::Pinned);
        self.sync_announcement_for_pane_switch(prev_pane, Pane::Pinned);
        self.nav_stack.clear();
        self.return_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.menu_scroll_stack.clear();
        self.recent_expanded = false;
        self.recent_origin_scroll_y = None;
        self.clear_context_menu_raw();
        self.select_root();
        self.home_focus = HomeFocus::Pinned;
        self.tree_selected = 0;
        self.guard_resting_pointer();
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        if let Some(tx) = tx {
            tx.scroll_to_y(MENU_VIEWPORT_KEY, 0.0);
            self.reveal_pending_pin(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Navigates directly to a breadcrumb index (`0` = first crumb after Home) inside `Browse`.
    pub fn jump_to_breadcrumb(&mut self, crumb_idx: usize, tx: Option<&mut Tx>) {
        let ViewMode::Browse { route, .. } = &self.mode else {
            return;
        };
        let ancestors = self.launcher.menu_tree.ancestor_path(route);
        let Some(target) = ancestors.get(crumb_idx).cloned() else {
            return;
        };
        if target == *route {
            return;
        }
        if let Some(origin) = self.take_browse_origin(&target) {
            self.restore_nav_origin(origin, tx);
        } else if let Some(nav_pos) = self.nav_stack.iter().rposition(|r| r == &target) {
            let exited = self.truncate_to_nav_pos(nav_pos);
            self.restore_browse_parent(&target, &exited, tx);
        } else {
            self.open_route(&target, tx);
        }
    }

    /// Steps back one breadcrumb level in `Browse`, or steps out of a subfolder / collapses Recent
    /// in `Home`. Returns `true` if navigation occurred.
    pub fn navigate_back(&mut self, tx: Option<&mut Tx>) -> bool {
        match self.mode {
            ViewMode::Browse { .. } => {
                self.leave_browse_route(tx);
                true
            }
            ViewMode::Home if self.is_in_subfolder() => self.leave_menu_folder(tx),
            ViewMode::Home if self.recent_expanded => {
                self.collapse_recent(tx);
                true
            }
            ViewMode::Home => false,
        }
    }

    fn leave_browse_route(&mut self, tx: Option<&mut Tx>) {
        if let Some(origin) = self.pop_nav_origin() {
            self.restore_nav_origin(origin, tx);
            return;
        }
        let Some(prev) = self.nav_stack.pop().filter(|route| route != "root") else {
            self.return_home(tx);
            return;
        };
        let exited = self.active_menu.clone();
        self.restore_browse_parent(&prev, &exited, tx);
    }

    fn restore_browse_parent(&mut self, target: &str, exited: &str, tx: Option<&mut Tx>) {
        self.prepare_browse_transition();
        self.restore_browse_route(target);
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        if let Some(idx) = self
            .browse_rows
            .iter()
            .position(|row| row.item_id == exited || row.target == exited)
        {
            self.browse_selected = idx;
        }
        self.guard_resting_pointer();
        if let Some(tx) = tx {
            self.scroll_pane_selection(Pane::Browse, tx);
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    pub(super) fn expand_recent(&mut self) {
        if self.recent_expanded {
            return;
        }
        self.recent_origin_scroll_y = Some(self.pane_scroll_offset(Pane::Menu));
        self.recent_expanded = true;
        self.rebuild_tree_rows();
        self.clamp_selections();
        self.guard_resting_pointer();
    }

    pub(super) fn collapse_recent(&mut self, tx: Option<&mut Tx>) {
        self.recent_expanded = false;
        let saved_scroll_y = self.recent_origin_scroll_y.take();
        self.clear_context_menu_raw();
        self.clear_selection_missing(Pane::Menu);
        self.rebuild_tree_rows();
        if let Some(idx) = self
            .tree_rows
            .iter()
            .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
        {
            self.tree_selected = idx;
        }
        self.guard_resting_pointer();
        self.clamp_selections();
        if let Some(tx) = tx {
            match saved_scroll_y {
                Some(scroll_y) => tx.scroll_to_y(MENU_VIEWPORT_KEY, finite_scroll_offset(scroll_y)),
                None => self.scroll_menu_selection(tx),
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Steps into a submenu folder inside the Home left column.
    pub fn enter_menu_folder(&mut self, target: &str, origin_item_id: &str, tx: Option<&mut Tx>) {
        self.menu_stack
            .push((self.menu_folder.clone(), origin_item_id.to_owned()));
        self.menu_scroll_stack
            .push(self.pane_scroll_offset(Pane::Menu));
        self.show_menu_folder(target.to_owned());
        self.tree_selected = 0;
        if let Some(tx) = tx {
            tx.scroll_to_y(MENU_VIEWPORT_KEY, 0.0);
        }
    }

    /// Steps out of the current Home left-column submenu back to its parent folder.
    pub fn leave_menu_folder(&mut self, tx: Option<&mut Tx>) -> bool {
        if !self.is_in_subfolder() && self.menu_stack.is_empty() {
            return false;
        }
        let (parent, entered_id) = self
            .menu_stack
            .pop()
            .unwrap_or_else(|| ("root".to_owned(), String::new()));
        let saved_scroll_y = self.menu_scroll_stack.pop();
        self.show_menu_folder(parent);
        let found = self
            .tree_rows
            .iter()
            .position(|row| !entered_id.is_empty() && row.item_id == entered_id);
        self.tree_selected = found.unwrap_or_default();
        if let Some(tx) = tx {
            match (found, saved_scroll_y) {
                (Some(_), Some(scroll_y)) => {
                    tx.scroll_to_y(MENU_VIEWPORT_KEY, finite_scroll_offset(scroll_y));
                }
                _ => self.scroll_menu_selection(tx),
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub(super) fn restore_browse_route(&mut self, route: &str) {
        let breadcrumbs = breadcrumbs_for_route(&self.launcher.menu_tree, route);
        self.active_menu = route.to_owned();
        self.mode = ViewMode::Browse {
            route: route.to_owned(),
            breadcrumbs,
        };
    }

    fn show_menu_folder(&mut self, parent: String) {
        let prev_pane = self.active_pane();
        self.menu_folder = parent;
        self.home_focus = HomeFocus::Menu;
        self.clear_selection_missing(Pane::Menu);
        self.sync_announcement_for_pane_switch(prev_pane, Pane::Menu);
        self.clear_context_menu_raw();
        self.guard_resting_pointer();
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
    }
}

fn resolved_browse_target(
    tree: &MenuTree,
    resolved: &ResolvedRoute,
) -> Option<(String, Option<String>)> {
    match resolved {
        ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Power) => {
            let target = if tree.get("session").is_some() {
                "session"
            } else {
                "power"
            };
            Some((target.to_owned(), None))
        }
        ResolvedRoute::BuiltInRoute(route) => Some((route.as_str().to_owned(), None)),
        ResolvedRoute::Submenu(path) => path.last().map(|t| (t.clone(), None)),
        ResolvedRoute::Action {
            item_id,
            parent_path,
            ..
        } => {
            let target = parent_path.last()?;
            Some((target.clone(), Some(item_id.clone())))
        }
        ResolvedRoute::ModalRedirect { .. } => None,
    }
}

fn route_display_label(tree: &MenuTree, route: &str) -> String {
    match route {
        "root" => "Home".to_owned(),
        "apps" => "Apps".to_owned(),
        "windows" => "Open Windows".to_owned(),
        "recent" => "Recent Files".to_owned(),
        "themes" => "Themes".to_owned(),
        "power" => "Session & Power".to_owned(),
        other => tree
            .get(other)
            .map_or_else(|| other.to_owned(), |e| e.header_title().to_owned()),
    }
}

fn breadcrumbs_for_route(tree: &MenuTree, route: &str) -> Vec<String> {
    if route == "root" || route.is_empty() {
        return Vec::new();
    }
    let ancestors = tree.ancestor_path(route);
    if !ancestors.is_empty() {
        return ancestors
            .into_iter()
            .map(|id| route_display_label(tree, &id))
            .collect();
    }
    vec![route_display_label(tree, route)]
}

pub(super) fn canonical_key_for_resolved(resolved: &ResolvedRoute) -> String {
    resolved
        .submenu_id()
        .map_or_else(|| resolved.canonical_route_key(), canonical_key_for_route)
}

pub(super) fn canonical_key_for_route(route: &str) -> String {
    match route {
        "root" => ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root).canonical_route_key(),
        "apps" => ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Apps).canonical_route_key(),
        "windows" => ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Windows).canonical_route_key(),
        "recent" => ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Recent).canonical_route_key(),
        "themes" | "appearance.themes" => {
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Themes).canonical_route_key()
        }
        "power" | "session" => {
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Power).canonical_route_key()
        }
        other => format!("submenu:{other}"),
    }
}
