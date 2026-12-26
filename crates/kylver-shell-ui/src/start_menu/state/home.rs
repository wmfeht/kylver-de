// SPDX-License-Identifier: MIT

//! Project the launcher tree, inline Recent folder, and pinned entries onto Home.

use kylver_services::ThemePaletteSummary;
use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, LauncherActionKind, MenuItem, MenuKind, MenuTree, RecentFile,
    RecentFilesStatus, ensure_reload_theme_item,
};

use super::guidance::{recent_folder_description, recent_notice_copy};
use super::selection::Pane;
use super::{
    HomeFocus, PinnedTile, RECENT_FOLDER_ID, RECENT_NOTICE_ID, StartMenuState, TreeRow,
    TreeRowKind, ViewMode,
};

const PIN_SLOT_LABELS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

impl StartMenuState {
    /// Returns the [`ThemePaletteSummary`] for a theme `preset` slug when available.
    #[must_use]
    pub fn theme_palette_for(&self, preset: &str) -> Option<&ThemePaletteSummary> {
        self.launcher.theme_palettes.get(preset)
    }

    /// Returns `true` when `preset` matches the currently active theme slug or name.
    #[must_use]
    pub fn is_active_theme(&self, preset: &str) -> bool {
        preset == self.active_theme_name || preset == self.look.name
    }

    /// Returns the number of columns in the right-column pinned list (`1`).
    #[must_use]
    pub const fn pinned_cols(&self) -> usize {
        1
    }

    /// Returns `true` when the Home left column is currently drilled into a submenu folder.
    #[must_use]
    pub fn is_in_subfolder(&self) -> bool {
        self.menu_folder != "root"
    }

    /// Display heading for the active Home left-column folder.
    #[must_use]
    pub fn menu_folder_title(&self) -> String {
        if self.menu_folder == "root" {
            "Browse".to_owned()
        } else if let Some(entry) = self.launcher.menu_tree.get(&self.menu_folder) {
            entry.header_title().to_owned()
        } else {
            self.menu_folder.clone()
        }
    }

    /// Returns the currently highlighted pinned tile when [`HomeFocus::Pinned`] is active.
    #[must_use]
    pub fn previewed_pin(&self) -> Option<&PinnedTile> {
        if matches!(self.mode, ViewMode::Home) && self.home_focus == HomeFocus::Pinned {
            let idx = self.pane_selection(Pane::Pinned)?;
            self.pinned_tiles.get(idx)
        } else {
            None
        }
    }

    pub(super) fn rebuild_tree_rows(&mut self) {
        let mut rows = Vec::new();
        let tree = &self.launcher.menu_tree;
        let children = tree
            .order
            .iter()
            .filter_map(|id| tree.get(id))
            .filter(|entry| entry.parent == self.menu_folder);
        for entry in children {
            match (self.menu_folder.as_str(), entry.id.as_str()) {
                ("root", "recent") => self.append_recent_rows(&mut rows),
                ("root", "windows") if !self.config.show_open_windows => {}
                _ => rows.push(self.menu_row(entry)),
            }
        }
        self.tree_rows = rows;
    }

    #[must_use]
    pub fn effective_recent_status(&self) -> RecentFilesStatus {
        if self.config.max_recent == 0 {
            return RecentFilesStatus::Disabled;
        }
        if !self.visible_recent_files().is_empty() {
            return RecentFilesStatus::Loaded;
        }
        match self.launcher.recent_files_status {
            RecentFilesStatus::Disabled | RecentFilesStatus::Loaded => RecentFilesStatus::Empty,
            status => status,
        }
    }

    fn append_recent_rows(&self, rows: &mut Vec<TreeRow>) {
        let visible_recent = self.visible_recent_files();
        let status = self.effective_recent_status();
        rows.push(TreeRow {
            item_id: RECENT_FOLDER_ID.to_owned(),
            parent_id: "root".to_owned(),
            target: RECENT_FOLDER_ID.to_owned(),
            row_kind: TreeRowKind::RecentFolder,
            kind: MenuKind::Menu,
            badge: AppBadge::None,
            icon: "clock".to_owned(),
            app_id: String::new(),
            label: "Recent Files".to_owned(),
            description: recent_folder_description(status).to_owned(),
            action_kind: LauncherActionKind::BuiltInRoute {
                route: BuiltInMenuRoute::Recent,
            },
            is_folder: true,
            child_count: visible_recent.len(),
            pinned: false,
            active_theme: false,
            theme_palette: None,
        });
        if self.recent_expanded {
            if visible_recent.is_empty() {
                rows.push(recent_notice_row(status));
            } else {
                rows.extend(visible_recent.iter().map(recent_file_row));
            }
        }
    }

    fn visible_recent_files(&self) -> &[RecentFile] {
        let limit = self.config.max_recent.min(self.launcher.recent_files.len());
        &self.launcher.recent_files[..limit]
    }

    fn menu_row(&self, entry: &MenuItem) -> TreeRow {
        let is_folder = entry.is_container();
        let target = entry.open_target().to_owned();
        let child_count = match entry.id.as_str() {
            "apps" => self.launcher.apps.len(),
            "windows" => self.launcher.open_windows.len(),
            _ if is_folder => self.launcher.menu_tree.child_count(&target),
            _ => 0,
        };
        let (active_theme, theme_palette) = match &entry.action_kind {
            LauncherActionKind::SwitchTheme { preset } => (
                self.is_active_theme(preset),
                self.theme_palette_for(preset).cloned(),
            ),
            _ => (false, None),
        };

        TreeRow {
            item_id: entry.id.clone(),
            parent_id: self.menu_folder.clone(),
            target,
            row_kind: TreeRowKind::Menu,
            kind: entry.kind,
            badge: entry.badge,
            icon: entry.icon.clone(),
            app_id: entry.app_id.clone(),
            label: entry.label.clone(),
            description: entry.description.clone(),
            action_kind: entry.action_kind.clone(),
            is_folder,
            child_count,
            pinned: self.launcher.pins.is_pinned(&entry.id),
            active_theme,
            theme_palette,
        }
    }

    pub(super) fn rebuild_pinned_tiles(&mut self) {
        let mut tiles = Vec::new();
        for resolved in self.launcher.pins.resolve_entries(&self.launcher.menu_tree) {
            if !resolved.available {
                continue;
            }
            let Some(entry) = self.launcher.menu_tree.get(&resolved.id) else {
                continue;
            };
            let detail = tile_detail(&self.launcher.menu_tree, &resolved.id, entry);
            let shortcut = resolved
                .shortcut_slot
                .and_then(|slot| PIN_SLOT_LABELS.get(usize::from(slot - 1)).copied());
            tiles.push(PinnedTile {
                item_id: entry.id.clone(),
                label: resolved.label,
                kind: entry.kind,
                badge: entry.badge,
                icon: entry.icon.clone(),
                app_id: entry.app_id.clone(),
                target: entry.open_target().to_owned(),
                detail,
                action_kind: entry.action_kind.clone(),
                shortcut,
            });
        }

        self.pinned_tiles = tiles;
        self.pinned_metrics
            .retain_ids(self.pinned_tiles.iter().map(|tile| tile.item_id.as_str()));
    }
}

fn recent_notice_row(status: RecentFilesStatus) -> TreeRow {
    let copy = recent_notice_copy(status);
    let action_kind = if copy.opens_settings {
        LauncherActionKind::OpenSettings {
            page: Some("launcher".to_owned()),
        }
    } else {
        LauncherActionKind::None
    };
    TreeRow {
        item_id: RECENT_NOTICE_ID.to_owned(),
        parent_id: RECENT_FOLDER_ID.to_owned(),
        target: String::new(),
        row_kind: TreeRowKind::RecentNotice(status),
        kind: MenuKind::RecentFile,
        badge: AppBadge::None,
        icon: if status == RecentFilesStatus::Unavailable {
            "warning"
        } else {
            "clock"
        }
        .to_owned(),
        app_id: String::new(),
        label: copy.heading.to_owned(),
        description: copy.detail.to_owned(),
        action_kind,
        is_folder: false,
        child_count: 0,
        pinned: false,
        active_theme: false,
        theme_palette: None,
    }
}

fn recent_file_row(file: &RecentFile) -> TreeRow {
    TreeRow {
        item_id: file.item_id(),
        parent_id: RECENT_FOLDER_ID.to_owned(),
        target: String::new(),
        row_kind: TreeRowKind::RecentFile(file.clone()),
        kind: MenuKind::RecentFile,
        badge: AppBadge::None,
        icon: if file.is_dir { "folder" } else { "file" }.to_owned(),
        app_id: String::new(),
        label: file.name.clone(),
        description: file.subtitle(),
        action_kind: LauncherActionKind::OpenFile {
            path: file.path.clone(),
        },
        is_folder: false,
        child_count: 0,
        pinned: false,
        active_theme: false,
        theme_palette: None,
    }
}

fn tile_detail(tree: &MenuTree, id: &str, entry: &MenuItem) -> String {
    if !entry.description.is_empty() {
        return entry.description.clone();
    }
    let path = tree.parent_path_for(id);
    if path.is_empty() && entry.is_container() {
        return "Submenu".to_owned();
    }
    path
}

pub(super) fn augment_menu_tree(tree: &mut MenuTree) {
    ensure_reload_theme_item(tree);
}
