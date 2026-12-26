// SPDX-License-Identifier: MIT

//! Core data model for Kylver's native launcher: desktop applications, open compositor windows,
//! recent files, menu tree entries, and ranked display rows.

use std::collections::HashMap;
use std::path::PathBuf;

use kylver_protocol::ipc::WindowSummary;
use serde::{Deserialize, Serialize};

/// Category of an item inside the launcher menu tree or search results.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MenuKind {
    /// Submenu container containing child items.
    #[default]
    Menu,
    /// Direct leaf action (e.g. switch theme, power action).
    Action,
    /// Shortcut link targeting another submenu ID.
    Link,
    /// Launchable `.desktop` application entry.
    App,
    /// Open compositor window entry.
    Window,
    /// Recently opened local file or folder.
    RecentFile,
    /// Inline calculator evaluation result.
    Calculator,
    /// Arbitrary command-runner (`>` prefix) entry or completion.
    Command,
}

/// Optional runtime classification badge displayed on application rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppBadge {
    /// Standard graphical desktop application.
    #[default]
    None,
    /// Terminal user interface (`Terminal=true` or terminal wrapper).
    Tui,
    /// Browser-hosted web application shortcut.
    WebApp,
}

impl AppBadge {
    /// Human-readable right-aligned badge label (`TUI` or `web app`).
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Tui => Some("TUI"),
            Self::WebApp => Some("web app"),
        }
    }
}

/// Session and power actions exposed in the built-in Kylver menu tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerActionKind {
    /// Lock the active session.
    Lock,
    /// Suspend the machine to RAM.
    Suspend,
    /// End the active Kylver compositor session.
    Logout,
    /// Reboot the machine.
    Reboot,
    /// Power off the machine.
    Shutdown,
}

impl PowerActionKind {
    /// Canonical lowercase action identifier.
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

/// Built-in top-level launcher routes handled natively by `kylver-shell`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltInMenuRoute {
    /// Launcher home view (`root`).
    #[default]
    Root,
    /// Full installed applications view (`apps`).
    Apps,
    /// Currently open compositor windows view (`windows`).
    Windows,
    /// Recently used local files view (`recent`).
    Recent,
    /// Theme preset picker submenu (`themes`).
    Themes,
    /// Session & power actions submenu (`power`).
    Power,
}

impl BuiltInMenuRoute {
    /// Canonical lowercase identifier for this built-in route.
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

/// Typed action triggered when activating a launcher item or search result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum LauncherActionKind {
    /// Spawn a `.desktop` application detached from the shell process.
    LaunchApp {
        /// Desktop entry ID (file stem, e.g. `"org.mozilla.firefox"`).
        app_id: String,
        /// Cleaned `Exec` command string with freedesktop field codes stripped.
        exec: String,
        /// Whether the command must run inside a terminal emulator (`Terminal=true`).
        terminal: bool,
    },
    /// Focus an already-open compositor window via `kylver_shell_manager_v1.focus_window`.
    FocusWindow {
        /// Stable compositor window ID.
        window_id: u64,
    },
    /// Open a local file or folder via the system handler (`xdg-open`).
    OpenFile {
        /// Filesystem path to open.
        path: PathBuf,
    },
    /// Switch the active theme to a named preset.
    SwitchTheme {
        /// Preset slug (e.g. `"tokyo-night"`).
        preset: String,
    },
    /// Open or toggle a standalone Luau shell modal (e.g. `"kylver.wallpaper-picker"`).
    OpenModal {
        /// Modal extension ID or command alias.
        modal_id: String,
    },
    /// Open or focus the standalone Kylver Desktop Settings window, optionally navigating to
    /// `page`.
    OpenSettings {
        /// Optional settings page slug (e.g. `"appearance"`, `"notifications"`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<String>,
    },
    /// Execute a session/power operation.
    PowerAction {
        /// Specific power action to invoke.
        action: PowerActionKind,
    },
    /// Drill down into a submenu container ID inside [`MenuTree`].
    Submenu {
        /// Target submenu node ID (e.g. `"appearance.themes"`).
        target: String,
    },
    /// Navigate to a built-in top-level launcher route.
    BuiltInRoute {
        /// Built-in route target.
        route: BuiltInMenuRoute,
    },
    /// Copy computed text (e.g. inline calculator answer) to the Wayland clipboard.
    CopyText {
        /// Exact text placed on the clipboard.
        value: String,
        /// Short toast/footer confirmation label (e.g. `"Copied 42"`).
        feedback: String,
    },
    /// Execute an arbitrary desktop command from the `>` command runner and record history.
    RunCommand {
        /// Full command line string to tokenize & execute.
        command: String,
        /// When `true`, wrap inside the detected terminal emulator.
        terminal: bool,
    },
    /// Non-interactive row (e.g. inline calculator error); activation performs no action.
    None,
}

impl Default for LauncherActionKind {
    fn default() -> Self {
        Self::BuiltInRoute {
            route: BuiltInMenuRoute::Root,
        }
    }
}

/// Parsed Freedesktop `.desktop` application entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopApp {
    /// Menu tree item ID (`"apps.<desktop_id>"`).
    pub id: String,
    /// Desktop file stem without `.desktop` extension (e.g. `"foot"` or `"org.mozilla.firefox"`).
    pub desktop_id: String,
    /// Display name (`Name=`).
    pub name: String,
    /// Generic description (`GenericName=`).
    pub generic_name: String,
    /// Secondary comment (`Comment=`).
    pub comment: String,
    /// Cleaned `Exec=` command with freedesktop field codes stripped.
    pub exec: String,
    /// Raw `Exec=` value from the `.desktop` file.
    pub raw_exec: String,
    /// Raw `Icon=` value (icon theme name or file path).
    pub icon_name: String,
    /// Resolved filesystem path to the icon asset, if found via [`crate::XdgIconCache`].
    pub icon_path: Option<PathBuf>,
    /// Search keywords (`Keywords=`).
    pub keywords: Vec<String>,
    /// Freedesktop categories (`Categories=`).
    pub categories: Vec<String>,
    /// Whether the entry specifies `Terminal=true`.
    pub terminal: bool,
    /// Optional `StartupWMClass=` hint.
    pub startup_wm_class: Option<String>,
    /// Visual runtime classification badge (`None`, `Tui`, or `WebApp`).
    pub badge: AppBadge,
    /// Full path to the source `.desktop` file.
    pub desktop_file: PathBuf,
}

impl DesktopApp {
    /// Returns the preferred human-readable description (`generic_name`, falling back to `comment`).
    #[must_use]
    pub fn description(&self) -> &str {
        if !self.generic_name.is_empty() {
            &self.generic_name
        } else {
            &self.comment
        }
    }

    /// Converts this desktop application into a [`MenuItem`] placed under `"apps"`.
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
            order,
        }
    }
}

/// Open compositor window entry mapped from [`WindowSummary`] for launcher browsing and search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWindowEntry {
    /// Stable compositor window ID.
    pub window_id: u64,
    /// Application identifier (`app_id` or X11 class).
    pub app_id: String,
    /// Current window title.
    pub title: String,
    /// 1-based workspace ID hosting this window.
    pub workspace_id: u32,
    /// Whether this window currently holds focus.
    pub focused: bool,
    /// Whether this window is floating.
    pub floating: bool,
    /// Whether this window is fullscreen.
    pub fullscreen: bool,
}

impl OpenWindowEntry {
    /// Stable launcher row ID for this window (`"window.<id>"`).
    #[must_use]
    pub fn item_id(&self) -> String {
        format!("window.{}", self.window_id)
    }

    /// Primary display label (window title, falling back to `app_id` or `"Window <id>"`).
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

    /// Compact metadata subtitle (e.g. `"Workspace 2 · foot"`).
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
}

impl From<&WindowSummary> for OpenWindowEntry {
    fn from(summary: &WindowSummary) -> Self {
        Self {
            window_id: summary.id,
            app_id: summary.app_id.clone(),
            title: summary.title.clone(),
            workspace_id: summary.workspace_id,
            focused: summary.focused,
            floating: summary.floating,
            fullscreen: summary.fullscreen,
        }
    }
}

impl From<WindowSummary> for OpenWindowEntry {
    fn from(summary: WindowSummary) -> Self {
        Self::from(&summary)
    }
}

/// A recently used local file or folder loaded from XDG `recently-used.xbel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFile {
    /// Absolute local filesystem path.
    pub path: PathBuf,
    /// File or directory basename.
    pub name: String,
    /// Parent directory formatted with `~/` home contraction.
    pub parent_display: String,
    /// Whether the path refers to a directory.
    pub is_dir: bool,
    /// Last-modified/visited Unix timestamp in whole seconds.
    pub modified_unix: i64,
    /// Compact human-readable relative age (`just now`, `12 min ago`, `yesterday`, ...).
    pub relative_time: String,
}

impl RecentFile {
    /// Stable launcher row ID for this recent file.
    #[must_use]
    pub fn item_id(&self) -> String {
        format!("recent.{}", self.path.display())
    }

    /// Formatted metadata line (`12 min ago · ~/work/reviews`).
    #[must_use]
    pub fn subtitle(&self) -> String {
        if self.parent_display.is_empty() {
            self.relative_time.clone()
        } else {
            format!("{} · {}", self.relative_time, self.parent_display)
        }
    }
}

/// Normalized node inside [`MenuTree`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItem {
    /// Unique dotted item ID (e.g. `"appearance.themes"`, `"apps.foot"`).
    pub id: String,
    /// Parent container ID (`"root"` for top-level entries).
    pub parent: String,
    /// Structural item category.
    pub kind: MenuKind,
    /// Optional runtime badge for desktop apps.
    pub badge: AppBadge,
    /// Vector icon slug used by `kylver-kit`.
    pub icon: String,
    /// Raw desktop icon name or path (`Icon=`).
    pub app_icon: String,
    /// Resolved icon asset path on disk, if available.
    pub icon_path: Option<PathBuf>,
    /// Desktop application ID when `kind == MenuKind::App`.
    pub app_id: String,
    /// Primary display label.
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    /// Optional submenu header title (defaults to `label` when empty).
    pub title: String,
    /// Target container ID when `kind == MenuKind::Link`.
    pub target: String,
    /// Short secondary description.
    pub description: String,
    /// Typed action triggered on activation.
    pub action_kind: LauncherActionKind,
    /// Additional route aliases and search keywords.
    pub aliases: Vec<String>,
    /// Extra search tokens (e.g. desktop categories).
    pub search_terms: Vec<String>,
    /// Declaration order index for deterministic tie-breaking.
    pub order: usize,
}

impl MenuItem {
    /// Returns the submenu target ID when opening this row as a container.
    #[must_use]
    pub fn open_target(&self) -> &str {
        if self.kind == MenuKind::Link && !self.target.is_empty() {
            &self.target
        } else {
            &self.id
        }
    }

    /// Returns `true` if selecting this item drills into a submenu container.
    #[must_use]
    pub const fn is_container(&self) -> bool {
        matches!(self.kind, MenuKind::Menu | MenuKind::Link)
    }

    /// Header title when this item is the active submenu.
    #[must_use]
    pub fn header_title(&self) -> &str {
        if self.title.is_empty() {
            &self.label
        } else {
            &self.title
        }
    }
}

/// Canonical `item_id` prefix for inline calculator [`DisplayRow`] results.
pub const CALCULATOR_ITEM_ID_PREFIX: &str = "calc.";

/// Logical section a rendered launcher row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowSection {
    /// Pinned favorite surfaced at the top of the home view.
    Pinned,
    /// Inline calculator evaluation result.
    Calculator,
    /// Command-runner (`>` prefix) match, completion, or history entry.
    Command,
    /// Installed application match or listing.
    Apps,
    /// Open compositor window match or listing.
    Windows,
    /// Recently used local file match or listing.
    Recent,
    /// Direct child of the active menu.
    Main,
    /// Nested descendant matched during search.
    Drilldown,
    /// Dynamic or Luau extension provider result.
    Extension,
}

/// View-ready row produced from the launcher state, pins, and active search query.
///
/// Inline calculator results keep `DisplayRow` compact and `Eq` by using the
/// [`CALCULATOR_ITEM_ID_PREFIX`] (`"calc."`) convention:
/// - `label`: formatted primary value (e.g. `"42"`, `"0xFF"`, `"62.137 mi"`)
/// - `detail`: normalized input expression (e.g. `"6 * 7"`)
/// - `path`: optional alternate representations (e.g. `"HEX 0x2A · BIN 0b101010"`)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRow {
    /// Stable identifier of the [`SearchProvider`](crate::launcher::SearchProvider) that produced this row.
    pub provider_id: String,
    /// Unique identifier for selection, pinning, and activation.
    pub item_id: String,
    /// Item kind.
    pub kind: MenuKind,
    /// Optional runtime badge (`TUI` / `web app`).
    pub badge: AppBadge,
    /// Vector icon slug.
    pub icon: String,
    /// Raw desktop icon name or path.
    pub app_icon: String,
    /// Resolved filesystem icon path, if available.
    pub icon_path: Option<PathBuf>,
    /// Desktop application ID or window `app_id`.
    pub app_id: String,
    /// Primary display label.
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    /// Target submenu ID when this row opens a container.
    pub target: String,
    /// Secondary metadata or breadcrumb detail.
    pub detail: String,
    /// Full `A › B › C` menu breadcrumb path (or alternate encodings for calculator rows).
    pub path: String,
    /// Number of direct children when this row is a submenu container.
    pub child_count: usize,
    /// Typed action executed when this row is activated.
    pub action_kind: LauncherActionKind,
    /// Whether this item is currently pinned.
    pub pinned: bool,
    /// Search rank score (lower is better).
    pub score: i64,
    /// Logical display section.
    pub section: RowSection,
    pub match_ranges: Vec<(usize, usize)>,
    pub detail_match_ranges: Vec<(usize, usize)>,
    pub last_launched: Option<u64>,
}

impl DisplayRow {
    /// Returns `true` when this row represents an inline calculator result.
    #[must_use]
    pub fn is_calculator_result(&self) -> bool {
        self.kind == MenuKind::Calculator || self.item_id.starts_with(CALCULATOR_ITEM_ID_PREFIX)
    }
}

/// Ordered launcher menu tree preserving exact declaration order of inserted items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuTree {
    /// Map from item ID to [`MenuItem`].
    pub items: HashMap<String, MenuItem>,
    /// Insertion order of item IDs.
    pub order: Vec<String>,
}

impl MenuTree {
    /// Creates an empty [`MenuTree`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a [`MenuItem`], recording its ID in `order` if new.
    pub fn insert(&mut self, item: MenuItem) {
        let id = item.id.clone();
        if !self.items.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.items.insert(id, item);
    }

    /// Looks up a menu item by ID.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&MenuItem> {
        self.items.get(id)
    }

    /// Resolves a route string or JSON payload against this tree.
    #[must_use]
    pub fn resolve_route(&self, route: &str) -> crate::launcher::routes::ResolvedRoute {
        crate::launcher::routes::resolve_route(self, route)
    }

    /// Returns the ancestor chain from the top-level submenu below `root` down to `id` (inclusive).
    /// Returns an empty vector for `"root"` or unknown IDs.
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

    /// Returns nesting depth below `root`.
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

    /// Returns the `A › B › C` breadcrumb path for an item.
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

    /// Returns the parent's breadcrumb path, or empty for top-level items.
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

    /// Returns `true` if `id` is a strict descendant of `ancestor_id`.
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

    /// Counts direct children of `parent_id`.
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
