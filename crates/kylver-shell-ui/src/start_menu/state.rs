//! Reactive state, navigation, keyboard handling, command routing, and action dispatch for
//! Kylver's native Rune Start Menu launcher.

use std::path::Path;

use kylver_kit::fonts::{ShellFonts, shell_fonts};
use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::ScrollBar;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::launcher::actions::parse_exec_argv;
use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, DisplayRow, LauncherActionKind, LauncherSnapshot, MenuItem,
    MenuKind, MenuTree, OpenWindowEntry, PinEntry, PowerActionKind, ProviderRegistry, RecentFile,
    ResolvedRoute, RowSection, parse_command_runner_query,
};
use kylver_services::{
    BarPosition, LauncherConfig, LauncherLayout, PinnedLayout, ServiceSlice, SessionPowerAction,
    ShellSnapshot, SliceRevisions, ThemePaletteSummary,
};
use kylver_shell_core::{
    DEFAULT_LAUNCHER_PANEL_ID, KeyboardMode, ShellAction, ShellDispatcher, SurfaceContext,
    SurfaceSpec,
};
use rune::{Key, KeyEvent, PhysicalKeyCode, PointerPress, TextEdit, Tx};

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

/// Logical width of the classic two-column [`LauncherLayout::StartMenu`] panel.
pub const START_MENU_WIDTH: f32 = 780.0;
/// Logical height of the classic two-column [`LauncherLayout::StartMenu`] panel.
pub const START_MENU_HEIGHT: f32 = 760.0;
/// Logical width of the wider [`LauncherLayout::Omacast`] panel.
pub const OMACAST_WIDTH: f32 = 960.0;
/// Logical height of the wider [`LauncherLayout::Omacast`] panel.
pub const OMACAST_HEIGHT: f32 = 600.0;

/// Stable Rune element key for the search query input field.
pub const QUERY_FIELD_KEY: &str = "startmenu-query";
/// Stable Rune element key for the Home left-column scrollable menu viewport.
pub const MENU_VIEWPORT_KEY: &str = "startmenu-menu-list";
/// Stable Rune element key for the Home right-column scrollable pinned grid viewport.
pub const PINNED_VIEWPORT_KEY: &str = "startmenu-pinned-grid";
/// Stable Rune element key for the Browse / Search full-width scrollable list viewport.
pub const LIST_VIEWPORT_KEY: &str = "startmenu-list";
/// Stable Rune element key for the footer Settings button.
pub const SETTINGS_BUTTON_KEY: &str = "startmenu-settings-btn";

/// Synthetic collapsible folder identifier for Recent Files in the Home left column.
pub const RECENT_FOLDER_ID: &str = "__recent__";
/// Synthetic menu item identifier for the `Reload Theme` action under `appearance`.
pub const RELOAD_THEME_ITEM_ID: &str = "appearance.reload-theme";

/// Columns in the Home pinned quick-launch grid for [`LauncherLayout::StartMenu`] (3×3).
pub const PIN_GRID_COLS: usize = 3;
/// Columns in the Home pinned quick-launch grid for [`LauncherLayout::Omacast`] (4×4).
pub const OMACAST_PIN_GRID_COLS: usize = 4;
/// Number of rows stepped by `PageUp` / `PageDown`.
pub const PAGE_STEP: isize = 6;

const ALT_SLOT_LABELS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Logical `(width, height)` of the elevated launcher card for `layout`.
#[must_use]
pub const fn panel_size(layout: LauncherLayout) -> (f32, f32) {
    match layout {
        LauncherLayout::StartMenu => (START_MENU_WIDTH, START_MENU_HEIGHT),
        LauncherLayout::Omacast => (OMACAST_WIDTH, OMACAST_HEIGHT),
    }
}

/// Active Start Menu body mode when the search query is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// Two-column Start Menu: left Menu/Apps tree (with collapsible Recent folder) + right
    /// 3×3 or 4×4 Pinned quick-launch tile grid with `Alt+1..9` shortcuts.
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
    /// Standard [`MenuTree`] item or submenu container.
    Menu,
    /// Collapsible `Recent` folder header row in the Home left column.
    RecentFolder,
    /// Expanded recent file leaf rendered inside the collapsible `Recent` folder.
    RecentFile(RecentFile),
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
    /// Launcher item kind.
    pub kind: MenuKind,
    /// Optional runtime badge (`TUI` / `WEB`).
    pub badge: AppBadge,
    /// Desktop application ID.
    pub app_id: String,
    /// Submenu target ID when `kind` is a container.
    pub target: String,
    /// Secondary detail shown in the pinned preview strip.
    pub detail: String,
    /// Typed action triggered on activation.
    pub action_kind: LauncherActionKind,
    /// Single-digit `Alt+1..9` shortcut badge for the first 9 pinned tiles.
    pub shortcut: Option<&'static str>,
}

/// Section grouping for full-width ranked search results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SearchSection {
    /// Inline calculator evaluation result.
    Calculator,
    /// Exclusive `>` command runner entry, history item, or `$PATH` completion.
    Command,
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
            Self::Command => "RUN COMMAND",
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

/// Descriptor for a compact footer power/session icon button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FooterPowerAction {
    /// Human-readable accessibility label and tooltip.
    pub label: &'static str,
    /// Typed power action emitted on click.
    pub kind: PowerActionKind,
    /// `true` for destructive actions (e.g. Shut Down).
    pub danger: bool,
}

/// Canonical footer power/session actions shown on the right side of the Start Menu footer.
pub const FOOTER_POWER_ACTIONS: &[FooterPowerAction] = &[
    FooterPowerAction {
        label: "Lock",
        kind: PowerActionKind::Lock,
        danger: false,
    },
    FooterPowerAction {
        label: "Suspend",
        kind: PowerActionKind::Suspend,
        danger: false,
    },
    FooterPowerAction {
        label: "Log Out",
        kind: PowerActionKind::Logout,
        danger: false,
    },
    FooterPowerAction {
        label: "Reboot",
        kind: PowerActionKind::Reboot,
        danger: false,
    },
    FooterPowerAction {
        label: "Shut Down",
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
    /// Automatically computed top inset derived from a top-docked status bar (`0.0` otherwise).
    pub bar_top_inset: f32,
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
    /// Transient footer feedback message (e.g. `"Pinned Foot"`, `"Applied theme tokyo-night"`).
    pub status_hint: Option<String>,
    /// Canonical route key of the active route (used by `toggle` to decide close vs switch).
    pub active_route_key: Option<String>,

    /// Scrollbar handle for the Home left menu tree.
    pub menu_bar: ScrollBar,
    /// Scrollbar handle for the Home right pinned grid.
    pub pinned_bar: ScrollBar,
    /// Scrollbar handle for the Browse and Search full-width lists.
    pub list_bar: ScrollBar,

    pending_actions: Vec<ShellAction>,
    last_pointer_pos: Option<(f32, f32)>,
    last_slices: Option<SliceRevisions>,
    shell_fonts: Option<ShellFonts>,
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

impl StartMenuState {
    /// Creates a new [`StartMenuState`] from explicit [`KylverLook`], [`LauncherSnapshot`], and
    /// [`LauncherConfig`] values.
    #[must_use]
    pub fn new(look: KylverLook, mut launcher: LauncherSnapshot, config: LauncherConfig) -> Self {
        let active_theme_name = look.name.clone();
        augment_menu_tree(&mut launcher.menu_tree);
        let mut state = Self {
            look,
            active_theme_name,
            launcher,
            provider_registry: ProviderRegistry::default_built_in(),
            config: config.normalized(),
            bar_top_inset: 0.0,
            visible: false,
            mode: ViewMode::Home,
            home_focus: HomeFocus::Menu,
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
            browse_rows: Vec::new(),
            browse_selected: 0,
            search_rows: Vec::new(),
            search_selected: 0,
            context_menu: None,
            status_hint: None,
            active_route_key: Some(
                ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root).canonical_route_key(),
            ),
            menu_bar: ScrollBar::always(),
            pinned_bar: ScrollBar::always(),
            list_bar: ScrollBar::always(),
            pending_actions: Vec::new(),
            last_pointer_pos: None,
            last_slices: None,
            shell_fonts: None,
        };
        state.rebuild_all();
        state
    }

    /// Configures explicit [`ShellFonts`] used when resolving `(sans, mono)` font stacks for Rune
    /// instead of probing host fonts (useful for deterministic headless tests).
    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: ShellFonts) -> Self {
        self.shell_fonts = Some(fonts);
        self
    }

    /// Replaces the optional explicit [`ShellFonts`] used when syncing Rune font families.
    pub fn set_shell_fonts(&mut self, fonts: Option<ShellFonts>) {
        self.shell_fonts = fonts;
    }

    /// Returns the resolved CSS `(sans, mono)` font family lists for [`Self::look`], preserving
    /// any registered Nerd Font fallback.
    #[must_use]
    pub fn resolved_font_families(&self) -> (String, String) {
        match &self.shell_fonts {
            Some(fonts) => fonts.families_for_look(&self.look.families),
            None => shell_fonts().families_for_look(&self.look.families),
        }
    }

    /// Applies the active `(sans, mono)` typography families from [`Self::look`] onto Rune via
    /// [`Tx::set_font_families`].
    pub fn sync_font_families(&self, tx: &mut Tx) {
        let (sans, mono) = self.resolved_font_families();
        tx.set_font_families(sans, mono);
    }

    /// Replaces the search [`ProviderRegistry`] on this state and rebuilds ranked search rows.
    #[must_use]
    pub fn with_provider_registry(mut self, registry: ProviderRegistry) -> Self {
        self.set_provider_registry(registry);
        self
    }

    /// Replaces the active search [`ProviderRegistry`] in place and rebuilds ranked search rows.
    pub fn set_provider_registry(&mut self, registry: ProviderRegistry) {
        self.provider_registry = registry;
        self.rebuild_search_rows();
        self.clamp_selections();
    }

    /// Creates a [`StartMenuState`] initialized directly from a reactive [`ShellSnapshot`].
    #[must_use]
    pub fn from_snapshot(snapshot: &ShellSnapshot) -> Self {
        let look = crate::look_from_snapshot(snapshot);
        let mut state = Self::new(
            look,
            snapshot.launcher.clone(),
            snapshot.config.launcher.clone(),
        );
        state.active_theme_name = active_theme_slug_from_snapshot(snapshot);
        state.bar_top_inset = compute_bar_top_inset(snapshot);
        state.last_slices = Some(snapshot.slices);
        state.rebuild_tree_rows();
        state
    }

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

    /// Synchronizes theme, launcher config, apps, open windows, recent files, pins, and visibility
    /// from an updated [`SurfaceContext`]. Returns `true` when state changed and requires redraw.
    pub fn apply_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.apply_context_with_tx(ctx, None)
    }

    /// Synchronizes theme, launcher config, apps, open windows, recent files, pins, visibility,
    /// and Rune typography font families from an updated [`SurfaceContext`]. Returns `true` when
    /// state changed and requires redraw.
    pub fn apply_context_with_tx(&mut self, ctx: &SurfaceContext, tx: Option<&mut Tx>) -> bool {
        let mut changed = false;
        let mut invalidate_context_menu = false;

        if self.visible != ctx.visible {
            self.visible = ctx.visible;
            if !self.visible {
                invalidate_context_menu = true;
            }
            changed = true;
        }

        let snap = &ctx.snapshot;
        let prev = self.last_slices;

        let theme_changed =
            prev.is_none_or(|p| snap.slices.any_changed(&p, &[ServiceSlice::Theme]));
        let config_changed =
            prev.is_none_or(|p| snap.slices.any_changed(&p, &[ServiceSlice::Config]));
        let launcher_changed = prev.is_none_or(|p| {
            snap.slices
                .any_changed(&p, &[ServiceSlice::Launcher, ServiceSlice::Compositor])
        });

        self.last_slices = Some(snap.slices);

        let prev_top_inset = self.effective_top_inset();
        let prev_families = self.look.families.clone();

        if theme_changed || config_changed {
            let next_look = crate::look_from_snapshot(snap);
            if next_look.scrollbar_hover_width != self.look.scrollbar_hover_width {
                changed = true;
            }
            self.look = next_look;
            self.active_theme_name = active_theme_slug_from_snapshot(snap);
            let next_top_inset = compute_bar_top_inset(snap);
            if (self.bar_top_inset - next_top_inset).abs() > f32::EPSILON {
                self.bar_top_inset = next_top_inset;
                changed = true;
            }
            if theme_changed {
                changed = true;
            }
            if let Some(tx) = tx
                && (prev.is_none() || self.look.families != prev_families)
            {
                self.sync_font_families(tx);
                changed = true;
            }
        }

        if config_changed {
            let next_cfg = snap.config.launcher.clone().normalized();
            if self.config != next_cfg {
                if self.config.layout != next_cfg.layout
                    || self.config.pinned_layout != next_cfg.pinned_layout
                    || self.config.show_open_windows != next_cfg.show_open_windows
                    || (self.config.max_recent != next_cfg.max_recent && self.recent_expanded)
                {
                    invalidate_context_menu = true;
                }
                self.config = next_cfg;
                changed = true;
            }
        }

        if (self.effective_top_inset() - prev_top_inset).abs() > f32::EPSILON {
            invalidate_context_menu = true;
        }

        if launcher_changed {
            let mut next_launcher = snap.launcher.clone();
            // Ensure open_windows always mirrors the live compositor snapshot even when a caller
            // constructed a synthetic snapshot manually.
            let visible_windows = snap.compositor.visible_windows();
            if next_launcher.open_windows.is_empty() && !visible_windows.is_empty() {
                next_launcher.open_windows = visible_windows
                    .into_iter()
                    .map(OpenWindowEntry::from)
                    .collect();
            }
            augment_menu_tree(&mut next_launcher.menu_tree);
            if self.launcher != next_launcher {
                if let Some(ctx_menu) = &self.context_menu {
                    let pin_state_changed = self.launcher.pins.is_pinned(&ctx_menu.item_id)
                        != next_launcher.pins.is_pinned(&ctx_menu.item_id);
                    let pins_mutated = self.launcher.pins != next_launcher.pins;
                    let recent_shifted = matches!(ctx_menu.origin, ContextMenuOrigin::MenuItem)
                        && self.recent_expanded
                        && matches!(self.mode, ViewMode::Home)
                        && !self.is_searching()
                        && self.menu_folder == "root"
                        && self.launcher.recent_files != next_launcher.recent_files;
                    if pin_state_changed
                        || recent_shifted
                        || (pins_mutated
                            && (matches!(ctx_menu.origin, ContextMenuOrigin::PinnedTile { .. })
                                || self.is_searching()))
                    {
                        invalidate_context_menu = true;
                    }
                }
                self.launcher = next_launcher;
                changed = true;
            }
        }

        if invalidate_context_menu {
            self.context_menu = None;
        }

        if changed {
            let prev_search_rows = (self.is_searching() && self.context_menu.is_some())
                .then(|| self.search_rows.clone());
            if self.menu_folder != "root"
                && self.launcher.menu_tree.get(&self.menu_folder).is_none()
            {
                self.menu_folder = "root".to_owned();
                self.menu_stack.clear();
                self.context_menu = None;
            }
            self.rebuild_all();
            if prev_search_rows.is_some_and(|prev| prev != self.search_rows) {
                self.context_menu = None;
            }
        }
        changed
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
        let t = &self.look.transparency;
        if !t.enabled {
            return PanelGlassSpec::default();
        }
        let blur_px = if t.frosted_glass && t.backdrop_blur.is_finite() && t.backdrop_blur > 0.0 {
            t.backdrop_blur.round().clamp(0.0, 64.0) as u32
        } else {
            0
        };
        let opacity_u8 = (t.overlay_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        PanelGlassSpec {
            blur_px,
            opacity_u8,
        }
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
            self.search_rows.get(self.search_selected)
        } else {
            None
        }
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

    /// Returns the effective top padding inset in logical pixels applied above the launcher panel,
    /// honoring `config.top_inset_auto` vs `config.top_inset_px`.
    #[must_use]
    pub const fn effective_top_inset(&self) -> f32 {
        if self.config.top_inset_auto {
            self.bar_top_inset
        } else {
            self.config.top_inset_px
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

    /// Returns the number of visible selectable items in the currently active view.
    #[must_use]
    pub fn current_item_count(&self) -> usize {
        if self.is_searching() {
            return self.search_rows.len();
        }
        match &self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => self.tree_rows.len(),
                HomeFocus::Pinned => self.pinned_tiles.len(),
            },
            ViewMode::Browse { .. } => self.browse_rows.len(),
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

    /// Returns the canonical route key for the currently visible view/folder.
    #[must_use]
    pub fn current_route_key(&self) -> String {
        match &self.mode {
            ViewMode::Home => {
                if self.menu_folder != "root" {
                    canonical_key_for_route(&self.menu_folder)
                } else {
                    canonical_key_for_route("root")
                }
            }
            ViewMode::Browse { route, .. } => canonical_key_for_route(route),
        }
    }

    /// Lifecycle hook invoked when the panel transitions from hidden to visible.
    pub fn on_show(&mut self) {
        self.visible = true;
        self.query.focused = true;
        self.context_menu = None;
        self.status_hint = None;
        self.last_pointer_pos = None;
        self.rebuild_all();
    }

    /// Lifecycle hook invoked when the panel transitions from visible to hidden.
    pub fn on_hide(&mut self) {
        self.visible = false;
        self.query.focused = false;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.query.clear();
        self.status_hint = None;
        self.release_scrollbars();
        self.rebuild_all();
    }

    /// Queues a [`ShellAction`] to be drained into [`ShellDispatcher`] after the current event.
    pub fn queue_action(&mut self, action: ShellAction) {
        self.pending_actions.push(action);
    }

    /// Drains all queued [`ShellAction`]s directly into `dispatcher`.
    pub fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        for action in self.pending_actions.drain(..) {
            dispatcher.dispatch(action);
        }
    }

    /// Drains and returns all queued [`ShellAction`]s (useful in direct unit tests).
    pub fn take_actions(&mut self) -> Vec<ShellAction> {
        std::mem::take(&mut self.pending_actions)
    }

    /// Releases scrollbar hover/drag state when hiding or switching modes.
    pub fn release_scrollbars(&self) {
        self.menu_bar.release();
        self.pinned_bar.release();
        self.list_bar.release();
    }

    /// Closes any open right-click context menu.
    pub fn close_context_menu(&mut self) {
        self.context_menu = None;
    }

    /// Opens the right-click context menu (`Pin to Start` / `Unpin from Start`) for `item_id`.
    pub fn open_context_menu(
        &mut self,
        item_id: String,
        label: String,
        is_container: bool,
        origin: ContextMenuOrigin,
        point: PointerPress,
    ) {
        self.context_menu = Some(ContextMenuState {
            item_id,
            label,
            is_container,
            origin,
            point,
        });
    }

    /// Returns `true` when `ctx` still refers to a valid, matching item in the current state.
    #[must_use]
    pub fn is_context_menu_valid(&self, ctx: &ContextMenuState) -> bool {
        match ctx.origin {
            ContextMenuOrigin::PinnedTile { index } => {
                !self.is_searching()
                    && matches!(self.mode, ViewMode::Home)
                    && self.launcher.pins.is_pinned(&ctx.item_id)
                    && self.pinned_tiles.get(index).is_some_and(|tile| {
                        tile.item_id == ctx.item_id
                            && tile.label == ctx.label
                            && matches!(tile.kind, MenuKind::Menu | MenuKind::Link)
                                == ctx.is_container
                    })
            }
            ContextMenuOrigin::MenuItem => {
                let in_tree = self
                    .launcher
                    .menu_tree
                    .get(&ctx.item_id)
                    .is_some_and(|entry| {
                        entry.label == ctx.label && entry.is_container() == ctx.is_container
                    });
                if !in_tree {
                    return false;
                }
                let matches_display_row = |row: &DisplayRow| {
                    row.item_id == ctx.item_id
                        && row.label == ctx.label
                        && matches!(row.kind, MenuKind::Menu | MenuKind::Link) == ctx.is_container
                        && !matches!(row.kind, MenuKind::Window | MenuKind::RecentFile)
                };
                if self.is_searching() {
                    self.search_rows
                        .iter()
                        .any(|entry| matches_display_row(&entry.row))
                } else {
                    match &self.mode {
                        ViewMode::Home => self.tree_rows.iter().any(|row| {
                            matches!(row.row_kind, TreeRowKind::Menu)
                                && row.item_id == ctx.item_id
                                && row.label == ctx.label
                                && row.is_folder == ctx.is_container
                                && !matches!(row.kind, MenuKind::Window | MenuKind::RecentFile)
                        }),
                        ViewMode::Browse { .. } => self.browse_rows.iter().any(matches_display_row),
                    }
                }
            }
        }
    }

    fn reconcile_context_menu(&mut self) {
        if let Some(ctx) = &self.context_menu
            && !self.is_context_menu_valid(ctx)
        {
            self.context_menu = None;
        }
    }

    /// Pins `item_id` locally and emits [`ShellAction::PinItem`]. Returns `true` if newly pinned.
    pub fn pin_item(&mut self, item_id: &str) -> bool {
        let changed = self.launcher.pins.pin(item_id);
        if changed {
            self.context_menu = None;
            self.rebuild_all();
            self.queue_action(ShellAction::PinItem(item_id.to_owned()));
        }
        changed
    }

    /// Unpins `item_id` locally and emits [`ShellAction::UnpinItem`]. Returns `true` if removed.
    pub fn unpin_item(&mut self, item_id: &str) -> bool {
        let changed = self.launcher.pins.unpin(item_id);
        if changed {
            self.context_menu = None;
            self.rebuild_all();
            self.queue_action(ShellAction::UnpinItem(item_id.to_owned()));
        }
        changed
    }

    /// Dismisses the launcher, resets transient state, and emits [`ShellAction::HideLauncher`].
    pub fn dismiss(&mut self, tx: Option<&mut Tx>) {
        let _ = tx;
        self.visible = false;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.query.clear();
        self.status_hint = None;
        self.release_scrollbars();
        self.rebuild_all();
        self.queue_action(ShellAction::HideLauncher);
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
        self.status_hint = None;
        self.context_menu = None;
        self.rebuild_all();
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
        self.query = TextEdit::new(&s);
        self.on_query_changed();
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
        self.query = TextEdit::new(&next);
        self.on_query_changed();
    }

    /// Removes the last Unicode scalar value from [`Self::query`].
    pub fn pop_query_char(&mut self) -> bool {
        if self.query.text.is_empty() {
            return false;
        }
        let mut next = self.query.text.clone();
        next.pop();
        self.query = TextEdit::new(&next);
        self.on_query_changed();
        true
    }

    /// Called whenever [`Self::query`] changes to update ranked search results and reset selection.
    pub fn on_query_changed(&mut self) {
        self.status_hint = None;
        self.context_menu = None;
        self.search_selected = 0;
        self.rebuild_search_rows();
        self.clamp_selections();
    }

    /// Navigates to `route` (accepting built-in aliases like `"root"`, `"apps"`, `"windows"`,
    /// `"recent"`, `"themes"`, `"power"`, dotted submenu paths like `"appearance.themes"`, or JSON
    /// route objects).
    pub fn open_route(&mut self, route: &str, tx: Option<&mut Tx>) {
        let resolved = self.launcher.resolve_route(route);
        self.apply_resolved_route(resolved, tx);
    }

    fn apply_resolved_route(&mut self, resolved: ResolvedRoute, tx: Option<&mut Tx>) {
        let canonical_key = canonical_key_for_resolved(&resolved);
        self.nav_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.query.clear();
        self.status_hint = None;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.release_scrollbars();
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = 0;
        self.pinned_selected = 0;
        self.browse_selected = 0;
        self.search_selected = 0;

        let mut preselect_browse_item: Option<String> = None;

        match resolved {
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root) => {
                self.active_menu = "root".to_owned();
                self.mode = ViewMode::Home;
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Apps) => {
                self.enter_browse_route("apps", vec!["root".to_owned()]);
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Windows) => {
                self.enter_browse_route("windows", vec!["root".to_owned()]);
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Recent) => {
                self.enter_browse_route("recent", vec!["root".to_owned()]);
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Themes) => {
                let target = if self.launcher.menu_tree.get("appearance.themes").is_some() {
                    "appearance.themes"
                } else {
                    "themes"
                };
                self.enter_browse_route(target, vec!["root".to_owned(), "appearance".to_owned()]);
            }
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Power) => {
                let target = if self.launcher.menu_tree.get("session").is_some() {
                    "session"
                } else {
                    "power"
                };
                self.enter_browse_route(target, vec!["root".to_owned()]);
            }
            ResolvedRoute::Submenu(path) => {
                self.open_submenu_path(&path);
            }
            ResolvedRoute::Action {
                item_id,
                parent_path,
                ..
            } => {
                if parent_path.is_empty() {
                    self.active_menu = "root".to_owned();
                    self.mode = ViewMode::Home;
                } else {
                    self.open_submenu_path(&parent_path);
                    preselect_browse_item = Some(item_id);
                }
            }
            ResolvedRoute::ModalRedirect { modal_id, args } => {
                self.active_menu = "root".to_owned();
                self.mode = ViewMode::Home;
                self.active_route_key = Some(canonical_key_for_route("root"));
                self.queue_action(ShellAction::open_modal_with_args(modal_id, args));
                if self.visible {
                    self.dismiss(tx);
                } else {
                    self.rebuild_all();
                }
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

    fn enter_browse_route(&mut self, route: &str, nav_stack: Vec<String>) {
        let breadcrumbs = breadcrumbs_for_route(&self.launcher.menu_tree, route);
        self.active_menu = route.to_owned();
        self.nav_stack = nav_stack;
        self.mode = ViewMode::Browse {
            route: route.to_owned(),
            breadcrumbs,
        };
    }

    fn open_submenu_path(&mut self, path: &[String]) {
        let Some(target) = path.last().cloned() else {
            self.active_menu = "root".to_owned();
            self.mode = ViewMode::Home;
            self.nav_stack.clear();
            return;
        };
        let mut stack = Vec::with_capacity(path.len());
        stack.push("root".to_owned());
        stack.extend(path[..path.len().saturating_sub(1)].iter().cloned());
        self.enter_browse_route(&target, stack);
    }

    /// Switches into the full `Apps` browser route.
    pub fn open_all_apps(&mut self, tx: Option<&mut Tx>) {
        self.open_route("apps", tx);
    }

    /// Returns to [`ViewMode::Home`] at root and clears the search query.
    pub fn return_home(&mut self, tx: Option<&mut Tx>) {
        self.query.clear();
        self.nav_stack.clear();
        self.menu_folder = "root".to_owned();
        self.menu_stack.clear();
        self.context_menu = None;
        self.active_menu = "root".to_owned();
        self.mode = ViewMode::Home;
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = 0;
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    /// Navigates directly to a breadcrumb index (`0` = first crumb after Home) inside `Browse`.
    pub fn jump_to_breadcrumb(&mut self, crumb_idx: usize, tx: Option<&mut Tx>) {
        let ViewMode::Browse { route, .. } = &self.mode else {
            return;
        };
        let ancestors = self.launcher.menu_tree.ancestor_path(route);
        if let Some(target) = ancestors.get(crumb_idx).cloned() {
            self.open_route(&target, tx);
        }
    }

    /// Steps back one breadcrumb level in `Browse`, or steps out of a subfolder / collapses Recent
    /// in `Home`. Returns `true` if navigation occurred.
    pub fn navigate_back(&mut self, tx: Option<&mut Tx>) -> bool {
        match &self.mode {
            ViewMode::Browse { .. } => {
                let exited = self.active_menu.clone();
                if let Some(prev) = self.nav_stack.pop() {
                    if prev == "root" {
                        self.return_home(tx);
                    } else {
                        let breadcrumbs = breadcrumbs_for_route(&self.launcher.menu_tree, &prev);
                        self.context_menu = None;
                        self.active_menu = prev.clone();
                        self.mode = ViewMode::Browse {
                            route: prev,
                            breadcrumbs,
                        };
                        self.active_route_key = Some(self.current_route_key());
                        self.rebuild_all();
                        if let Some(idx) = self
                            .browse_rows
                            .iter()
                            .position(|r| r.item_id == exited || r.target == exited)
                        {
                            self.browse_selected = idx;
                        }
                        if let Some(tx) = tx {
                            tx.focus(QUERY_FIELD_KEY, true);
                        }
                    }
                    true
                } else {
                    self.return_home(tx);
                    true
                }
            }
            ViewMode::Home => {
                if self.is_in_subfolder() {
                    return self.leave_menu_folder(tx);
                }
                if self.recent_expanded {
                    self.recent_expanded = false;
                    self.context_menu = None;
                    self.rebuild_tree_rows();
                    if let Some(idx) = self
                        .tree_rows
                        .iter()
                        .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
                    {
                        self.tree_selected = idx;
                    }
                    self.clamp_selections();
                    return true;
                }
                false
            }
        }
    }

    /// Steps into a submenu folder inside the Home left column.
    pub fn enter_menu_folder(&mut self, target: &str, origin_item_id: &str, tx: Option<&mut Tx>) {
        self.menu_stack
            .push((self.menu_folder.clone(), origin_item_id.to_owned()));
        self.menu_folder = target.to_owned();
        self.home_focus = HomeFocus::Menu;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        self.tree_selected = 0;
        if let Some(tx) = tx
            && let Some(row) = self.tree_rows.first()
        {
            tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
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
        self.menu_folder = parent;
        self.home_focus = HomeFocus::Menu;
        self.context_menu = None;
        self.last_pointer_pos = None;
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        if !entered_id.is_empty()
            && let Some(idx) = self
                .tree_rows
                .iter()
                .position(|row| row.item_id == entered_id)
        {
            self.tree_selected = idx;
        } else {
            self.tree_selected = 0;
        }
        if let Some(tx) = tx {
            if let Some(row) = self.tree_rows.get(self.tree_selected) {
                tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    fn redirect_to_modal(
        &mut self,
        modal_id: String,
        args: serde_json::Value,
    ) -> serde_json::Value {
        let target_key = format!("modal:{modal_id}");
        if self.visible {
            self.on_hide();
            self.queue_action(ShellAction::HidePanel(START_MENU_ID.to_owned()));
        }
        self.active_menu = "root".to_owned();
        self.mode = ViewMode::Home;
        self.active_route_key = Some(canonical_key_for_route("root"));
        self.queue_action(ShellAction::open_modal_with_args(modal_id.clone(), args));
        serde_json::json!({
            "panel_id": START_MENU_ID,
            "visible": false,
            "action": "modal_redirect",
            "modal_id": modal_id,
            "route_key": target_key,
        })
    }

    /// Handles a relayed `launcher_command` (`toggle`, `show`, `summon`, `close`, `hide`,
    /// `refresh`, `pin`, `unpin`, `status`).
    ///
    /// # Errors
    /// Returns an error string when `action` is unrecognized or required arguments are missing.
    pub fn handle_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let normalized = action.trim().to_ascii_lowercase();
        let route_arg = args.first().map(String::as_str);

        let result = match normalized.as_str() {
            "toggle" => {
                let target_route = route_arg.unwrap_or("root");
                let resolved = self.launcher.resolve_route(target_route);
                if let ResolvedRoute::ModalRedirect { modal_id, args } = resolved {
                    Ok(self.redirect_to_modal(modal_id, args))
                } else {
                    let target_key = canonical_key_for_resolved(&resolved);
                    let same_route = route_arg.is_none()
                        || self.active_route_key.as_deref() == Some(target_key.as_str())
                        || self.current_route_key() == target_key;

                    if self.visible && same_route {
                        self.on_hide();
                        self.queue_action(ShellAction::HidePanel(START_MENU_ID.to_owned()));
                        Ok(serde_json::json!({
                            "panel_id": START_MENU_ID,
                            "visible": false,
                            "action": "closed",
                            "route_key": target_key,
                        }))
                    } else if self.visible {
                        self.apply_resolved_route(resolved, None);
                        self.visible = true;
                        Ok(serde_json::json!({
                            "panel_id": START_MENU_ID,
                            "visible": true,
                            "action": "switched",
                            "route": self.active_menu,
                            "route_key": self.active_route_key,
                        }))
                    } else {
                        self.apply_resolved_route(resolved, None);
                        self.visible = true;
                        self.queue_action(ShellAction::ShowPanel(START_MENU_ID.to_owned()));
                        Ok(serde_json::json!({
                            "panel_id": START_MENU_ID,
                            "visible": true,
                            "action": "opened",
                            "route": self.active_menu,
                            "route_key": self.active_route_key,
                        }))
                    }
                }
            }
            "show" | "summon" => {
                let target_route = route_arg.unwrap_or("root");
                let resolved = self.launcher.resolve_route(target_route);
                if let ResolvedRoute::ModalRedirect { modal_id, args } = resolved {
                    Ok(self.redirect_to_modal(modal_id, args))
                } else {
                    let was_visible = self.visible;
                    self.apply_resolved_route(resolved, None);
                    self.visible = true;
                    if !was_visible {
                        self.queue_action(ShellAction::ShowPanel(START_MENU_ID.to_owned()));
                    }
                    Ok(serde_json::json!({
                        "panel_id": START_MENU_ID,
                        "visible": true,
                        "route": self.active_menu,
                        "route_key": self.active_route_key,
                    }))
                }
            }
            "close" | "hide" => {
                let was_visible = self.visible;
                self.on_hide();
                if was_visible {
                    self.queue_action(ShellAction::HidePanel(START_MENU_ID.to_owned()));
                }
                Ok(serde_json::json!({
                    "panel_id": START_MENU_ID,
                    "visible": false,
                }))
            }
            "refresh" => {
                self.status_hint = None;
                self.rebuild_all();
                Ok(serde_json::json!({
                    "panel_id": START_MENU_ID,
                    "refreshed": true,
                    "apps": self.launcher.apps.len(),
                    "windows": self.launcher.open_windows.len(),
                    "recent": self.launcher.recent_files.len(),
                }))
            }
            "pin" => {
                let Some(item_id) = route_arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err("launcher `pin` requires an item_id argument".to_owned());
                };
                let changed = self.pin_item(item_id);
                Ok(serde_json::json!({
                    "panel_id": START_MENU_ID,
                    "item_id": item_id,
                    "pinned": true,
                    "changed": changed,
                }))
            }
            "unpin" => {
                let Some(item_id) = route_arg.map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err("launcher `unpin` requires an item_id argument".to_owned());
                };
                let changed = self.unpin_item(item_id);
                Ok(serde_json::json!({
                    "panel_id": START_MENU_ID,
                    "item_id": item_id,
                    "pinned": false,
                    "changed": changed,
                }))
            }
            "status" => Ok(self.status_json()),
            other => Err(format!("unknown launcher command `{other}`")),
        };

        self.drain_actions(dispatcher);
        result
    }

    /// Returns a JSON summary of the launcher's current visibility, route, query, and counts.
    #[must_use]
    pub fn status_json(&self) -> serde_json::Value {
        let mode_label = if self.is_searching() {
            "search"
        } else {
            match self.mode {
                ViewMode::Home => "home",
                ViewMode::Browse { .. } => "browse",
            }
        };
        serde_json::json!({
            "panel_id": START_MENU_ID,
            "visible": self.visible,
            "mode": mode_label,
            "route": self.active_menu,
            "route_key": self.active_route_key,
            "query": self.query.text,
            "pinned_count": self.pinned_tiles.len(),
            "match_count": self.current_item_count(),
        })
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

    fn rebuild_tree_rows(&mut self) {
        let mut rows = Vec::new();
        let current = self.menu_folder.clone();

        for id in &self.launcher.menu_tree.order {
            let Some(entry) = self.launcher.menu_tree.get(id) else {
                continue;
            };
            if entry.parent != current {
                continue;
            }
            if current == "root" && entry.id == "recent" {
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
                    for file in visible_recent {
                        rows.push(TreeRow {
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
                        });
                    }
                }
                continue;
            }

            if current == "root" && entry.id == "windows" && !self.config.show_open_windows {
                continue;
            }

            let is_folder = entry.is_container();
            let target = entry.open_target().to_owned();
            let child_count = if entry.id == "apps" {
                self.launcher.apps.len()
            } else if entry.id == "windows" {
                self.launcher.open_windows.len()
            } else if is_folder {
                self.launcher.menu_tree.child_count(&target)
            } else {
                0
            };
            let (active_theme, theme_palette) = match &entry.action_kind {
                LauncherActionKind::SwitchTheme { preset } => (
                    self.is_active_theme(preset),
                    self.theme_palette_for(preset).cloned(),
                ),
                _ => (false, None),
            };

            rows.push(TreeRow {
                item_id: entry.id.clone(),
                parent_id: current.clone(),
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
            });
        }

        self.tree_rows = rows;
    }

    fn visible_recent_files(&self) -> &[RecentFile] {
        let limit = self.config.max_recent.min(self.launcher.recent_files.len());
        &self.launcher.recent_files[..limit]
    }

    fn rebuild_pinned_tiles(&mut self) {
        let mut tiles = Vec::new();
        let mut push_tile = |id: &str, custom_label: Option<&str>| {
            let Some(entry) = self.launcher.menu_tree.get(id) else {
                return;
            };
            let label = custom_label
                .map(str::to_owned)
                .unwrap_or_else(|| entry.label.clone());
            let detail = if !entry.description.is_empty() {
                entry.description.clone()
            } else {
                let parent_path = self.launcher.menu_tree.parent_path_for(id);
                if !parent_path.is_empty() {
                    parent_path
                } else if entry.is_container() {
                    "Submenu".to_owned()
                } else {
                    String::new()
                }
            };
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

    fn rebuild_browse_rows(&mut self) {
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

    fn rebuild_search_rows(&mut self) {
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

        let mut calculator_bucket = Vec::new();
        let mut command_bucket = Vec::new();
        let mut pinned_bucket = Vec::new();
        let mut windows_bucket = Vec::new();
        let mut apps_bucket = Vec::new();
        let mut recent_bucket = Vec::new();
        let mut system_bucket = Vec::new();

        for row in raw {
            let section =
                if row.kind == MenuKind::Calculator || row.section == RowSection::Calculator {
                    SearchSection::Calculator
                } else if row.kind == MenuKind::Command || row.section == RowSection::Command {
                    SearchSection::Command
                } else if row.pinned {
                    SearchSection::Pinned
                } else {
                    match row.section {
                        RowSection::Calculator => SearchSection::Calculator,
                        RowSection::Command => SearchSection::Command,
                        RowSection::Pinned => SearchSection::Pinned,
                        RowSection::Windows => SearchSection::Windows,
                        RowSection::Apps => SearchSection::Apps,
                        RowSection::Recent => SearchSection::Recent,
                        RowSection::Main | RowSection::Drilldown | RowSection::Extension => {
                            SearchSection::System
                        }
                    }
                };
            let entry = SearchRow { section, row };
            match section {
                SearchSection::Calculator => calculator_bucket.push(entry),
                SearchSection::Command => command_bucket.push(entry),
                SearchSection::Pinned => pinned_bucket.push(entry),
                SearchSection::Windows => windows_bucket.push(entry),
                SearchSection::Apps => apps_bucket.push(entry),
                SearchSection::Recent => recent_bucket.push(entry),
                SearchSection::System => system_bucket.push(entry),
            }
        }

        // Keep Calculator and Command sections pinned at the very top, then order all remaining
        // non-empty sections by their top match's rank score so `search_rows[0]` is always the
        // single best match across providers while keeping clean section headers.
        let section_tier = |sec: SearchSection| -> u8 {
            match sec {
                SearchSection::Calculator => 0,
                SearchSection::Command => 1,
                SearchSection::Pinned
                | SearchSection::Windows
                | SearchSection::Apps
                | SearchSection::Recent
                | SearchSection::System => 2,
            }
        };

        let mut buckets: Vec<(u8, i64, SearchSection, Vec<SearchRow>)> = [
            (SearchSection::Calculator, calculator_bucket),
            (SearchSection::Command, command_bucket),
            (SearchSection::Pinned, pinned_bucket),
            (SearchSection::Apps, apps_bucket),
            (SearchSection::Windows, windows_bucket),
            (SearchSection::Recent, recent_bucket),
            (SearchSection::System, system_bucket),
        ]
        .into_iter()
        .filter_map(|(sec, items)| {
            let best_score = items.first()?.row.score;
            Some((section_tier(sec), best_score, sec, items))
        })
        .collect();

        buckets.sort_by_key(|(tier, score, sec, _)| (*tier, *score, *sec));

        let total: usize = buckets.iter().map(|(_, _, _, v)| v.len()).sum();
        let mut ordered = Vec::with_capacity(total);
        for (_, _, _, items) in buckets {
            ordered.extend(items);
        }
        self.search_rows = ordered;
    }

    fn clamp_selections(&mut self) {
        if self.tree_rows.is_empty() {
            self.tree_selected = 0;
        } else if self.tree_selected >= self.tree_rows.len() {
            self.tree_selected = self.tree_rows.len() - 1;
        }

        if self.pinned_tiles.is_empty() {
            self.pinned_selected = 0;
            if self.home_focus == HomeFocus::Pinned {
                self.home_focus = HomeFocus::Menu;
            }
        } else if self.pinned_selected >= self.pinned_tiles.len() {
            self.pinned_selected = self.pinned_tiles.len() - 1;
        }

        if self.browse_rows.is_empty() {
            self.browse_selected = 0;
        } else if self.browse_selected >= self.browse_rows.len() {
            self.browse_selected = self.browse_rows.len() - 1;
        }

        if self.search_rows.is_empty() {
            self.search_selected = 0;
        } else if self.search_selected >= self.search_rows.len() {
            self.search_selected = self.search_rows.len() - 1;
        }
    }

    fn pointer_moved(&mut self, pos: PointerPress) -> bool {
        let next = (pos.x, pos.y);
        if self.last_pointer_pos == Some(next) {
            return false;
        }
        self.last_pointer_pos = Some(next);
        true
    }

    /// Updates Home tree selection on genuine pointer motion.
    pub fn hover_tree_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        if !self.pointer_moved(pos) || idx >= self.tree_rows.len() {
            return false;
        }
        if self.home_focus == HomeFocus::Menu && self.tree_selected == idx {
            return false;
        }
        self.home_focus = HomeFocus::Menu;
        self.tree_selected = idx;
        true
    }

    /// Updates Home pinned grid selection on genuine pointer motion.
    pub fn hover_pinned_tile(&mut self, idx: usize, pos: PointerPress) -> bool {
        if !self.pointer_moved(pos) || idx >= self.pinned_tiles.len() {
            return false;
        }
        if self.home_focus == HomeFocus::Pinned && self.pinned_selected == idx {
            return false;
        }
        self.home_focus = HomeFocus::Pinned;
        self.pinned_selected = idx;
        true
    }

    /// Updates Browse selection on genuine pointer motion.
    pub fn hover_browse_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        if !self.pointer_moved(pos) || idx >= self.browse_rows.len() {
            return false;
        }
        if self.browse_selected == idx {
            return false;
        }
        self.browse_selected = idx;
        true
    }

    /// Updates Search selection on genuine pointer motion.
    pub fn hover_search_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        if !self.pointer_moved(pos) || idx >= self.search_rows.len() {
            return false;
        }
        if self.search_selected == idx {
            return false;
        }
        self.search_selected = idx;
        true
    }

    /// Moves selection by `delta` (`-1` up, `+1` down, or `±PAGE_STEP`) in the active view.
    pub fn step_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        let is_page = delta.abs() > 1;
        if self.is_searching() {
            let len = self.search_rows.len();
            if len == 0 {
                return;
            }
            let next = if is_page {
                clamp_step(self.search_selected, len, delta)
            } else {
                wrap_step(self.search_selected, len, delta)
            };
            self.search_selected = next;
            if let Some(tx) = tx {
                tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(next));
            }
            return;
        }

        match &self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => {
                    let len = self.tree_rows.len();
                    if len == 0 {
                        return;
                    }
                    let next = if is_page {
                        clamp_step(self.tree_selected, len, delta)
                    } else {
                        wrap_step(self.tree_selected, len, delta)
                    };
                    self.tree_selected = next;
                    if let Some(tx) = tx {
                        let key = tree_row_key(&self.tree_rows[next].item_id);
                        tx.scroll_into_view_in(MENU_VIEWPORT_KEY, key);
                    }
                }
                HomeFocus::Pinned => {
                    let len = self.pinned_tiles.len();
                    if len == 0 {
                        return;
                    }
                    let cols = self.pinned_cols();
                    let next = if is_page {
                        let row_delta = delta.signum() * isize::try_from(cols * 2).unwrap_or(6);
                        clamp_step(self.pinned_selected, len, row_delta)
                    } else {
                        step_grid_vertical(self.pinned_selected, len, cols, delta)
                    };
                    self.pinned_selected = next;
                    if let Some(tx) = tx {
                        let key = pinned_tile_key(&self.pinned_tiles[next].item_id);
                        tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, key);
                    }
                }
            },
            ViewMode::Browse { .. } => {
                let len = self.browse_rows.len();
                if len == 0 {
                    return;
                }
                let next = if is_page {
                    clamp_step(self.browse_selected, len, delta)
                } else {
                    wrap_step(self.browse_selected, len, delta)
                };
                self.browse_selected = next;
                if let Some(tx) = tx {
                    tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(next));
                }
            }
        }
    }

    /// Activates the currently selected item in Search, Home, or Browse mode.
    pub fn activate_selected(&mut self, tx: Option<&mut Tx>) {
        self.activate_selected_with_confirm(false, tx);
    }

    /// Activates the currently selected item in Search, Home, or Browse mode, forwarding
    /// `skip_confirm` (`true` for `Shift+Enter`) to any triggered session/power action.
    pub fn activate_selected_with_confirm(&mut self, skip_confirm: bool, tx: Option<&mut Tx>) {
        if self.is_searching() {
            self.activate_search_index_with_confirm(self.search_selected, skip_confirm, tx);
            return;
        }
        match &self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => {
                    self.activate_tree_row_with_confirm(self.tree_selected, skip_confirm, tx);
                }
                HomeFocus::Pinned => {
                    self.activate_pinned_tile_with_confirm(self.pinned_selected, skip_confirm, tx);
                }
            },
            ViewMode::Browse { .. } => {
                self.activate_browse_index_with_confirm(self.browse_selected, skip_confirm, tx);
            }
        }
    }

    /// Activates a row in the Home left-column menu tree.
    pub fn activate_tree_row(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_tree_row_with_confirm(idx, false, tx);
    }

    /// Activates a row in the Home left-column menu tree, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_tree_row_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(row) = self.tree_rows.get(idx).cloned() else {
            return;
        };
        self.context_menu = None;
        match row.row_kind {
            TreeRowKind::RecentFolder => {
                self.recent_expanded = !self.recent_expanded;
                self.rebuild_tree_rows();
                self.clamp_selections();
            }
            TreeRowKind::RecentFile(file) => {
                self.open_file_path(&file.path, tx);
            }
            TreeRowKind::Menu => {
                if row.item_id == RELOAD_THEME_ITEM_ID {
                    self.trigger_reload_theme();
                    return;
                }
                if row.is_folder {
                    match row.action_kind {
                        LauncherActionKind::BuiltInRoute {
                            route: BuiltInMenuRoute::Apps,
                        } => self.open_route("apps", tx),
                        LauncherActionKind::BuiltInRoute {
                            route: BuiltInMenuRoute::Windows,
                        } => self.open_route("windows", tx),
                        LauncherActionKind::BuiltInRoute {
                            route: BuiltInMenuRoute::Recent,
                        } => self.open_route("recent", tx),
                        _ => self.enter_menu_folder(&row.target, &row.item_id, tx),
                    }
                    return;
                }
                self.execute_launcher_action(&row.item_id, &row.action_kind, skip_confirm, tx);
            }
        }
    }

    /// Activates the pinned quick-launch tile at `idx` (`0..=8` correspond to `Alt+1..9`).
    pub fn activate_pinned_tile(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_pinned_tile_with_confirm(idx, false, tx);
    }

    /// Activates the pinned quick-launch tile at `idx`, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_pinned_tile_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(tile) = self.pinned_tiles.get(idx).cloned() else {
            return;
        };
        self.activate_item_by_id_with_confirm(&tile.item_id, skip_confirm, tx);
    }

    /// Activates any item in [`MenuTree`] by its `item_id`.
    pub fn activate_item_by_id(&mut self, item_id: &str, tx: Option<&mut Tx>) {
        self.activate_item_by_id_with_confirm(item_id, false, tx);
    }

    /// Activates any item in [`MenuTree`] by its `item_id`, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_item_by_id_with_confirm(
        &mut self,
        item_id: &str,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        self.context_menu = None;
        if item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        let Some(entry) = self.launcher.menu_tree.get(item_id).cloned() else {
            return;
        };
        if entry.is_container() {
            let target = entry.open_target().to_owned();
            self.open_route(&target, tx);
            return;
        }
        self.execute_launcher_action(&entry.id, &entry.action_kind, skip_confirm, tx);
    }

    /// Activates a row in the [`ViewMode::Browse`] list.
    pub fn activate_browse_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_browse_index_with_confirm(idx, false, tx);
    }

    /// Activates a row in the [`ViewMode::Browse`] list, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_browse_index_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(row) = self.browse_rows.get(idx).cloned() else {
            return;
        };
        self.activate_display_row(&row, skip_confirm, tx);
    }

    /// Activates a row in the full-width ranked search list.
    pub fn activate_search_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_search_index_with_confirm(idx, false, tx);
    }

    /// Activates a row in the full-width ranked search list, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_search_index_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(entry) = self.search_rows.get(idx).cloned() else {
            return;
        };
        self.activate_display_row(&entry.row, skip_confirm, tx);
    }

    fn activate_display_row(&mut self, row: &DisplayRow, skip_confirm: bool, tx: Option<&mut Tx>) {
        self.context_menu = None;
        if row.item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        if matches!(row.kind, MenuKind::Menu | MenuKind::Link) {
            let target = if row.target.is_empty() {
                row.item_id.clone()
            } else {
                row.target.clone()
            };
            let prev = self.active_menu.clone();
            let mut stack = self.nav_stack.clone();
            if stack.last().map(String::as_str) != Some(prev.as_str()) {
                stack.push(prev);
            }
            self.query.clear();
            self.enter_browse_route(&target, stack);
            self.browse_selected = 0;
            self.active_route_key = Some(self.current_route_key());
            self.rebuild_all();
            if let Some(tx) = tx {
                tx.focus(QUERY_FIELD_KEY, true);
            }
            return;
        }
        self.execute_launcher_action(&row.item_id, &row.action_kind, skip_confirm, tx);
    }

    /// Triggers a session/power action by [`PowerActionKind`], routing destructive actions
    /// (`Logout`, `Suspend`, `Reboot`, `Shutdown`) through the unified confirmation prompt when
    /// `self.config.confirm_power_actions` is enabled and executing `Lock` immediately.
    pub fn trigger_power_action(&mut self, action: PowerActionKind, tx: Option<&mut Tx>) {
        let skip_confirm =
            matches!(action, PowerActionKind::Lock) || !self.config.confirm_power_actions;
        self.trigger_power_action_with_confirm(action, skip_confirm, tx);
    }

    /// Triggers a session/power action by [`PowerActionKind`] with explicit confirmation bypass
    /// control (`skip_confirm = true` for `Lock`, `Shift+Enter`, `Shift`-click, or when
    /// `self.config.confirm_power_actions == false`).
    ///
    /// Dismisses the launcher first and emits [`ShellAction::RequestSessionAction`].
    pub fn trigger_power_action_with_confirm(
        &mut self,
        action: PowerActionKind,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let session_action = session_power_action_for(action);
        let effective_skip_confirm = skip_confirm
            || !self.config.confirm_power_actions
            || matches!(action, PowerActionKind::Lock);
        self.dismiss(tx);
        self.queue_action(ShellAction::RequestSessionAction {
            action: session_action,
            skip_confirm: effective_skip_confirm,
        });
    }

    /// Emits [`ShellAction::ReloadTheme`] and updates the footer feedback hint.
    pub fn trigger_reload_theme(&mut self) {
        self.status_hint = Some("Reloaded theme".to_owned());
        self.queue_action(ShellAction::ReloadTheme);
    }

    /// Emits [`ShellAction::OpenSettings`] (`None`) and dismisses the launcher.
    pub fn trigger_open_settings(&mut self, tx: Option<&mut Tx>) {
        self.queue_action(ShellAction::OpenSettings(None));
        self.dismiss(tx);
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

    fn command_runner_completion_candidate(&self) -> Option<String> {
        let extract_candidate = |entry: &SearchRow| -> Option<String> {
            let row = &entry.row;
            if row.kind != MenuKind::Command || row.item_id == "cmd.run" {
                return None;
            }
            if !row.item_id.starts_with("cmd.path.") && !row.item_id.starts_with("cmd.history.") {
                return None;
            }
            match &row.action_kind {
                LauncherActionKind::RunCommand { command, .. } if !command.trim().is_empty() => {
                    Some(command.trim().to_owned())
                }
                _ => {
                    let trimmed = row.label.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }
            }
        };

        if let Some(selected) = self.search_rows.get(self.search_selected)
            && let Some(cmd) = extract_candidate(selected)
        {
            return Some(cmd);
        }

        let mut fallback: Option<String> = None;
        for entry in &self.search_rows {
            if let Some(cmd) = extract_candidate(entry) {
                if format!("> {cmd} ") != self.query.text {
                    return Some(cmd);
                }
                if fallback.is_none() {
                    fallback = Some(cmd);
                }
            }
        }
        fallback
    }

    fn try_copy_calculator_row(&mut self, tx: &Tx) -> bool {
        let Some(entry) = self
            .selected_search_row()
            .filter(|entry| entry.row.kind == MenuKind::Calculator)
            .cloned()
        else {
            return false;
        };
        if !tx.key_repeat() {
            let (value, feedback) = match &entry.row.action_kind {
                LauncherActionKind::CopyText { value, feedback } => {
                    (value.clone(), feedback.clone())
                }
                _ => (
                    entry.row.label.clone(),
                    format!("Copied {}", entry.row.label),
                ),
            };
            self.status_hint = Some(feedback.clone());
            self.queue_action(ShellAction::CopyToClipboard {
                text: value,
                feedback,
            });
        }
        true
    }

    fn open_file_path(&mut self, path: &Path, tx: Option<&mut Tx>) {
        self.queue_action(ShellAction::OpenFile(path.to_string_lossy().into_owned()));
        self.dismiss(tx);
    }

    fn execute_launcher_action(
        &mut self,
        item_id: &str,
        action: &LauncherActionKind,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        if item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        match action {
            LauncherActionKind::LaunchApp { exec, terminal, .. } => {
                let argv = parse_exec_argv(exec);
                if let Some((program, args)) = argv.split_first() {
                    self.queue_action(ShellAction::LaunchApp {
                        program: program.clone(),
                        args: args.to_vec(),
                        terminal: *terminal,
                    });
                    self.dismiss(tx);
                }
            }
            LauncherActionKind::FocusWindow { window_id } => {
                self.queue_action(ShellAction::FocusWindow(*window_id));
                self.dismiss(tx);
            }
            LauncherActionKind::OpenFile { path } => {
                self.open_file_path(path, tx);
            }
            LauncherActionKind::SwitchTheme { preset } => {
                self.active_theme_name = preset.clone();
                if let Some((_, tokens)) = kylver_services::resolve_theme_default(preset) {
                    let prev_hover_width = self.look.scrollbar_hover_width;
                    self.look = KylverLook::from_tokens(&tokens)
                        .with_scrollbar_hover_width(prev_hover_width);
                }
                self.status_hint = Some(format!("Applied theme {preset}"));
                self.rebuild_tree_rows();
                self.queue_action(ShellAction::ApplyThemePreset(preset.clone()));
            }
            LauncherActionKind::OpenModal { modal_id } => {
                self.queue_action(ShellAction::open_modal(modal_id.clone()));
                self.dismiss(tx);
            }
            LauncherActionKind::OpenSettings { page } => {
                self.queue_action(ShellAction::OpenSettings(page.clone()));
                self.dismiss(tx);
            }
            LauncherActionKind::PowerAction { action } => {
                self.trigger_power_action_with_confirm(*action, shift_held, tx);
            }
            LauncherActionKind::Submenu { target } => {
                self.open_route(target, tx);
            }
            LauncherActionKind::BuiltInRoute { route } => {
                self.open_route(route.as_str(), tx);
            }
            LauncherActionKind::CopyText { value, feedback } => {
                self.queue_action(ShellAction::CopyToClipboard {
                    text: value.clone(),
                    feedback: feedback.clone(),
                });
                self.dismiss(tx);
                self.status_hint = Some(feedback.clone());
            }
            LauncherActionKind::RunCommand { command, terminal } => {
                self.queue_action(ShellAction::RunCommand {
                    command: command.clone(),
                    terminal: *terminal || shift_held,
                });
                self.dismiss(tx);
            }
        }
    }

    /// Primary keyboard handler invoked from the focused search `text_input`.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.query.is_composing() {
            return false;
        }

        let mods = ev.mods;
        let plain_or_shift = !(mods.ctrl || mods.alt || mods.cmd || mods.logo);

        // Escape: close context menu -> clear non-empty query -> dismiss launcher.
        if ev.key == Key::Escape {
            if !tx.key_repeat() {
                if self.context_menu.is_some() {
                    self.close_context_menu();
                    tx.focus(QUERY_FIELD_KEY, true);
                } else if !self.query.text.is_empty() {
                    self.clear_query(Some(tx));
                } else {
                    self.dismiss(Some(tx));
                }
            }
            return true;
        }

        // Alt+1..9 quick-launches pinned slots 0..=8 from any view mode.
        if mods.alt && !mods.ctrl && !mods.cmd && !mods.logo {
            let slot_idx = match &ev.key {
                Key::Text(ch) if ch.len() == 1 => {
                    ch.chars().next().and_then(alt_digit_to_pin_index)
                }
                _ => None,
            }
            .or_else(|| tx.key_base().and_then(alt_digit_to_pin_index))
            .or_else(|| tx.physical_key().and_then(physical_digit_to_pin_index));

            if let Some(slot_idx) = slot_idx {
                if !tx.key_repeat() {
                    self.activate_pinned_tile(slot_idx, Some(tx));
                }
                return true;
            }
        }

        // Ctrl shortcuts: calculator copy (C), navigation (N/P/J/K), query clear (U/W),
        // reload theme (R), open settings (,).
        if mods.ctrl && !mods.alt && !mods.cmd && !mods.logo {
            match &ev.key {
                Key::Text(ch) if ch.eq_ignore_ascii_case("c") || ch == "\u{3}" => {
                    if self.query.anchor == self.query.focus && self.try_copy_calculator_row(tx) {
                        return true;
                    }
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("n") || ch.eq_ignore_ascii_case("j") => {
                    self.step_selection(1, Some(tx));
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("p") || ch.eq_ignore_ascii_case("k") => {
                    self.step_selection(-1, Some(tx));
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("u") => {
                    self.clear_query(Some(tx));
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("w") => {
                    self.delete_query_word(Some(tx));
                    return true;
                }
                Key::Text(ch) if ch.eq_ignore_ascii_case("r") => {
                    if !tx.key_repeat() {
                        self.trigger_reload_theme();
                    }
                    return true;
                }
                Key::Text(ch) if ch == "," => {
                    if !tx.key_repeat() {
                        self.trigger_open_settings(Some(tx));
                    }
                    return true;
                }
                _ if tx
                    .key_base()
                    .is_some_and(|ch| ch.eq_ignore_ascii_case(&'c'))
                    || tx.physical_key() == Some(PhysicalKeyCode::KeyC) =>
                {
                    if self.query.anchor == self.query.focus && self.try_copy_calculator_row(tx) {
                        return true;
                    }
                }
                _ if tx.key_base() == Some(',')
                    || tx.physical_key() == Some(PhysicalKeyCode::Comma) =>
                {
                    if !tx.key_repeat() {
                        self.trigger_open_settings(Some(tx));
                    }
                    return true;
                }
                _ => {}
            }
        }

        match ev.key {
            Key::Tab if plain_or_shift => {
                if self.is_command_mode() && !mods.shift {
                    if !tx.key_repeat() {
                        self.complete_command_runner(Some(tx));
                    }
                } else if matches!(self.mode, ViewMode::Home) && !self.is_searching() {
                    self.home_focus = match self.home_focus {
                        HomeFocus::Menu if !self.pinned_tiles.is_empty() => HomeFocus::Pinned,
                        HomeFocus::Menu | HomeFocus::Pinned => HomeFocus::Menu,
                    };
                } else {
                    let delta = if mods.shift { -1 } else { 1 };
                    self.step_selection(delta, Some(tx));
                }
                true
            }
            Key::Down if plain_or_shift => {
                self.step_selection(1, Some(tx));
                true
            }
            Key::Up if plain_or_shift => {
                self.step_selection(-1, Some(tx));
                true
            }
            Key::PageDown if plain_or_shift => {
                self.step_selection(PAGE_STEP, Some(tx));
                true
            }
            Key::PageUp if plain_or_shift => {
                self.step_selection(-PAGE_STEP, Some(tx));
                true
            }
            Key::Enter if plain_or_shift => {
                if !tx.key_repeat() {
                    self.activate_selected_with_confirm(mods.shift, Some(tx));
                }
                true
            }
            Key::Right if plain_or_shift && self.query.text.is_empty() => {
                self.handle_right_nav(Some(tx))
            }
            Key::Left if plain_or_shift && self.query.text.is_empty() => {
                self.handle_left_nav(Some(tx))
            }
            Key::Backspace if plain_or_shift && self.query.text.is_empty() => {
                if !tx.key_repeat() {
                    self.navigate_back(Some(tx));
                }
                true
            }
            _ => false,
        }
    }

    /// Fallback Rune `on_key` handler invoked when a key arrives while [`QUERY_FIELD_KEY`] does not
    /// yet hold focus (for example, on the very first keypress after showing the panel).
    pub fn handle_fallback_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        tx.focus(QUERY_FIELD_KEY, true);
        if self.handle_key(ev, tx) {
            return true;
        }
        let mods = ev.mods;
        if !(mods.ctrl || mods.alt || mods.cmd || mods.logo) {
            match &ev.key {
                Key::Text(ch) if !ch.is_empty() && !ch.chars().all(char::is_control) => {
                    self.append_query_text(ch);
                    return true;
                }
                Key::Backspace => {
                    return self.pop_query_char();
                }
                _ => {}
            }
        }
        false
    }

    fn handle_right_nav(&mut self, tx: Option<&mut Tx>) -> bool {
        match &self.mode {
            ViewMode::Home => match self.home_focus {
                HomeFocus::Menu => {
                    if let Some(row) = self.tree_rows.get(self.tree_selected).cloned() {
                        match row.row_kind {
                            TreeRowKind::RecentFolder => {
                                if !self.recent_expanded {
                                    self.recent_expanded = true;
                                    self.context_menu = None;
                                    self.rebuild_tree_rows();
                                    self.clamp_selections();
                                    return true;
                                }
                            }
                            TreeRowKind::Menu if row.is_folder => {
                                self.activate_tree_row(self.tree_selected, tx);
                                return true;
                            }
                            _ => {}
                        }
                    }
                    if !self.pinned_tiles.is_empty() {
                        self.home_focus = HomeFocus::Pinned;
                        return true;
                    }
                    false
                }
                HomeFocus::Pinned => {
                    if !self.pinned_tiles.is_empty()
                        && self.pinned_selected + 1 < self.pinned_tiles.len()
                    {
                        self.pinned_selected += 1;
                        if let Some(tx) = tx {
                            let key =
                                pinned_tile_key(&self.pinned_tiles[self.pinned_selected].item_id);
                            tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, key);
                        }
                    }
                    true
                }
            },
            ViewMode::Browse { .. } => {
                if let Some(row) = self.browse_rows.get(self.browse_selected)
                    && matches!(row.kind, MenuKind::Menu | MenuKind::Link)
                {
                    self.activate_browse_index(self.browse_selected, tx);
                    return true;
                }
                false
            }
        }
    }

    fn handle_left_nav(&mut self, tx: Option<&mut Tx>) -> bool {
        match &self.mode {
            ViewMode::Home => {
                if self.home_focus == HomeFocus::Pinned {
                    let cols = self.pinned_cols();
                    if self.pinned_selected.is_multiple_of(cols) {
                        self.home_focus = HomeFocus::Menu;
                    } else {
                        self.pinned_selected -= 1;
                        if let Some(tx) = tx
                            && let Some(tile) = self.pinned_tiles.get(self.pinned_selected)
                        {
                            tx.scroll_into_view_in(
                                PINNED_VIEWPORT_KEY,
                                pinned_tile_key(&tile.item_id),
                            );
                        }
                    }
                    return true;
                }
                self.navigate_back(tx)
            }
            ViewMode::Browse { .. } => self.navigate_back(tx),
        }
    }
}

/// Computes the automatic top inset for the launcher from a top-docked status bar (`0.0` when
/// the bar is positioned on any other edge).
fn compute_bar_top_inset(snapshot: &ShellSnapshot) -> f32 {
    if snapshot.config.bar.position != BarPosition::Top {
        return 0.0;
    }
    let thickness = (snapshot.theme.tokens.space.bar_height * snapshot.config.bar.bar_height_scale)
        .clamp(24.0, 96.0);
    let floating_y = if snapshot.config.bar.floating {
        snapshot.config.bar.floating_margin_y.max(0.0)
    } else {
        0.0
    };
    thickness + floating_y
}

/// Ensures the built-in `"appearance.reload-theme"` action is present under `"appearance"`.
fn augment_menu_tree(tree: &mut MenuTree) {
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

fn route_display_label(tree: &MenuTree, route: &str) -> String {
    match route {
        "root" => "Home".to_owned(),
        "apps" => "Apps".to_owned(),
        "windows" => "Open Windows".to_owned(),
        "recent" => "Recent".to_owned(),
        "themes" => "Themes".to_owned(),
        "power" => "Power".to_owned(),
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

fn canonical_key_for_resolved(resolved: &ResolvedRoute) -> String {
    match resolved {
        ResolvedRoute::BuiltInRoute(route) => canonical_key_for_route(route.as_str()),
        ResolvedRoute::Submenu(path) => path.last().map_or_else(
            || canonical_key_for_route("root"),
            |id| canonical_key_for_route(id),
        ),
        ResolvedRoute::Action { item_id, .. } => format!("action:{item_id}"),
        ResolvedRoute::ModalRedirect { modal_id, .. } => format!("modal:{modal_id}"),
    }
}

fn canonical_key_for_route(route: &str) -> String {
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

/// Maps `Alt+1`..`Alt+9` characters to pinned tile indices `0..=8`.
#[must_use]
pub const fn alt_digit_to_pin_index(ch: char) -> Option<usize> {
    match ch {
        '1'..='9' => Some((ch as u8 - b'1') as usize),
        _ => None,
    }
}

/// Maps physical top-row digit keys `Digit1`..`Digit9` to pinned tile indices `0..=8`.
#[must_use]
pub const fn physical_digit_to_pin_index(code: PhysicalKeyCode) -> Option<usize> {
    match code {
        PhysicalKeyCode::Digit1 => Some(0),
        PhysicalKeyCode::Digit2 => Some(1),
        PhysicalKeyCode::Digit3 => Some(2),
        PhysicalKeyCode::Digit4 => Some(3),
        PhysicalKeyCode::Digit5 => Some(4),
        PhysicalKeyCode::Digit6 => Some(5),
        PhysicalKeyCode::Digit7 => Some(6),
        PhysicalKeyCode::Digit8 => Some(7),
        PhysicalKeyCode::Digit9 => Some(8),
        _ => None,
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

fn active_theme_slug_from_snapshot(snap: &ShellSnapshot) -> String {
    let preset = snap.theme.active_preset.trim();
    if !preset.is_empty() {
        preset.to_owned()
    } else {
        snap.theme.tokens.name.clone()
    }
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

fn step_grid_vertical(current: usize, len: usize, cols: usize, delta: isize) -> usize {
    if len == 0 || cols == 0 {
        return 0;
    }
    if delta < 0 {
        if current >= cols {
            current - cols
        } else {
            let col = current % cols;
            let last_row = (len - 1) / cols;
            let candidate = last_row * cols + col;
            if candidate < len {
                candidate
            } else {
                candidate.saturating_sub(cols).min(len - 1)
            }
        }
    } else if current + cols < len {
        current + cols
    } else {
        let col = current % cols;
        col.min(len - 1)
    }
}
