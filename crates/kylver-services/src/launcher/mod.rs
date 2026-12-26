// SPDX-License-Identifier: MIT

//! Pure-Rust Kylver launcher providers: `.desktop` application scanner, open windows, XDG
//! `recently-used.xbel`, persistent `pins.toml`, built-in menu tree, multi-tier ranked search,
//! and detached launching.

pub mod actions;
pub mod app_overrides;
pub mod apps;
pub mod calculator;
pub mod command_runner;
pub mod conflicts;
pub mod file_index;
pub mod fzf;
pub mod history;
pub mod luau_provider;
pub mod model;
pub mod pin_slots;
pub mod pins;
pub mod provider;
mod provider_context;
mod provider_routing;
pub mod recent;
pub mod routes;
pub mod search;
pub mod search_providers;
pub mod settings_pages;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::WindowSummary;

use crate::config::LauncherConfig;
use crate::icon_lookup::XdgIconCache;
use crate::theme::{ThemePaletteSummary, bundled_preset_names, bundled_presets, preset_by_name};

pub use actions::{
    build_command_line_with_env, build_desktop_app_command, build_exec_command,
    build_open_file_command, detect_terminal_command, open_recent_file, parse_exec_argv,
    reap_exited_children, spawn_command_line_with_env, spawn_desktop_app, spawn_exec,
};
pub use app_overrides::{
    APP_OVERRIDES_VERSION, AppColorPreset, AppColorValue, AppIconOverride, AppOverride,
    AppOverrideStore, EMOJI_ICON_PREFIX, MAX_EMOJI_BYTES, ResolvedAppAppearance,
    apply_app_overrides_to_menu_tree, custom_emoji_from_icon, default_app_overrides_path,
    format_hex_rgb, normalize_display_name, normalize_hex_rgb, parse_hex_rgb_bytes,
    resolve_app_appearance, valid_app_desktop_id, validate_display_name,
};
pub use apps::{
    classify_app_badge, load_desktop_apps, load_desktop_apps_from, parse_desktop_file, slugify,
    strip_desktop_field_codes, xdg_application_dirs,
};
pub use calculator::{
    CALCULATOR_PROVIDER_ID, CALCULATOR_PROVIDER_PRIORITY, CALCULATOR_RESULT_SCORE, CalcDiagnostic,
    CalcError, CalcResult, CalculatorProvider, MAX_EXPRESSION_BYTES, MAX_RECURSION_DEPTH,
    evaluate_expression, evaluate_query, is_implicit_calc_query,
};
pub use command_runner::{
    COMMAND_RUNNER_PROVIDER_ID, COMMAND_RUNNER_PROVIDER_PRIORITY, CommandHistoryEntry,
    CommandHistoryStore, CommandRunnerProvider, MAX_COMMAND_HISTORY, PathExecutableIndex,
    build_command_runner_rows, default_command_history_path, parse_command_runner_query,
    scan_path_executables, scan_path_executables_from,
};
pub use conflicts::{
    ConflictFallback, LAUNCHER_CONFLICT_MANAGE_ACTION_KEY, LauncherProviderDiagnostics,
    ProviderConflictDiagnostic, ProviderRuntimeDiagnostic,
};
pub use file_index::{
    DEFAULT_FILE_INDEX_BUDGET, DEFAULT_FILE_INDEX_MAX_DEPTH, DEFAULT_FILE_INDEX_MAX_ENTRIES,
    FileIndex, FileIndexLimits, IndexedFile, IndexedFileMatch,
};
pub use fzf::{FzfMatch, compare_match_score, fzf_score, fzf_score_token};
pub use history::{
    LAUNCHER_HISTORY_MAX_ENTRIES, LAUNCHER_HISTORY_MAX_TOTAL_RANK, LAUNCHER_HISTORY_VERSION,
    LauncherHistoryData, LauncherHistoryEntry, LauncherHistoryStore, default_launcher_history_path,
    frecency_boost,
};
pub use luau_provider::{
    DEFAULT_SEARCH_RESULT_LIMIT, LuauSearchProvider, SEARCH_PROVIDERS_DIR_ENV_VAR,
    SearchProviderPolicy, build_provider_registry_from_dirs,
    build_provider_registry_from_dirs_with_policy, build_provider_registry_from_dirs_with_settings,
    discover_search_provider_dirs, load_single_luau_provider, search_provider_policy,
};
pub use model::{
    AppBadge, BuiltInMenuRoute, CALCULATOR_ITEM_ID_PREFIX, DesktopApp, DisplayRow,
    LauncherActionKind, MenuItem, MenuKind, MenuTree, OpenWindowEntry, PowerActionKind, RecentFile,
    RowSection,
};
pub use pins::{
    MAX_PIN_SHORTCUT_SLOTS, PIN_SLOT_DIGITS, PIN_SLOT_LABELS, PinEntry, PinStore, PinTarget,
    PinnedChild, RemovedPin, ResolvedPin, assign_pin_shortcut_slots, default_pins_path,
    digit_to_pin_index, pin_slot_digit, pin_slot_label, pin_slot_shortcut,
};
pub use provider::{
    DEFAULT_PROVIDER_PRIORITY, ProviderRegistry, SearchContext, SearchFeatures, SearchProvider,
};
pub use recent::{
    RecentFilesStatus, default_recent_xbel_path, format_relative_time, load_recent_files,
    load_recent_files_with_status, parse_iso8601_unix, parse_recent_xbel, remove_recent_file,
    remove_recent_xbel_entry,
};
pub use routes::{
    RELOAD_THEME_ITEM_ID, ResolvedRoute, build_kylver_menu_tree, ensure_reload_theme_item,
    parse_route_input, resolve_route,
};
pub use search::{
    DisplayRowRequest, build_display_rows, fuzzy_subsequence_score, leaf_id_for, matches_query,
    name_search_text, search_launcher, search_score, searchable_token,
};
pub use search_providers::{
    APPS_PROVIDER_ID, APPS_PROVIDER_PRIORITY, AppsProvider, MENU_PROVIDER_ID,
    MENU_PROVIDER_PRIORITY, MENU_TREE_PROVIDER_ID, MENU_TREE_PROVIDER_PRIORITY, MenuProvider,
    MenuTreeProvider, OPEN_WINDOW_PROVIDER_ID, OPEN_WINDOW_PROVIDER_PRIORITY, OpenWindowProvider,
    RECENT_FILE_PROVIDER_ID, RECENT_FILE_PROVIDER_PRIORITY, RecentFileProvider, built_in_registry,
};
pub use settings_pages::{
    SETTINGS_DESTINATIONS, SettingsDestination, direct_launcher_settings_destinations,
    resolve_settings_page_slug,
};

fn bundled_theme_palettes() -> BTreeMap<String, ThemePaletteSummary> {
    bundled_presets()
        .into_iter()
        .map(|tokens| {
            let palette = ThemePaletteSummary::from_tokens(&tokens);
            (tokens.name, palette)
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LauncherRefreshReport {
    pub completed: bool,
    pub apps: usize,
    pub windows: usize,
    pub recent: usize,
    pub recent_status: RecentFilesStatus,
    pub errors: Vec<String>,
}

/// Immutable reactive snapshot of launcher data maintained inside [`crate::ShellSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherSnapshot {
    /// Installed `.desktop` applications sorted alphabetically.
    pub apps: Vec<DesktopApp>,
    /// Currently open compositor windows mirrored from the compositor snapshot.
    pub open_windows: Vec<OpenWindowEntry>,
    /// Recently opened local files loaded from XDG `recently-used.xbel`.
    pub recent_files: Vec<RecentFile>,
    pub recent_files_status: RecentFilesStatus,
    /// Persistent user pins (seeded with sensible defaults when `pins.toml` does not exist).
    pub pins: PinStore,
    pub app_overrides: AppOverrideStore,
    /// Built-in Kylver menu tree populated with apps and bundled theme presets.
    pub menu_tree: MenuTree,
    /// Derived 15-color palette summaries keyed by theme slug (bundled dark/light presets,
    /// system themes, and custom user themes) for inline theme color previews.
    pub theme_palettes: BTreeMap<String, ThemePaletteSummary>,
    /// Persistent MRU history for the `>` command runner (`command-history.json`).
    pub command_history: CommandHistoryStore,
    /// Cached deduplicated sorted `$PATH` executable basenames for `>` command completion.
    pub path_executables: Vec<String>,
    pub launcher_history: LauncherHistoryStore,
    pub file_index: FileIndex,
    pub provider_diagnostics: LauncherProviderDiagnostics,
}

pub struct SearchRequest<'a> {
    pub registry: &'a ProviderRegistry,
    pub active_menu: &'a str,
    pub query: &'a str,
    pub cfg: &'a LauncherConfig,
    pub now_unix: u64,
}

pub(crate) struct LoadFromParams<'a, S: AsRef<str>> {
    pub(crate) app_dirs: &'a [PathBuf],
    pub(crate) pins: Option<PinStore>,
    pub(crate) app_overrides: Option<AppOverrideStore>,
    pub(crate) recent_xbel_path: Option<&'a Path>,
    pub(crate) max_recent: usize,
    pub(crate) windows: &'a [WindowSummary],
    pub(crate) icon_cache: Option<&'a XdgIconCache>,
    pub(crate) theme_names: &'a [S],
}

impl Default for LauncherSnapshot {
    fn default() -> Self {
        Self::offline()
    }
}

impl LauncherSnapshot {
    /// Creates an empty deterministic offline snapshot containing only the built-in menu tree.
    #[must_use]
    pub fn offline() -> Self {
        let menu_tree = build_kylver_menu_tree(&[], bundled_preset_names());
        Self {
            apps: Vec::new(),
            open_windows: Vec::new(),
            recent_files: Vec::new(),
            recent_files_status: RecentFilesStatus::Empty,
            pins: PinStore::default(),
            app_overrides: AppOverrideStore::default(),
            menu_tree,
            theme_palettes: bundled_theme_palettes(),
            command_history: CommandHistoryStore::default(),
            path_executables: Vec::new(),
            launcher_history: LauncherHistoryStore::in_memory(),
            file_index: FileIndex::empty(),
            provider_diagnostics: LauncherProviderDiagnostics::default(),
        }
    }

    /// Scans apps, pins, and recent files from explicit paths (isolated from host `$HOME` /
    /// `XDG_*` when explicit paths are supplied).
    #[must_use]
    pub fn load_from(
        app_dirs: &[PathBuf],
        pins_path: Option<&Path>,
        recent_xbel_path: Option<&Path>,
        max_recent: usize,
        windows: &[WindowSummary],
        icon_cache: Option<&XdgIconCache>,
    ) -> Self {
        Self::load_from_with_themes(
            app_dirs,
            pins_path,
            recent_xbel_path,
            max_recent,
            windows,
            icon_cache,
            bundled_preset_names(),
        )
    }

    /// Scans apps, pins, and recent files from explicit paths while populating
    /// `Appearance › Themes` with `theme_names`.
    #[must_use]
    pub fn load_from_with_themes<S: AsRef<str>>(
        app_dirs: &[PathBuf],
        pins_path: Option<&Path>,
        recent_xbel_path: Option<&Path>,
        max_recent: usize,
        windows: &[WindowSummary],
        icon_cache: Option<&XdgIconCache>,
        theme_names: &[S],
    ) -> Self {
        let pins = pins_path.map(PinStore::load_or_default).unwrap_or_default();
        Self::load_from_with_loaded_pins(LoadFromParams {
            app_dirs,
            pins: Some(pins),
            app_overrides: None,
            recent_xbel_path,
            max_recent,
            windows,
            icon_cache,
            theme_names,
        })
    }

    pub(crate) fn load_from_with_loaded_pins<S: AsRef<str>>(params: LoadFromParams<'_, S>) -> Self {
        let apps = load_desktop_apps_from(params.app_dirs, params.icon_cache);
        let open_windows: Vec<OpenWindowEntry> = params
            .windows
            .iter()
            .filter(|w| !w.stashed)
            .map(OpenWindowEntry::from)
            .collect();
        let (recent_files, recent_files_status) = match params.recent_xbel_path {
            _ if params.max_recent == 0 => (Vec::new(), RecentFilesStatus::Disabled),
            Some(p) => load_recent_files_with_status(p, params.max_recent),
            None => (Vec::new(), RecentFilesStatus::Empty),
        };
        let pins = match params.pins {
            Some(mut pins) => {
                pins.seed_defaults_from_apps(&apps);
                pins
            }
            None => PinStore::default(),
        };
        let app_overrides = params.app_overrides.unwrap_or_default();
        let mut menu_tree = build_kylver_menu_tree(&apps, params.theme_names);
        apply_app_overrides_to_menu_tree(&mut menu_tree, &apps, &pins, &app_overrides);
        let mut theme_palettes = BTreeMap::new();
        for name in params.theme_names {
            let slug = name.as_ref();
            if let Some(tokens) = preset_by_name(slug) {
                theme_palettes.insert(slug.to_owned(), ThemePaletteSummary::from_tokens(&tokens));
            }
        }
        Self {
            apps,
            open_windows,
            recent_files,
            recent_files_status,
            pins,
            app_overrides,
            menu_tree,
            theme_palettes,
            command_history: CommandHistoryStore::default(),
            path_executables: Vec::new(),
            launcher_history: LauncherHistoryStore::in_memory(),
            file_index: FileIndex::empty(),
            provider_diagnostics: LauncherProviderDiagnostics::default(),
        }
    }

    #[must_use]
    pub fn with_app_overrides(mut self, app_overrides: AppOverrideStore) -> Self {
        self.app_overrides = app_overrides;
        self.apply_app_overrides();
        self
    }

    pub fn apply_app_overrides(&mut self) {
        apply_app_overrides_to_menu_tree(
            &mut self.menu_tree,
            &self.apps,
            &self.pins,
            &self.app_overrides,
        );
    }

    /// Attaches theme palette preview summaries (including custom user and system themes) to this
    /// snapshot.
    #[must_use]
    pub fn with_theme_palettes(
        mut self,
        theme_palettes: BTreeMap<String, ThemePaletteSummary>,
    ) -> Self {
        self.theme_palettes = theme_palettes;
        self
    }

    /// Attaches command-runner history and cached `$PATH` executable basenames to this snapshot.
    #[must_use]
    pub fn with_command_runner_data(
        mut self,
        command_history: CommandHistoryStore,
        path_executables: Vec<String>,
    ) -> Self {
        self.command_history = command_history;
        self.path_executables = path_executables;
        self
    }

    #[must_use]
    pub fn with_launcher_history(mut self, launcher_history: LauncherHistoryStore) -> Self {
        self.launcher_history = launcher_history;
        self
    }

    #[must_use]
    pub fn with_file_index(mut self, file_index: FileIndex) -> Self {
        self.file_index = file_index;
        self
    }

    #[must_use]
    pub fn with_provider_diagnostics(mut self, diagnostics: LauncherProviderDiagnostics) -> Self {
        self.provider_diagnostics = diagnostics;
        self
    }

    /// Searches and builds ordered [`DisplayRow`] results for `active_menu` and `query`.
    #[must_use]
    pub fn search(
        &self,
        active_menu: &str,
        query: &str,
        show_open_windows: bool,
    ) -> Vec<DisplayRow> {
        search_launcher(self, active_menu, query, show_open_windows)
    }

    /// Searches this snapshot through `registry` using the feature flags in `cfg`.
    ///
    /// When `query` is empty after trimming, returns clean browse rows for `active_menu`
    /// (matching [`Self::search`]).
    #[must_use]
    pub fn search_with_registry(
        &self,
        registry: &ProviderRegistry,
        active_menu: &str,
        query: &str,
        cfg: &LauncherConfig,
    ) -> Vec<DisplayRow> {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.search_with_registry_at(&SearchRequest {
            registry,
            active_menu,
            query,
            cfg,
            now_unix,
        })
    }

    #[must_use]
    pub fn search_with_registry_at(&self, req: &SearchRequest<'_>) -> Vec<DisplayRow> {
        if req.query.trim().is_empty() {
            return build_display_rows(&DisplayRowRequest {
                tree: &self.menu_tree,
                pins: &self.pins,
                open_windows: &self.open_windows,
                recent_files: &self.recent_files,
                active_menu: req.active_menu,
                query: "",
                show_open_windows: req.cfg.show_open_windows,
            });
        }
        let ctx = SearchContext::new(
            self,
            req.active_menu,
            req.query,
            SearchFeatures::new(
                req.cfg.show_open_windows,
                req.cfg.enable_calculator,
                req.cfg.enable_command_runner,
            )
            .with_max_recent(req.cfg.max_recent),
        )
        .with_now(req.now_unix);
        req.registry.search(&ctx)
    }

    /// Resolves a route string or JSON payload against [`Self::menu_tree`].
    #[must_use]
    pub fn resolve_route(&self, route: &str) -> ResolvedRoute {
        resolve_route(&self.menu_tree, route)
    }

    /// Looks up a [`DesktopApp`] by either its menu item ID (`"apps.foot"`) or desktop ID
    /// (`"foot"`).
    #[must_use]
    pub fn app_by_id(&self, id: &str) -> Option<&DesktopApp> {
        self.apps
            .iter()
            .find(|app| app.id == id || app.desktop_id == id)
    }

    /// Looks up an [`OpenWindowEntry`] by compositor window ID.
    #[must_use]
    pub fn window_by_id(&self, window_id: u64) -> Option<&OpenWindowEntry> {
        self.open_windows.iter().find(|w| w.window_id == window_id)
    }
}
