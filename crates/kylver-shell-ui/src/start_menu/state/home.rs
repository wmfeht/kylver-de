// SPDX-License-Identifier: MIT

//! Project the launcher tree, inline Recent folder, and pinned entries onto Home.

use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, LauncherActionKind, MenuItem, MenuKind, MenuTree, PinEntry,
    RecentFile,
};
use kylver_services::{LauncherLayout, PinnedLayout, ThemePaletteSummary};

use super::{
    HomeFocus, OMACAST_PIN_GRID_COLS, PIN_GRID_COLS, PinnedTile, RECENT_FOLDER_ID,
    RELOAD_THEME_ITEM_ID, StartMenuState, TreeRow, TreeRowKind, ViewMode,
};

const ALT_SLOT_LABELS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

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

    /// Returns the number of columns in the right-column pinned area (`1` in
    /// [`PinnedLayout::List`], `3` for [`LauncherLayout::StartMenu`] tiles, `4` for
    /// [`LauncherLayout::Omacast`] tiles).
    #[must_use]
    pub const fn pinned_cols(&self) -> usize {
        if matches!(self.config.pinned_layout, PinnedLayout::List) {
            return 1;
        }
        match self.config.layout {
            LauncherLayout::StartMenu => PIN_GRID_COLS,
            LauncherLayout::Omacast => OMACAST_PIN_GRID_COLS,
        }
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
            "Kylver".to_owned()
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
            self.pinned_tiles.get(self.pinned_selected)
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

    fn append_recent_rows(&self, rows: &mut Vec<TreeRow>) {
        let visible_recent = self.visible_recent_files();
        rows.push(TreeRow {
            item_id: RECENT_FOLDER_ID.to_owned(),
            parent_id: "root".to_owned(),
            target: RECENT_FOLDER_ID.to_owned(),
            row_kind: TreeRowKind::RecentFolder,
            kind: MenuKind::Menu,
            badge: AppBadge::None,
            app_id: String::new(),
            label: "Recent".to_owned(),
            description: "Recently opened files and folders".to_owned(),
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
            rows.extend(visible_recent.iter().map(recent_file_row));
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
        let mut push_tile = |id: &str, custom_label: Option<&str>| {
            let Some(entry) = self.launcher.menu_tree.get(id) else {
                return;
            };
            let label = custom_label
                .map(str::to_owned)
                .unwrap_or_else(|| entry.label.clone());
            let detail = tile_detail(&self.launcher.menu_tree, id, entry);
            let shortcut = ALT_SLOT_LABELS.get(tiles.len()).copied();
            tiles.push(PinnedTile {
                item_id: entry.id.clone(),
                label,
                kind: entry.kind,
                badge: entry.badge,
                app_id: entry.app_id.clone(),
                target: entry.open_target().to_owned(),
                detail,
                action_kind: entry.action_kind.clone(),
                shortcut,
            });
        };

        for entry in self.launcher.pins.entries() {
            match entry {
                PinEntry::Item { id, label } => push_tile(id, label.as_deref()),
                PinEntry::Folder { items, .. } => {
                    for child in items {
                        push_tile(&child.id, child.label.as_deref());
                    }
                }
            }
        }

        self.pinned_tiles = tiles;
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

/// Ensures the built-in `"appearance.reload-theme"` action is present under `"appearance"`.
pub(super) fn augment_menu_tree(tree: &mut MenuTree) {
    if tree.get("appearance").is_none() || tree.get(RELOAD_THEME_ITEM_ID).is_some() {
        return;
    }
    let next_order = tree.order.len();
    tree.insert(MenuItem {
        id: RELOAD_THEME_ITEM_ID.to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Action,
        icon: "refresh".to_owned(),
        label: "Reload Theme".to_owned(),
        title: "Reload Theme".to_owned(),
        description: "Reload Kylver theme TOML files from disk".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Root,
        },
        aliases: vec![
            "reload".to_owned(),
            "refresh-theme".to_owned(),
            "theme-reload".to_owned(),
        ],
        order: next_order,
        ..MenuItem::default()
    });
}
