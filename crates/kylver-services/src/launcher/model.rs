// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::path::PathBuf;

use kylver_protocol::ipc::WindowSummary;
use serde::{Deserialize, Serialize};

use crate::icon_lookup::XdgIconCache;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MenuKind {
    #[default]
    Menu,
    Action,
    Link,
    App,
    Window,
    RecentFile,
    Calculator,
    Command,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppBadge {
    #[default]
    None,
    Tui,
    WebApp,
}

impl AppBadge {
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Tui => Some("TUI"),
            Self::WebApp => Some("web app"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerActionKind {
    Lock,
    Suspend,
    Logout,
    Reboot,
    Shutdown,
}

impl PowerActionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Suspend => "suspend",
            Self::Logout => "logout",
            Self::Reboot => "reboot",
            Self::Shutdown => "shutdown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltInMenuRoute {
    #[default]
    Root,
    Apps,
    Windows,
    Recent,
    Themes,
    Power,
}

impl BuiltInMenuRoute {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Apps => "apps",
            Self::Windows => "windows",
            Self::Recent => "recent",
            Self::Themes => "themes",
            Self::Power => "power",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum LauncherActionKind {
    LaunchApp {
        app_id: String,
        exec: String,
        terminal: bool,
    },
    FocusWindow {
        window_id: u64,
    },
    OpenFile {
        path: PathBuf,
    },
    SwitchTheme {
        preset: String,
    },
    OpenModal {
        modal_id: String,
    },
    OpenSettings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<String>,
    },
    PowerAction {
        action: PowerActionKind,
    },
    Submenu {
        target: String,
    },
    BuiltInRoute {
        route: BuiltInMenuRoute,
    },
    CopyText {
        value: String,
        feedback: String,
    },
    RunCommand {
        command: String,
        terminal: bool,
    },
    None,
}

impl Default for LauncherActionKind {
    fn default() -> Self {
        Self::BuiltInRoute {
            route: BuiltInMenuRoute::Root,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    pub id: String,
    pub desktop_id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub exec: String,
    pub raw_exec: String,
    pub icon_name: String,
    pub icon_path: Option<PathBuf>,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
    pub terminal: bool,
    pub prefers_non_default_gpu: bool,
    pub startup_wm_class: Option<String>,
    pub badge: AppBadge,
    pub desktop_file: PathBuf,
}

impl DesktopApp {
    #[must_use]
    pub fn description(&self) -> &str {
        if !self.generic_name.is_empty() {
            &self.generic_name
        } else {
            &self.comment
        }
    }

    #[must_use]
    pub fn to_menu_item(&self, order: usize) -> MenuItem {
        let description = self.description().to_owned();
        let mut aliases = Vec::new();
        if !description.is_empty() {
            aliases.push(description.clone());
        }
        if !self.comment.is_empty() && self.comment != description {
            aliases.push(self.comment.clone());
        }
        if let Some(ref wm_class) = self.startup_wm_class
            && !wm_class.is_empty()
        {
            aliases.push(wm_class.clone());
        }
        aliases.extend(self.keywords.iter().cloned());

        MenuItem {
            id: self.id.clone(),
            parent: "apps".to_owned(),
            kind: MenuKind::App,
            badge: self.badge,
            icon: "app-window".to_owned(),
            app_icon: self.icon_name.clone(),
            icon_path: self.icon_path.clone(),
            app_id: self.desktop_id.clone(),
            label: self.name.clone(),
            original_label: self.name.clone(),
            icon_override: None,
            color_override: None,
            title: self.name.clone(),
            target: String::new(),
            description,
            action_kind: LauncherActionKind::LaunchApp {
                app_id: self.desktop_id.clone(),
                exec: self.exec.clone(),
                terminal: self.terminal,
            },
            aliases,
            search_terms: self.categories.clone(),
            prefers_non_default_gpu: self.prefers_non_default_gpu,
            order,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedWindowIcon {
    pub icon_name: Option<String>,
    pub icon_path: Option<String>,
}

pub const MAX_WINDOW_ICON_NAME_BYTES: usize = 255;

#[must_use]
pub fn sanitize_window_icon_name(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_WINDOW_ICON_NAME_BYTES
        || trimmed.starts_with('.')
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed)
}

#[must_use]
pub fn find_desktop_app_for_window<'a>(
    apps: &'a [DesktopApp],
    app_id: &str,
) -> Option<&'a DesktopApp> {
    let needle = app_id.trim();
    if needle.is_empty() {
        return None;
    }
    let needle_stem = needle.strip_suffix(".desktop").unwrap_or(needle);
    apps.iter().find(|app| {
        let desktop_stem = app
            .desktop_id
            .strip_suffix(".desktop")
            .unwrap_or(&app.desktop_id);
        app.desktop_id.eq_ignore_ascii_case(needle)
            || desktop_stem.eq_ignore_ascii_case(needle_stem)
            || app.id.eq_ignore_ascii_case(needle)
            || app
                .startup_wm_class
                .as_deref()
                .is_some_and(|wm| wm.eq_ignore_ascii_case(needle))
    })
}

#[must_use]
pub fn resolve_window_icon(
    summary: &WindowSummary,
    apps: &[DesktopApp],
    icon_cache: Option<&XdgIconCache>,
) -> ResolvedWindowIcon {
    let dynamic_name = summary
        .icon_name
        .as_deref()
        .and_then(sanitize_window_icon_name);
    if let Some(name) = dynamic_name
        && let Some(path) = icon_cache.and_then(|cache| cache.resolve(name, None))
    {
        return ResolvedWindowIcon {
            icon_name: Some(name.to_owned()),
            icon_path: Some(path.to_string_lossy().into_owned()),
        };
    }
    if let Some(path) = summary
        .icon_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        return ResolvedWindowIcon {
            icon_name: dynamic_name.map(str::to_owned),
            icon_path: Some(path.to_owned()),
        };
    }
    let desktop = find_desktop_app_for_window(apps, &summary.app_id);
    let icon_name = dynamic_name.map(str::to_owned).or_else(|| {
        desktop
            .map(|app| app.icon_name.clone())
            .filter(|s| !s.is_empty())
    });
    let icon_path = desktop.and_then(|app| {
        app.icon_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| {
                (!app.icon_name.trim().is_empty())
                    .then(|| {
                        icon_cache
                            .and_then(|c| c.resolve(&app.icon_name, None))
                            .map(|p| p.to_string_lossy().into_owned())
                    })
                    .flatten()
            })
    });
    ResolvedWindowIcon {
        icon_name,
        icon_path,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenWindowEntry {
    pub window_id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace_id: u32,
    pub focused: bool,
    pub floating: bool,
    pub fullscreen: bool,
    pub icon_name: Option<String>,
    pub icon_path: Option<String>,
}

impl OpenWindowEntry {
    #[must_use]
    pub fn item_id(&self) -> String {
        format!("window.{}", self.window_id)
    }

    #[must_use]
    pub fn display_label(&self) -> String {
        let title = self.title.trim();
        if !title.is_empty() {
            return title.to_owned();
        }
        let app_id = self.app_id.trim();
        if !app_id.is_empty() {
            return app_id.to_owned();
        }
        format!("Window {}", self.window_id)
    }

    #[must_use]
    pub fn detail(&self) -> String {
        let mut parts = vec![format!("Workspace {}", self.workspace_id)];
        if !self.app_id.trim().is_empty() {
            parts.push(self.app_id.trim().to_owned());
        }
        if self.focused {
            parts.push("Focused".to_owned());
        } else if self.floating {
            parts.push("Floating".to_owned());
        }
        parts.join(" · ")
    }

    #[must_use]
    pub fn identity_key(&self) -> (String, String, u32) {
        (
            self.display_label().to_lowercase(),
            self.app_id.trim().to_lowercase(),
            self.workspace_id,
        )
    }

    #[must_use]
    pub fn detail_with_disambiguation(&self, disambiguate: bool) -> String {
        let base = self.detail();
        if disambiguate {
            format!("{base} · Window #{}", self.window_id)
        } else {
            base
        }
    }
    #[must_use]
    pub fn from_summary_with_fallback(
        summary: &WindowSummary,
        apps: &[DesktopApp],
        icon_cache: Option<&XdgIconCache>,
    ) -> Self {
        let icon = resolve_window_icon(summary, apps, icon_cache);
        Self {
            window_id: summary.id,
            app_id: summary.app_id.clone(),
            title: summary.title.clone(),
            workspace_id: summary.workspace_id,
            focused: summary.focused,
            floating: summary.floating,
            fullscreen: summary.fullscreen,
            icon_name: icon.icon_name,
            icon_path: icon.icon_path,
        }
    }
}

impl From<&WindowSummary> for OpenWindowEntry {
    fn from(summary: &WindowSummary) -> Self {
        Self::from_summary_with_fallback(summary, &[], None)
    }
}

impl From<WindowSummary> for OpenWindowEntry {
    fn from(summary: WindowSummary) -> Self {
        Self::from(&summary)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFile {
    pub path: PathBuf,
    pub name: String,
    pub parent_display: String,
    pub is_dir: bool,
    pub modified_unix: i64,
    pub relative_time: String,
}

impl RecentFile {
    #[must_use]
    pub fn item_id(&self) -> String {
        format!("recent.{}", self.path.display())
    }

    #[must_use]
    pub fn subtitle(&self) -> String {
        if self.parent_display.is_empty() {
            self.relative_time.clone()
        } else {
            format!("{} · {}", self.relative_time, self.parent_display)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItem {
    pub id: String,
    pub parent: String,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub icon: String,
    pub app_icon: String,
    pub icon_path: Option<PathBuf>,
    pub app_id: String,
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    pub title: String,
    pub target: String,
    pub description: String,
    pub action_kind: LauncherActionKind,
    pub aliases: Vec<String>,
    pub search_terms: Vec<String>,
    pub prefers_non_default_gpu: bool,
    pub order: usize,
}

impl MenuItem {
    #[must_use]
    pub fn open_target(&self) -> &str {
        if self.kind == MenuKind::Link && !self.target.is_empty() {
            &self.target
        } else {
            &self.id
        }
    }

    #[must_use]
    pub const fn is_container(&self) -> bool {
        matches!(self.kind, MenuKind::Menu | MenuKind::Link)
    }

    #[must_use]
    pub fn header_title(&self) -> &str {
        if self.title.is_empty() {
            &self.label
        } else {
            &self.title
        }
    }
}

pub const CALCULATOR_ITEM_ID_PREFIX: &str = "calc.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowSection {
    Pinned,
    Calculator,
    Command,
    Apps,
    Windows,
    Recent,
    Main,
    Drilldown,
    Extension,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRow {
    pub provider_id: String,
    pub item_id: String,
    pub kind: MenuKind,
    pub badge: AppBadge,
    pub icon: String,
    pub app_icon: String,
    pub icon_path: Option<PathBuf>,
    pub app_id: String,
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    pub target: String,
    pub detail: String,
    pub path: String,
    pub child_count: usize,
    pub action_kind: LauncherActionKind,
    pub pinned: bool,
    pub score: i64,
    pub section: RowSection,
    pub match_ranges: Vec<(usize, usize)>,
    pub detail_match_ranges: Vec<(usize, usize)>,
    pub last_launched: Option<u64>,
}

impl DisplayRow {
    #[must_use]
    pub fn is_calculator_result(&self) -> bool {
        self.kind == MenuKind::Calculator || self.item_id.starts_with(CALCULATOR_ITEM_ID_PREFIX)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuTree {
    pub items: HashMap<String, MenuItem>,
    pub order: Vec<String>,
}

impl MenuTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, item: MenuItem) {
        let id = item.id.clone();
        if !self.items.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.items.insert(id, item);
    }

    pub fn remove(&mut self, id: &str) -> Option<MenuItem> {
        let removed = self.items.remove(id)?;
        self.order.retain(|existing| existing != id);
        Some(removed)
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&MenuItem> {
        self.items.get(id)
    }

    #[must_use]
    pub fn resolve_route(&self, route: &str) -> crate::launcher::routes::ResolvedRoute {
        crate::launcher::routes::resolve_route(self, route)
    }

    #[must_use]
    pub fn ancestor_path(&self, id: &str) -> Vec<String> {
        if matches!(id, "" | "root") {
            return Vec::new();
        }
        let mut chain = Vec::new();
        let mut current = self.get(id);
        while let Some(entry) = current {
            if entry.id == "root" || chain.len() >= 32 {
                break;
            }
            if chain.contains(&entry.id) {
                break;
            }
            chain.push(entry.id.clone());
            if matches!(entry.parent.as_str(), "" | "root") {
                break;
            }
            current = self.get(&entry.parent);
        }
        chain.reverse();
        chain
    }

    #[must_use]
    pub fn depth_for(&self, id: &str) -> usize {
        let mut depth = 0;
        let mut current = self.get(id);
        while let Some(entry) = current {
            if matches!(entry.parent.as_str(), "" | "root") || depth >= 32 {
                break;
            }
            depth += 1;
            current = self.get(&entry.parent);
        }
        depth
    }

    #[must_use]
    pub fn path_for(&self, id: &str) -> String {
        let mut labels = Vec::new();
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.id == "root" || guard >= 32 {
                break;
            }
            labels.push(entry.label.as_str());
            current = self.get(&entry.parent);
            guard += 1;
        }
        labels.reverse();
        labels.join(" › ")
    }

    #[must_use]
    pub fn parent_path_for(&self, id: &str) -> String {
        let Some(entry) = self.get(id) else {
            return String::new();
        };
        if entry.parent.is_empty() || entry.parent == "root" {
            return String::new();
        }
        self.path_for(&entry.parent)
    }

    #[must_use]
    pub fn is_descendant_of(&self, id: &str, ancestor_id: &str) -> bool {
        if ancestor_id == "root" {
            return id != "root";
        }
        let mut current = self.get(id);
        let mut guard = 0;
        while let Some(entry) = current {
            if entry.parent.is_empty() || guard >= 32 {
                break;
            }
            if entry.parent == ancestor_id {
                return true;
            }
            current = self.get(&entry.parent);
            guard += 1;
        }
        false
    }

    #[must_use]
    pub fn child_count(&self, parent_id: &str) -> usize {
        self.order
            .iter()
            .filter_map(|id| self.items.get(id))
            .filter(|entry| entry.parent == parent_id)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_path_terminates_cleanly_on_cycles() {
        let mut tree = MenuTree::new();
        tree.insert(MenuItem {
            id: "self-loop".to_owned(),
            parent: "self-loop".to_owned(),
            kind: MenuKind::Menu,
            label: "Self Loop".to_owned(),
            ..MenuItem::default()
        });
        tree.insert(MenuItem {
            id: "cycle-a".to_owned(),
            parent: "cycle-b".to_owned(),
            kind: MenuKind::Menu,
            label: "Cycle A".to_owned(),
            ..MenuItem::default()
        });
        tree.insert(MenuItem {
            id: "cycle-b".to_owned(),
            parent: "cycle-a".to_owned(),
            kind: MenuKind::Menu,
            label: "Cycle B".to_owned(),
            ..MenuItem::default()
        });

        assert_eq!(tree.ancestor_path("self-loop"), vec!["self-loop"]);
        assert_eq!(tree.ancestor_path("cycle-a"), vec!["cycle-b", "cycle-a"]);
        assert_eq!(tree.ancestor_path("cycle-b"), vec!["cycle-a", "cycle-b"]);
    }

    #[test]
    fn open_window_entry_maps_from_window_summary() {
        let summary = WindowSummary {
            id: 77,
            app_id: "foot".to_owned(),
            title: "Cargo Test".to_owned(),
            workspace_id: 3,
            focused: true,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            ..WindowSummary::default()
        };
        let entry = OpenWindowEntry::from(&summary);
        assert_eq!(entry.item_id(), "window.77");
        assert_eq!(entry.display_label(), "Cargo Test");
        assert_eq!(entry.detail(), "Workspace 3 · foot · Focused");
    }
}
