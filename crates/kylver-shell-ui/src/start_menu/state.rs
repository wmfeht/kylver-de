// SPDX-License-Identifier: MIT

//! Reactive state, navigation, keyboard handling, command routing, and action dispatch for
//! Kylver's native Rune Start Menu launcher.

use std::sync::atomic::{AtomicBool, Ordering};

use kylver_kit::fonts::ShellFonts;
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::ScrollBar;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, DisplayRow, LauncherActionKind, LauncherProviderDiagnostics,
    LauncherSnapshot, MenuKind, PowerActionKind, ProviderConflictDiagnostic, ProviderRegistry,
    RecentFile, RecentFilesStatus, RemovedPin, ResolvedRoute,
};
use kylver_services::{
    LauncherConfig, PowerConfirmPolicy, ServiceSlice, SessionPowerAction, SliceRevisions,
    ThemePaletteSummary,
};
use kylver_shell_core::{
    DEFAULT_LAUNCHER_PANEL_ID, KeyboardMode, PanelBlurRect, ShellAction, SurfaceSpec,
};
use rune::{PointerPress, TextEdit, Tx};

mod actions;
mod activation;
mod async_search;
mod commands;
mod context_menu;
mod context_sync;
mod customize;
mod filtering;
mod geometry;
mod guidance;
mod history;
mod home;
mod key_nav;
mod launch_recovery;
mod paging;
mod pointer;
mod routes;
mod search_grouping;
mod selection;
mod shelf_drag;
mod shortcuts;

pub use async_search::SharedPendingRegistry;
pub use commands::CommandCall;
#[cfg(test)]
pub(crate) use customize::AppOverrideResultPayload;
pub use customize::{
    CUSTOMIZE_CANCEL_BUTTON_KEY, CUSTOMIZE_CLEAR_BUTTON_KEY, CUSTOMIZE_COLOR_APPLY_KEY,
    CUSTOMIZE_COLOR_CANCEL_KEY, CUSTOMIZE_COLOR_CUSTOM_KEY, CUSTOMIZE_COLOR_DEFAULT_KEY,
    CUSTOMIZE_COLOR_RESET_KEY, CUSTOMIZE_DIALOG_KEY, CUSTOMIZE_DONE_BUTTON_KEY,
    CUSTOMIZE_EMOJI_BUTTON_KEY, CUSTOMIZE_EMOJI_QUERY_KEY, CUSTOMIZE_HEX_FIELD_KEY,
    CUSTOMIZE_ICON_CHOICES, CUSTOMIZE_ICON_DEFAULT_KEY, CUSTOMIZE_NAME_FIELD_KEY,
    CUSTOMIZE_NAME_RESET_KEY, CustomizeDialogState, CustomizeInputField, CustomizeOrigin,
    CustomizeSaveState, GLYPH_GRID_COLUMNS, customize_color_preset_key, customize_emoji_choice_key,
    customize_icon_choice_key,
};
pub use filtering::ProviderResultBatch;
pub use geometry::{PANEL_BOTTOM_MARGIN, PanelAnchor, PanelWidth, ShelfMetrics};
pub use shelf_drag::{ActiveShelfDrag, PinShelfDragState, SHELF_DRAG_ACTIVATE_THRESHOLD_PX};

pub(crate) use actions::RowActionVerb;
pub(crate) use context_menu::is_pinnable_kind;
pub(crate) use guidance::{
    DisabledProvider, NoticeCopy, recent_notice_copy, recent_scoped_empty_copy,
    windows_disabled_copy,
};
use home::augment_menu_tree;
pub use home::{ReorderRequest, ShelfDragFinish};
pub use launch_recovery::{LaunchAttempt, LaunchRecoveryState, LaunchTarget};
#[cfg(test)]
pub(crate) use paging::{ListMetrics, PageDirection, PageQuery, PageRequest, visible_page_step};
pub(crate) use shortcuts::{
    PIN_SHORTCUT_MODIFIER, PinShortcutRange, default_launcher_shortcut, format_pin_shortcut,
    pin_shortcut_range, resolve_launcher_shortcut,
};
pub use shortcuts::{digit_to_pin_index, physical_digit_to_pin_index};

/// Canonical `kylver_shell_panel_v1` panel identifier for the Start Menu launcher.
pub const START_MENU_ID: &str = DEFAULT_LAUNCHER_PANEL_ID;

/// Reactive [`ServiceSlice`] subscriptions for the Start Menu.
///
/// Explicitly excludes [`ServiceSlice::Clock`] so a hidden launcher never wakes on clock ticks.
pub const START_MENU_SLICES: &[ServiceSlice] = &[
    ServiceSlice::Launcher,
    ServiceSlice::Compositor,
    ServiceSlice::Theme,
    ServiceSlice::Config,
];

pub const SHELF_WIDTH: f32 = 744.0;
pub const SHELF_ONE_ROW_HEIGHT: f32 = 210.0;
pub const SHELF_TWO_ROW_HEIGHT: f32 = 304.0;
pub const SHELF_COLUMNS: usize = 5;
pub const MAX_SHELF_SLOTS: usize = kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS;
pub const SHELF_HEADER_HEIGHT: f32 = 52.0;
pub const SHELF_TOP_INSET: f32 = 14.0;
pub const SHELF_TILE_HEIGHT: f32 = 86.0;
pub const SHELF_BOTTOM_INSET: f32 = 14.0;
pub const SHELF_FOOTER_HEIGHT: f32 = 40.0;
pub const SHELF_INSET_X: f32 = 16.0;
pub const SHELF_GAP: f32 = 8.0;
pub const SEARCH_ROW_HEIGHT: f32 = 32.0;
pub const SEARCH_ROW_GAP: f32 = 2.0;
pub const SEARCH_MIN_VISIBLE_ROWS: usize = 4;
pub const SEARCH_MAX_VISIBLE_ROWS: usize = 8;
pub const BROWSE_TARGET_HEIGHT: f32 = 460.0;

/// Logical width of the centered launcher panel.
pub const OMACAST_WIDTH: f32 = SHELF_WIDTH;
/// Logical height of the two-row launcher shelf panel.
pub const OMACAST_HEIGHT: f32 = SHELF_TWO_ROW_HEIGHT;
/// Minimum logical panel width required for standard layout.
pub const COMPACT_WIDTH_THRESHOLD: f32 = 520.0;

pub const ALL_APPS_BUTTON_KEY: &str = "startmenu-all-apps-btn";
pub const SHELF_CONTAINER_KEY: &str = "startmenu-pin-shelf";

/// Stable Rune element key for the search query input field.
pub const QUERY_FIELD_KEY: &str = "startmenu-query";
/// Stable Rune element key for the Home left-column scrollable menu viewport.
pub const MENU_VIEWPORT_KEY: &str = "startmenu-menu-list";
/// Stable Rune element key for the Home right-column scrollable pinned list viewport.
pub const PINNED_VIEWPORT_KEY: &str = "startmenu-pinned-grid";
/// Stable Rune element key for the Browse / Search full-width scrollable list viewport.
pub const LIST_VIEWPORT_KEY: &str = "startmenu-list";
pub const SETTINGS_BUTTON_KEY: &str = "startmenu-settings-btn";
/// Stable Rune element key for the footer Lock shortcut button.
pub const LOCK_BUTTON_KEY: &str = "startmenu-lock-btn";
pub const SUSPEND_BUTTON_KEY: &str = "startmenu-suspend-btn";
pub const LOGOUT_BUTTON_KEY: &str = "startmenu-logout-btn";
pub const REBOOT_BUTTON_KEY: &str = "startmenu-reboot-btn";
pub const SHUTDOWN_BUTTON_KEY: &str = "startmenu-shutdown-btn";

/// Synthetic collapsible folder identifier for Recent Files in the Home left column.
pub const RECENT_FOLDER_ID: &str = "__recent__";
/// Synthetic guidance row identifier shown when expanded Recent Files has no entries.
pub const RECENT_NOTICE_ID: &str = "__recent_notice__";
/// Synthetic menu item identifier for the `Reload Theme` action under `appearance`.
pub use kylver_services::launcher::RELOAD_THEME_ITEM_ID;

/// Number of rows stepped by `PageUp` / `PageDown`.
pub const PAGE_STEP: isize = 6;

#[must_use]
pub const fn panel_size() -> (f32, f32) {
    (SHELF_WIDTH, SHELF_ONE_ROW_HEIGHT)
}

#[must_use]
pub fn shelf_row_count(pin_count: usize) -> usize {
    ShelfMetrics::new(pin_count, 1.0).row_count()
}

#[must_use]
pub fn shelf_tile_height_for_scale(font_scale: f32) -> f32 {
    ShelfMetrics::new(0, font_scale).tile_height()
}

#[must_use]
pub fn shelf_panel_height_for_scale(pin_count: usize, font_scale: f32) -> f32 {
    ShelfMetrics::new(pin_count, font_scale).panel_height()
}

#[must_use]
pub fn shelf_panel_height(pin_count: usize) -> f32 {
    shelf_panel_height_for_scale(pin_count, 1.0)
}

#[must_use]
pub fn panel_anchor_top(viewport_h: f32, top_inset: f32) -> f32 {
    PanelAnchor::new(viewport_h, top_inset).top()
}

#[must_use]
pub fn max_panel_height_for_viewport(viewport_h: f32, top_inset: f32) -> f32 {
    PanelAnchor::new(viewport_h, top_inset).max_height()
}

#[must_use]
pub fn effective_panel_width(viewport_w: f32) -> f32 {
    PanelWidth(viewport_w).effective()
}

#[must_use]
pub fn is_compact_width(viewport_w: f32) -> bool {
    PanelWidth(viewport_w).is_compact()
}

/// Active Start Menu body mode when the search query is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// Five-column pin shelf with up to ten `Ctrl+1..0` quick-launch slots.
    Home,
    /// Full-width submenu / category browser with clickable breadcrumb navigation.
    Browse {
        /// Active route identifier (`"apps"`, `"windows"`, `"recent"`, `"appearance.themes"`,
        /// `"session"`, etc.).
        route: String,
        /// Human-readable breadcrumb trail below Home (e.g. `["Appearance", "Themes"]`).
        breadcrumbs: Vec<String>,
    },
}

/// Which column holds keyboard focus inside [`ViewMode::Home`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomeFocus {
    /// Left Menu/Apps/Recent tree column.
    #[default]
    Menu,
    /// Right Pinned quick-launch grid column.
    Pinned,
}

/// Discriminates native menu tree entries from the inline collapsible Recent folder rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRowKind {
    /// Standard [`kylver_services::launcher::MenuTree`] item or submenu container.
    Menu,
    /// Collapsible `Recent` folder header row in the Home left column.
    RecentFolder,
    /// Expanded recent file leaf rendered inside the collapsible `Recent` folder.
    RecentFile(RecentFile),
    /// Guidance row shown inside the expanded `Recent` folder when no entries are available.
    RecentNotice(RecentFilesStatus),
}

/// View-ready row displayed in the Home left-column menu tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    /// Stable item identifier.
    pub item_id: String,
    /// Parent container ID.
    pub parent_id: String,
    /// Submenu target ID when `is_folder == true`.
    pub target: String,
    /// Structural row flavor (menu node, collapsible Recent folder, or Recent file).
    pub row_kind: TreeRowKind,
    /// Launcher item kind.
    pub kind: MenuKind,
    /// Optional runtime badge (`TUI` / `WEB`).
    pub badge: AppBadge,
    /// Semantic icon identifier from the menu tree.
    pub icon: String,
    /// Desktop application ID (when applicable).
    pub app_id: String,
    /// Primary display label.
    pub label: String,
    /// Secondary subtitle/description.
    pub description: String,
    /// Typed action triggered on activation.
    pub action_kind: LauncherActionKind,
    /// `true` when this row drills into a folder/submenu.
    pub is_folder: bool,
    /// Number of direct children shown as a subtle count indicator.
    pub child_count: usize,
    /// `true` when this item is currently pinned.
    pub pinned: bool,
    /// `true` when this row represents the currently active theme preset.
    pub active_theme: bool,
    /// Optional 15-color palette preview for `SwitchTheme` rows.
    pub theme_palette: Option<ThemePaletteSummary>,
}

/// View-ready tile displayed in the Home right-column pinned quick-launch grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedTile {
    /// Stable item identifier (e.g. `"apps.foot"`).
    pub item_id: String,
    /// Primary tile label.
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    /// Launcher item kind.
    pub kind: MenuKind,
    /// Optional runtime badge (`TUI` / `WEB`).
    pub badge: AppBadge,
    /// Semantic icon identifier from the menu tree.
    pub icon: String,
    /// Desktop application ID.
    pub app_id: String,
    /// Submenu target ID when `kind` is a container.
    pub target: String,
    /// Secondary detail shown in the pinned preview strip.
    pub detail: String,
    /// Typed action triggered on activation.
    pub action_kind: LauncherActionKind,
    /// Single-digit `Ctrl+1..0` shortcut badge for the ten active shelf slots.
    pub shortcut: Option<&'static str>,
}

/// Section grouping for full-width ranked search results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SearchSection {
    /// Inline calculator evaluation result.
    Calculator,
    /// Exclusive `>` command runner entry, history item, or `$PATH` completion.
    Command,
    /// Top globally ranked matches promoted ahead of grouped remainder sections.
    BestMatches,
    /// Pinned favorite matching the active query.
    Pinned,
    /// Open compositor window matching the active query.
    Windows,
    /// Installed desktop application matching the active query.
    Apps,
    /// Recently opened file or folder matching the active query.
    Recent,
    /// Built-in Kylver system menu action, submenu, or theme preset.
    System,
}

impl SearchSection {
    /// Uppercase section heading rendered above each search group.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Calculator => "CALCULATOR",
            Self::Command => "RUN A PROGRAM",
            Self::BestMatches => "BEST MATCHES",
            Self::Pinned => "PINNED",
            Self::Windows => "OPEN WINDOWS",
            Self::Apps => "APPLICATIONS",
            Self::Recent => "RECENT",
            Self::System => "SYSTEM",
        }
    }
}

/// Ranked search result paired with its visual [`SearchSection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRow {
    /// Section header group this row belongs to.
    pub section: SearchSection,
    /// Underlying [`DisplayRow`] from `kylver-services::launcher`.
    pub row: DisplayRow,
}

/// Origin of an open right-click context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuOrigin {
    /// Triggered on a row in the Home left tree, Browse list, or Search list.
    MenuItem,
    /// Triggered on a tile inside the Home right-column Pinned grid.
    PinnedTile {
        /// Zero-based tile index inside [`StartMenuState::pinned_tiles`].
        index: usize,
    },
}

/// Active right-click context menu state (`Pin to Start` / `Unpin from Start`).
#[derive(Clone, Debug)]
pub struct ContextMenuState {
    /// Target launcher item ID.
    pub item_id: String,
    /// Human-readable item label.
    pub label: String,
    /// Whether the target is a submenu container.
    pub is_container: bool,
    /// Where the context menu was opened.
    pub origin: ContextMenuOrigin,
    /// Pointer press anchor used by `rune_kit::context_menu`.
    pub point: PointerPress,
}

pub struct FooterPowerAction {
    pub key: &'static str,
    pub label: &'static str,
    pub tooltip: &'static str,
    pub kind: PowerActionKind,
    pub danger: bool,
}

pub const FOOTER_POWER_ACTIONS: &[FooterPowerAction] = &[
    FooterPowerAction {
        key: LOCK_BUTTON_KEY,
        label: "Lock",
        tooltip: "Lock the active desktop session",
        kind: PowerActionKind::Lock,
        danger: false,
    },
    FooterPowerAction {
        key: SUSPEND_BUTTON_KEY,
        label: "Suspend",
        tooltip: "Put the machine into sleep state",
        kind: PowerActionKind::Suspend,
        danger: false,
    },
    FooterPowerAction {
        key: LOGOUT_BUTTON_KEY,
        label: "Log Out",
        tooltip: "Exit the current Kylver session",
        kind: PowerActionKind::Logout,
        danger: false,
    },
    FooterPowerAction {
        key: REBOOT_BUTTON_KEY,
        label: "Reboot",
        tooltip: "Restart the machine",
        kind: PowerActionKind::Reboot,
        danger: false,
    },
    FooterPowerAction {
        key: SHUTDOWN_BUTTON_KEY,
        label: "Shut Down",
        tooltip: "Power off the machine",
        kind: PowerActionKind::Shutdown,
        danger: true,
    },
];

/// Converts a launcher [`PowerActionKind`] into the canonical [`SessionPowerAction`].
#[must_use]
pub const fn session_power_action_for(action: PowerActionKind) -> SessionPowerAction {
    match action {
        PowerActionKind::Lock => SessionPowerAction::Lock,
        PowerActionKind::Logout => SessionPowerAction::Logout,
        PowerActionKind::Suspend => SessionPowerAction::Suspend,
        PowerActionKind::Reboot => SessionPowerAction::Reboot,
        PowerActionKind::Shutdown => SessionPowerAction::Shutdown,
    }
}

pub const COPY_RETRY_BUTTON_KEY: &str = "startmenu-copy-retry";
pub const LAUNCH_EDIT_BUTTON_KEY: &str = "startmenu-launch-edit";
pub const LAUNCH_RETRY_BUTTON_KEY: &str = "startmenu-launch-retry";
pub const LAUNCH_REMOVE_RECENT_BUTTON_KEY: &str = "startmenu-launch-remove-recent";
pub const UNPIN_UNDO_BUTTON_KEY: &str = "startmenu-unpin-undo";
pub const BROWSE_APPS_EMPTY_KEY: &str = "startmenu-browse-apps-btn";

#[derive(Clone, Debug)]
struct PendingPinMutation {
    seq: u64,
    before: kylver_services::PinStore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoablePin {
    pub removed: RemovedPin,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClipboardCopyState {
    #[default]
    Idle,
    Pending {
        text: String,
        feedback: String,
    },
    Failed {
        text: String,
        feedback: String,
        error: String,
    },
}

/// Complete reactive state owned by Kylver's Rune Start Menu runtime.
pub struct StartMenuState {
    /// Resolved Kylver visual tokens and `rune_kit::Kit`.
    pub look: KylverLook,
    /// Active theme slug (highlighted with a checkmark inside the Themes browser).
    pub active_theme_name: String,
    /// Snapshot of installed apps, open windows, recent files, pins, and menu tree.
    pub launcher: LauncherSnapshot,
    /// Ordered pluggable search provider registry (calculator, `>` command runner, apps, windows,
    /// recent files, and future extensions).
    pub provider_registry: ProviderRegistry,
    /// Launcher layout and provider preferences (`StartMenu` vs `Omacast`, `max_recent`, etc.).
    pub config: LauncherConfig,
    power_confirm_overrides: Vec<(String, bool)>,
    /// Automatically computed top inset derived from a top-docked status bar (`0.0` otherwise).
    pub bar_top_inset: f32,
    viewport_size: Option<(f32, f32)>,
    runtime_extras: LauncherRuntimeExtras,
    /// Whether the Start Menu panel is currently visible.
    pub visible: bool,

    /// Current primary body mode when the search query is empty.
    pub mode: ViewMode,
    /// Focused column when in [`ViewMode::Home`].
    pub home_focus: HomeFocus,
    /// Active menu ID (`"root"`, `"apps"`, `"windows"`, `"recent"`, `"appearance.themes"`, etc.).
    pub active_menu: String,
    /// Parent route stack for `Browse` breadcrumb back-navigation.
    pub nav_stack: Vec<String>,
    /// Live Rune text-input model driving automatic full-width ranked search.
    pub query: TextEdit,

    /// Current folder displayed in the Home left column (`"root"` or a submenu ID).
    pub menu_folder: String,
    /// Folder navigation stack `(parent_folder, entered_item_id)` inside the Home left column.
    pub menu_stack: Vec<(String, String)>,
    /// Whether the inline `Recent` folder is expanded inside the Home left column.
    pub recent_expanded: bool,
    /// Rendered rows in the Home left column.
    pub tree_rows: Vec<TreeRow>,
    /// Selected row index in [`Self::tree_rows`].
    pub tree_selected: usize,

    /// Rendered tiles in the Home right-column pinned grid.
    pub pinned_tiles: Vec<PinnedTile>,
    /// Selected tile index in [`Self::pinned_tiles`].
    pub pinned_selected: usize,
    /// Effective global chord label for toggling the launcher (`launcher_toggle`).
    pub launcher_shortcut: Option<String>,

    /// Rendered rows when in [`ViewMode::Browse`].
    pub browse_rows: Vec<DisplayRow>,
    /// Selected row index in [`Self::browse_rows`].
    pub browse_selected: usize,

    /// Rendered sectioned rows when [`Self::is_searching`] is `true`.
    pub search_rows: Vec<SearchRow>,
    /// Selected row index in [`Self::search_rows`].
    pub search_selected: usize,

    /// Active right-click context menu, if any.
    pub context_menu: Option<ContextMenuState>,
    pub customize: Option<CustomizeDialogState>,
    customize_generation: u64,
    /// Transient footer feedback message (e.g. `"Pinned Foot"`, `"Applied theme tokyo-night"`).
    pub status_hint: Option<String>,
    pub copy_state: ClipboardCopyState,
    pub launch_state: LaunchRecoveryState,
    pub last_removed_pin: Option<UndoablePin>,
    /// Canonical route key of the active route (used by `toggle` to decide close vs switch).
    pub active_route_key: Option<String>,

    /// Scrollbar handle for the Home left menu tree.
    pub menu_bar: ScrollBar,
    /// Scrollbar handle for the Home right pinned grid.
    pub pinned_bar: ScrollBar,
    /// Scrollbar handle for the Browse and Search full-width lists.
    pub list_bar: ScrollBar,
    pub(crate) pinned_metrics: paging::ListMetrics,
    pub edit_pins: bool,
    pub shelf_drag: shelf_drag::PinShelfDragState,
    pub query_generation: u64,
    pub now_override: Option<u64>,
    pin_mutation_seq: u64,
    last_host_pin_seq: u64,
    pending_pin_mutations: std::collections::VecDeque<PendingPinMutation>,

    pending_actions: Vec<ShellAction>,
    pending_reveal_pin: Option<String>,
    selection_missing: selection::PaneInvalidation,
    return_stack: Vec<history::NavOrigin>,
    menu_scroll_stack: Vec<f32>,
    recent_origin_scroll_y: Option<f32>,
    context_menu_origin: Option<history::ContextReturnOrigin>,
    last_pointer_pos: Option<(f32, f32)>,
    keyboard_selection: bool,
    last_slices: Option<SliceRevisions>,
    last_history_rev: u64,
    shell_fonts: Option<ShellFonts>,
    has_rendered_since_show: AtomicBool,
}

impl Default for StartMenuState {
    fn default() -> Self {
        Self::new(
            KylverLook::default(),
            LauncherSnapshot::offline(),
            LauncherConfig::default(),
        )
    }
}

#[derive(Default)]
struct LauncherRuntimeExtras {
    provider_diagnostics: LauncherProviderDiagnostics,
    last_reported_diagnostics: LauncherProviderDiagnostics,
    anchored_top: Option<(f32, f32, f32)>,
    async_search: Option<async_search::AsyncSearchWorker>,
    pending_registry: Option<SharedPendingRegistry>,
    launcher_arc: Option<std::sync::Arc<LauncherSnapshot>>,
    registry_arc: Option<std::sync::Arc<ProviderRegistry>>,
    async_dispatcher: Option<kylver_shell_core::ShellDispatcher>,
    search_rows_gen: Option<(u64, u64)>,
}

fn initial_route_key() -> String {
    ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root).canonical_route_key()
}

impl StartMenuState {
    /// Creates a new [`StartMenuState`] from explicit [`KylverLook`], [`LauncherSnapshot`], and
    /// [`LauncherConfig`] values.
    #[must_use]
    pub fn new(look: KylverLook, mut launcher: LauncherSnapshot, config: LauncherConfig) -> Self {
        let active_theme_name = look.name.clone();
        launcher.apply_app_overrides();
        augment_menu_tree(&mut launcher.menu_tree);
        let mut state = Self::empty_with(look, active_theme_name, launcher, config.normalized());
        state.last_history_rev = state.launcher.launcher_history.revision();
        state.rebuild_all();
        state
    }

    fn default_scrollbars() -> (ScrollBar, ScrollBar, ScrollBar) {
        (
            ScrollBar::always(),
            ScrollBar::always(),
            ScrollBar::always(),
        )
    }

    fn empty_with(
        look: KylverLook,
        active_theme_name: String,
        launcher: LauncherSnapshot,
        config: LauncherConfig,
    ) -> Self {
        let (menu_bar, pinned_bar, list_bar) = Self::default_scrollbars();
        Self {
            look,
            active_theme_name,
            launcher,
            provider_registry: ProviderRegistry::default_built_in(),
            config,
            power_confirm_overrides: Vec::new(),
            bar_top_inset: 0.0,
            viewport_size: None,
            runtime_extras: LauncherRuntimeExtras::default(),
            visible: false,
            mode: ViewMode::Home,
            home_focus: HomeFocus::Pinned,
            active_menu: "root".to_owned(),
            nav_stack: Vec::new(),
            query: TextEdit::new(""),
            menu_folder: "root".to_owned(),
            menu_stack: Vec::new(),
            recent_expanded: false,
            tree_rows: Vec::new(),
            tree_selected: 0,
            pinned_tiles: Vec::new(),
            pinned_selected: 0,
            launcher_shortcut: default_launcher_shortcut(),
            browse_rows: Vec::new(),
            browse_selected: 0,
            search_rows: Vec::new(),
            search_selected: 0,
            context_menu: None,
            customize: None,
            customize_generation: 0,
            status_hint: None,
            copy_state: ClipboardCopyState::Idle,
            launch_state: LaunchRecoveryState::Idle,
            last_removed_pin: None,
            active_route_key: Some(initial_route_key()),
            menu_bar,
            pinned_bar,
            list_bar,
            pinned_metrics: Default::default(),
            edit_pins: false,
            shelf_drag: Default::default(),
            query_generation: 0,
            now_override: None,
            pin_mutation_seq: 0,
            last_host_pin_seq: 0,
            pending_pin_mutations: Default::default(),
            pending_actions: Vec::new(),
            pending_reveal_pin: None,
            selection_missing: Default::default(),
            return_stack: Vec::new(),
            menu_scroll_stack: Vec::new(),
            recent_origin_scroll_y: None,
            context_menu_origin: None,
            last_pointer_pos: None,
            keyboard_selection: false,
            last_slices: None,
            last_history_rev: 0,
            shell_fonts: None,
            has_rendered_since_show: AtomicBool::new(false),
        }
    }

    #[must_use]
    pub fn power_confirm_policy(&self) -> PowerConfirmPolicy {
        PowerConfirmPolicy::from_launcher_and_overrides(
            self.config.confirm_power_actions,
            &self.power_confirm_overrides,
        )
    }

    #[must_use]
    pub fn confirm_power_actions_enabled(&self) -> bool {
        self.power_confirm_policy().enabled
    }

    fn initial_open_height(&self) -> f32 {
        let scale = self.look.font_scale();
        let conflict_h = if self.active_conflict_banner().is_some() {
            (48.0 * scale).round()
        } else {
            0.0
        };
        match self.mode {
            ViewMode::Home => {
                shelf_panel_height_for_scale(self.pinned_tiles.len(), scale) + conflict_h
            }
            ViewMode::Browse { .. } => BROWSE_TARGET_HEIGHT + conflict_h,
        }
    }

    pub fn set_viewport(&mut self, logical_size: (f32, f32)) -> bool {
        let valid = |v: f32| v.is_finite() && v >= 1.0;
        if !valid(logical_size.0) || !valid(logical_size.1) {
            return false;
        }
        if self.viewport_size == Some(logical_size) {
            return false;
        }
        self.viewport_size = Some(logical_size);
        let inset = self.effective_top_inset();
        let top =
            PanelAnchor::new(logical_size.1, inset).top_for_height(self.initial_open_height());
        self.runtime_extras.anchored_top = Some((logical_size.1, inset, top));
        true
    }

    #[must_use]
    pub fn anchored_panel_top(&self, viewport_h: f32) -> f32 {
        let current = PanelAnchor::new(viewport_h, self.effective_top_inset());
        if let Some((saved_h, saved_inset, top)) = self.runtime_extras.anchored_top
            && PanelAnchor::new(saved_h, saved_inset).matches(current)
        {
            return top;
        }
        current.top_for_height(self.initial_open_height())
    }

    #[must_use]
    pub const fn provider_diagnostics(&self) -> &LauncherProviderDiagnostics {
        &self.runtime_extras.provider_diagnostics
    }

    #[must_use]
    pub fn active_conflict_banner(&self) -> Option<&ProviderConflictDiagnostic> {
        if self.is_searching()
            && let Some(conflict) = self
                .runtime_extras
                .provider_diagnostics
                .conflict_for_query(&self.query.text)
        {
            return Some(conflict);
        }
        self.runtime_extras.provider_diagnostics.conflicts.first()
    }

    #[must_use]
    pub fn viewport_width(&self) -> f32 {
        self.viewport_size.map_or(SHELF_WIDTH, |(w, _)| w)
    }

    #[must_use]
    pub fn viewport_height(&self) -> f32 {
        self.viewport_size.map_or(900.0, |(_, h)| h)
    }

    #[must_use]
    pub fn desired_panel_height(&self, viewport_h: f32) -> f32 {
        self.desired_panel_height_for_scale(viewport_h, self.look.font_scale())
    }

    #[must_use]
    pub fn desired_panel_height_for_scale(&self, viewport_h: f32, font_scale: f32) -> f32 {
        let anchor = self.anchored_panel_top(viewport_h);
        let max_h =
            PanelAnchor::new(viewport_h, self.effective_top_inset()).max_height_from(anchor);
        let scale = if font_scale.is_finite() {
            font_scale.max(1.0)
        } else {
            1.0
        };
        let conflict_h = if self.active_conflict_banner().is_some() {
            (48.0 * scale).round()
        } else {
            0.0
        };
        let target = if self.is_searching() {
            let home_h = shelf_panel_height_for_scale(self.pinned_tiles.len(), scale);
            let visible_rows = self.search_rows.len().min(SEARCH_MAX_VISIBLE_ROWS);
            let rows_h = if self.search_rows.is_empty() {
                shelf_tile_height_for_scale(scale) + 24.0
            } else {
                let row_h = (SEARCH_ROW_HEIGHT * scale).round();
                let calc_h = (72.0 * scale).round();
                let calc_extra = self
                    .search_rows
                    .iter()
                    .take(visible_rows)
                    .filter(|entry| entry.row.kind == MenuKind::Calculator)
                    .count() as f32
                    * (calc_h - row_h).max(0.0);
                let cmd_headers_h = search_grouping::command_section_headers_height(
                    &self.search_rows[..visible_rows],
                    scale,
                );
                visible_rows as f32 * row_h
                    + visible_rows.saturating_sub(1) as f32 * SEARCH_ROW_GAP
                    + calc_extra
                    + cmd_headers_h
                    + 16.0
            };
            let banner_h =
                if self.disabled_provider_notice().is_some() && !self.search_rows.is_empty() {
                    (46.0 * scale).round()
                } else {
                    0.0
                };
            let scope_header_h = if self.search_scope_route().is_some() {
                (32.0 * scale).round()
            } else {
                0.0
            };
            let header_h = (SHELF_HEADER_HEIGHT * scale).round();
            let footer_h = (SHELF_FOOTER_HEIGHT * scale).round();
            let natural_h =
                4.0 + header_h + conflict_h + banner_h + scope_header_h + rows_h + footer_h;
            natural_h.max(home_h + conflict_h)
        } else {
            match self.mode {
                ViewMode::Home => {
                    shelf_panel_height_for_scale(self.pinned_tiles.len(), scale) + conflict_h
                }
                ViewMode::Browse { .. } => BROWSE_TARGET_HEIGHT + conflict_h,
            }
        };
        target.min(max_h)
    }

    #[must_use]
    pub fn is_compact(&self) -> bool {
        is_compact_width(self.viewport_width())
    }

    /// Returns the dynamic [`KeyboardMode`] policy: [`KeyboardMode::Exclusive`] while visible and
    /// [`KeyboardMode::None`] while hidden.
    #[must_use]
    pub const fn keyboard_mode(&self) -> KeyboardMode {
        if self.visible {
            KeyboardMode::Exclusive
        } else {
            KeyboardMode::None
        }
    }

    /// Computes the dynamic [`PanelGlassSpec`] emitted on `commit_frame` from [`Self::look`].
    ///
    /// When transparency is disabled (`!t.enabled`), returns an opaque, zero-blur spec
    /// (`blur_px = 0`, `opacity_u8 = 255`) instead of falling back to hardcoded [`SurfaceSpec`]
    /// defaults.
    #[must_use]
    pub fn glass_spec(&self, _fallback: &SurfaceSpec) -> PanelGlassSpec {
        crate::panel_glass_spec_from_look(&self.look)
    }

    pub(crate) fn mark_frame_rendered(&self) {
        self.has_rendered_since_show.store(true, Ordering::Release);
    }

    pub(crate) fn blur_rect_for_look(
        &self,
        look: &KylverLook,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !self.has_rendered_since_show.load(Ordering::Acquire) {
            return None;
        }
        let radius = look.panel_corner_radius(crate::start_menu::view::radius_px(
            look,
            crate::start_menu::view::PANEL_RADIUS_BASE,
        ));
        crate::blur_rect_from_element(elements, |key| key == "startmenu-panel", radius)
    }

    #[must_use]
    pub fn blur_rect(
        &self,
        _fallback: &SurfaceSpec,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !self.visible {
            return None;
        }
        self.blur_rect_for_look(&self.look, elements)
    }

    /// Lifecycle hook invoked when the panel transitions from hidden to visible.
    pub fn on_show(&mut self) {
        self.visible = true;
        let vh = self.viewport_height();
        let inset = self.effective_top_inset();
        let top = PanelAnchor::new(vh, inset).top_for_height(self.initial_open_height());
        self.runtime_extras.anchored_top = Some((vh, inset, top));
        self.has_rendered_since_show.store(false, Ordering::Release);
        self.query.focused = true;
        self.clear_context_menu_raw();
        if !matches!(self.launch_state, LaunchRecoveryState::Failed { .. }) {
            self.clear_status_hint_preserving_pending_launch();
        }
        self.pending_reveal_pin = None;
        self.selection_missing.clear_all();
        self.reset_pointer_tracking();
        self.rebuild_all();
    }

    /// Lifecycle hook invoked when the panel transitions from visible to hidden.
    pub fn on_hide(&mut self) {
        self.visible = false;
        self.runtime_extras.anchored_top = None;
        self.has_rendered_since_show.store(false, Ordering::Release);
        self.query.focused = false;
        self.reset_hidden_state();
    }

    fn reset_hidden_state(&mut self) {
        self.clear_context_menu_raw();
        self.customize = None;
        self.edit_pins = false;
        self.shelf_drag.cancel();
        self.reset_pointer_tracking();
        self.query.clear();
        self.query_generation = self.query_generation.wrapping_add(1);
        self.clear_status_hint_preserving_pending_launch();
        self.pending_reveal_pin = None;
        self.selection_missing.clear_all();
        self.release_scrollbars();
        self.rebuild_all();
    }

    fn clear_status_hint_preserving_pending_launch(&mut self) {
        self.status_hint = None;
        self.copy_state = ClipboardCopyState::Idle;
        if !matches!(self.launch_state, LaunchRecoveryState::Pending(_)) {
            self.launch_state = LaunchRecoveryState::Idle;
        }
        self.last_removed_pin = None;
    }

    pub(crate) fn clear_status_hint(&mut self) {
        self.status_hint = None;
        self.copy_state = ClipboardCopyState::Idle;
        self.launch_state = LaunchRecoveryState::Idle;
        self.last_removed_pin = None;
    }

    pub(crate) fn set_status_hint(&mut self, hint: impl Into<String>) {
        self.status_hint = Some(hint.into());
        self.copy_state = ClipboardCopyState::Idle;
        self.launch_state = LaunchRecoveryState::Idle;
        self.last_removed_pin = None;
    }

    /// Releases scrollbar hover/drag state when hiding or switching modes.
    pub fn release_scrollbars(&self) {
        self.menu_bar.release();
        self.pinned_bar.release();
        self.list_bar.release();
    }

    /// Closes any open right-click context menu and restores the item that opened it.
    pub fn close_context_menu(&mut self) {
        self.close_context_menu_with_tx(None);
    }

    pub fn close_context_menu_with_tx(&mut self, tx: Option<&mut Tx>) {
        self.context_menu = None;
        if let Some(origin) = self.context_menu_origin.take() {
            self.restore_context_menu_origin(origin, tx);
        }
    }

    pub(super) fn clear_context_menu_raw(&mut self) {
        self.context_menu = None;
        self.context_menu_origin = None;
    }

    /// Opens the right-click context menu (`Pin to Start` / `Unpin from Start`) for `menu.item_id`.
    pub fn open_context_menu(&mut self, menu: ContextMenuState) {
        self.context_menu_origin =
            Some(self.capture_context_menu_origin(&menu.item_id, menu.origin));
        self.context_menu = Some(menu);
    }

    /// Dismisses the launcher, resets transient state, and emits [`ShellAction::HideLauncher`].
    pub fn dismiss(&mut self, tx: Option<&mut Tx>) {
        let _ = tx;
        self.visible = false;
        self.reset_hidden_state();
        self.queue_action(ShellAction::HideLauncher);
    }

    pub(crate) fn pinned_shortcut_range(&self) -> Option<PinShortcutRange> {
        pin_shortcut_range(&self.pinned_tiles)
    }

    /// Recomputes the Home tree rows, pinned grid tiles, browse rows, and search rows.
    pub fn rebuild_all(&mut self) {
        self.rebuild_tree_rows();
        self.rebuild_pinned_tiles();
        self.rebuild_browse_rows();
        self.rebuild_search_rows();
        self.clamp_selections();
        self.reconcile_context_menu();
    }
}

/// Computes a 2-letter uppercase monogram for an application or item label.
#[must_use]
pub fn monogram_for(label: &str) -> String {
    let mut words = label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    match (words.next(), words.next()) {
        (Some(a), Some(b)) => {
            let c1 = a.chars().next().unwrap_or('?');
            let c2 = b.chars().next().unwrap_or('?');
            format!("{}{}", c1.to_ascii_uppercase(), c2.to_ascii_uppercase())
        }
        (Some(a), None) => a.chars().take(2).map(|c| c.to_ascii_uppercase()).collect(),
        _ => "KY".to_owned(),
    }
}

/// Stable Rune element key for a Home left-column tree row.
#[must_use]
pub fn tree_row_key(item_id: &str) -> String {
    format!("startmenu-tree-{item_id}")
}

/// Stable Rune element key for a Home right-column pinned tile.
#[must_use]
pub fn pinned_tile_key(item_id: &str) -> String {
    format!("startmenu-pin-{item_id}")
}

#[must_use]
pub fn pin_grip_key(item_id: &str) -> String {
    format!("startmenu-pin-grip-{item_id}")
}

#[must_use]
pub fn pin_move_earlier_key(item_id: &str) -> String {
    format!("startmenu-pin-earlier-{item_id}")
}

#[must_use]
pub fn pin_move_later_key(item_id: &str) -> String {
    format!("startmenu-pin-later-{item_id}")
}

#[must_use]
pub fn pin_remove_key(item_id: &str) -> String {
    format!("startmenu-pin-remove-{item_id}")
}

/// Stable Rune element key for a Browse or Search list row at `index`.
#[must_use]
pub fn row_element_key(index: usize) -> String {
    format!("startmenu-row-{index}")
}

/// Stable Rune element key for an inline theme palette swatch preview container.
#[must_use]
pub fn theme_swatch_key(preset: &str) -> String {
    format!("startmenu-theme-swatch-{preset}")
}
