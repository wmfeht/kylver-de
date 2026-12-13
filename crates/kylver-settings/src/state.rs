//! Core state model (`SettingsState`), navigation (`SettingsPage`), live [`KylverLook`]
//! synchronization, and mutation helpers for Kylver Desktop Settings.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use kylver_kit::{IconName, KylverLook, ScrollBar};
use kylver_luau::{
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, format_key_chord,
    validate_chord,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    BarBackgroundMode, BarLayoutConfig, BarPosition, BarZone, EditorTarget, LauncherLayout,
    LidCloseAction, NotificationsConfig, PinnedLayout, PowerButtonAction, ShellConfig,
};
use kylver_tokens::{
    MotionOverride, SurfaceEffectsOverride, ThemeOverride, ThemeSnapshot, TransparencyOverride,
    TypeOverride, WallpaperFit,
};
use rune::{Key, KeyEvent, TextEdit, Tx};
use serde_json::Value;

use crate::controls::{NumberFieldState, Range, SliderFieldState, settings_bar};
use crate::font_picker::{self, FontPickerState, FontSlot};
use crate::host::{
    DecorationPackSummary, ExtensionSettingsDescriptor, KeybindEntry, KylverSettingsHost,
    LuauConfigEntry, PinnedItemSummary, SettingsDiagnostics, ThemeCatalogEntry, default_bar_layout,
};
use crate::pages;

/// Active page inside the Kylver Settings window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    /// Theme library, swatches, wallpaper, decoration pack, fonts, shape, scrollbars, glass,
    /// effects & motion.
    #[default]
    Appearance,
    /// Bar edge, background, scale, floating margins, behavior toggles, and 5-zone builder.
    Bar,
    /// StartMenu vs Omacast, pinned layout, open windows, recents, top inset, and `pins.toml`.
    Launcher,
    /// Live D-Bus notification daemon status, DND, test toast, anchor, decks, timeouts, muted apps.
    Notifications,
    /// Declarative keybind chord rebinding (`keybinds.toml`) + `keybinds.luau` editor handoff.
    Keybinds,
    /// Programmatic Luau scripts (layouts, decorations) + installed shell extensions & settings.
    Extensions,
    /// Idle & power timeouts, stay-awake, preferred editor, IPC socket & portal diagnostics.
    System,
    /// Identity card, extension health summary, configuration paths, reload & reset maintenance.
    About,
}

impl SettingsPage {
    /// All eight settings pages in left-rail declaration order.
    pub const ALL: [Self; 8] = [
        Self::Appearance,
        Self::Bar,
        Self::Launcher,
        Self::Notifications,
        Self::Keybinds,
        Self::Extensions,
        Self::System,
        Self::About,
    ];

    /// Parses a case-insensitive page slug or alias (used by CLI, single-instance socket, and
    /// `kylverctl settings [page]`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "appearance" | "theme" | "style" | "themes" => Some(Self::Appearance),
            "bar" | "panel" | "zones" => Some(Self::Bar),
            "launcher" | "startmenu" | "menu" | "pins" => Some(Self::Launcher),
            "notifications" | "notification" | "notif" | "toasts" | "dnd" => {
                Some(Self::Notifications)
            }
            "keybinds" | "keybind" | "keys" | "shortcuts" | "hotkeys" => Some(Self::Keybinds),
            "extensions" | "extension" | "widgets" | "plugins" | "scripts" | "luau" => {
                Some(Self::Extensions)
            }
            "system" | "integrations" | "idle" | "power" | "editor" | "ipc" => Some(Self::System),
            "about" | "diagnostics" | "info" => Some(Self::About),
            _ => None,
        }
    }

    /// Display title rendered in the main topbar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Bar => "Bar",
            Self::Launcher => "Launcher",
            Self::Notifications => "Notifications",
            Self::Keybinds => "Keybinds",
            Self::Extensions => "Extensions & Scripts",
            Self::System => "System & Integrations",
            Self::About => "About & Diagnostics",
        }
    }

    /// Stable canonical slug key used for UI element keys, navigation, and reset scopes.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Bar => "bar",
            Self::Launcher => "launcher",
            Self::Notifications => "notifications",
            Self::Keybinds => "keybinds",
            Self::Extensions => "extensions",
            Self::System => "system",
            Self::About => "about",
        }
    }
}

/// Left-rail navigation item descriptor.
#[derive(Clone, Copy, Debug)]
pub struct NavEntry {
    /// Target settings page.
    pub page: SettingsPage,
    /// Primary rail label.
    pub label: &'static str,
    /// Short muted subtitle underneath the label.
    pub subtitle: &'static str,
    /// Lucide vector icon.
    pub icon: IconName,
}

/// Canonical left-rail navigation entries for all 8 pages.
pub const NAV_ENTRIES: [NavEntry; 8] = [
    NavEntry {
        page: SettingsPage::Appearance,
        label: "Appearance",
        subtitle: "Theme, font, roundness, glow",
        icon: IconName::Palette,
    },
    NavEntry {
        page: SettingsPage::Bar,
        label: "Bar",
        subtitle: "Edge, background, 5-zone layout",
        icon: IconName::Monitor,
    },
    NavEntry {
        page: SettingsPage::Launcher,
        label: "Launcher",
        subtitle: "StartMenu, Omacast, pins",
        icon: IconName::Launcher,
    },
    NavEntry {
        page: SettingsPage::Notifications,
        label: "Notifications",
        subtitle: "Anchor, decks, timeouts, rules",
        icon: IconName::Bell,
    },
    NavEntry {
        page: SettingsPage::Keybinds,
        label: "Keybinds",
        subtitle: "Shortcut chords & keybinds.luau",
        icon: IconName::Keyboard,
    },
    NavEntry {
        page: SettingsPage::Extensions,
        label: "Extensions",
        subtitle: "Luau plugins, layouts, chrome",
        icon: IconName::Code,
    },
    NavEntry {
        page: SettingsPage::System,
        label: "System",
        subtitle: "Idle, power, editor, IPC",
        icon: IconName::Sliders,
    },
    NavEntry {
        page: SettingsPage::About,
        label: "About",
        subtitle: "Versions, paths, diagnostics",
        icon: IconName::Info,
    },
];

/// Polarity filter for the Appearance Theme Library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeFilter {
    /// Show both light and dark themes.
    #[default]
    All,
    /// Show only light themes.
    Light,
    /// Show only dark themes.
    Dark,
}

/// Complete application state owned by `CpuPanelRuntime<SettingsState>`.
pub struct SettingsState {
    /// Decoupled host bridge (`LiveSettingsHost` in production, `InMemorySettingsHost` in tests).
    pub host: Arc<dyn KylverSettingsHost>,
    /// Live derived visual look bundle (`KylverLook::from_tokens_with_focus`).
    pub look: KylverLook,
    /// Cached active theme snapshot.
    pub theme_snapshot: ThemeSnapshot,
    /// Cached Theme Library entries (built-in + custom `.toml` themes).
    pub theme_catalog: Vec<ThemeCatalogEntry>,
    /// Cached `shell.toml` configuration.
    pub shell_config: ShellConfig,
    /// Cached `pins.toml` entries.
    pub pinned_items: Vec<PinnedItemSummary>,
    /// Cached window decoration packs.
    pub decorations: Vec<DecorationPackSummary>,
    /// Cached declarative keybind entries with conflict markers.
    pub keybinds: Vec<KeybindEntry>,
    /// Cached window resize step in logical pixels.
    pub resize_step_px: i32,
    /// Cached lock-screen hardware keybind allowlist policy (`[lockscreen]` in `keybinds.toml`).
    pub lockscreen_keybind_policy: LockscreenKeybindPolicy,
    /// Cached shell extension descriptors.
    pub extensions: Vec<ExtensionSettingsDescriptor>,
    /// Cached programmatic `.luau` config entries.
    pub luau_configs: Vec<LuauConfigEntry>,
    /// Cached runtime and filesystem diagnostics.
    pub diagnostics: SettingsDiagnostics,

    /// Whether the `xdg_toplevel` window currently has compositor activation.
    pub window_active: bool,
    /// Active left-rail settings page.
    pub page: SettingsPage,
    /// Global cross-page search query input.
    pub search_query: TextEdit,
    /// Theme Library search filter input.
    pub theme_query: TextEdit,
    /// Theme Library light/dark filter.
    pub theme_filter: ThemeFilter,
    /// Identifier of any currently open `choice_menu` popover.
    pub open_choice: Option<String>,
    /// Action ID currently recording a new keybind chord (used by Page 5).
    pub recording_keybind: Option<String>,
    /// Monotonic counter incremented whenever a keybind capture button is pressed so pointer
    /// releases outside any capture button can cancel recording cleanly.
    pub(crate) recording_generation: u64,
    /// Armed on pointer release while recording; cleared if a capture button handles the click
    /// during Rune's frame step, otherwise cancels recording immediately afterward.
    pub(crate) pending_recording_cancel: Option<u64>,
    /// Selected extension ID on the Extensions page (used by Page 6 & Bar gear jump).
    pub selected_extension_id: Option<String>,
    /// Expanded Luau traceback panels keyed by extension ID.
    pub expanded_tracebacks: BTreeSet<String>,
    /// Two-step reset-all confirmation state (used by Page 8).
    pub confirm_reset_all: bool,

    /// Searchable Interface (`sans`) font picker state.
    pub font_picker_sans: FontPickerState,
    /// Searchable Monospace (`mono`) font picker state.
    pub font_picker_mono: FontPickerState,

    /// Corner roundness (`0–200%`) numeric stepper.
    pub roundness_field: NumberFieldState,
    /// Base corner radius (`0–16 px`) numeric stepper.
    pub base_radius_field: NumberFieldState,
    /// Expanded scrollbar hover width (`6–24 px`) slider + field.
    pub scrollbar_hover_width: SliderFieldState,
    /// Background transparency (`0–100%`) slider + field.
    pub bg_transparency: SliderFieldState,
    /// Raised surface transparency (`0–100%`) slider + field.
    pub raised_transparency: SliderFieldState,
    /// Frosted backdrop blur (`0–64 px`) slider + field.
    pub backdrop_blur: SliderFieldState,
    /// Unfocused transparency multiplier (`0.00–2.00×`) slider + field.
    pub unfocused_multiplier: SliderFieldState,
    /// Accent glow blur (`0–48 px`) slider + field.
    pub glow_blur: SliderFieldState,
    /// Accent glow spread (`-12..24 px`) slider + field.
    pub glow_spread: SliderFieldState,
    /// Drop shadow blur (`0–48 px`) slider + field.
    pub shadow_blur: SliderFieldState,
    /// Drop shadow spread (`-12..24 px`) slider + field.
    pub shadow_spread: SliderFieldState,
    /// Drop shadow vertical offset (`-24..24 px`) slider + field.
    pub shadow_offset_y: SliderFieldState,
    /// Menu backdrop dimming (`0–100%`) slider + field.
    pub menu_backdrop_dim: SliderFieldState,
    /// Workspace slide gap (`0–128 px`) slider + field.
    pub workspace_slide_gap: SliderFieldState,
    /// Bar height scale (`0.50–2.00×`) slider + field.
    pub bar_height_scale: SliderFieldState,

    /// Main page viewport scrollbar.
    pub page_bar: ScrollBar,
    /// Theme Library inner viewport scrollbar.
    pub theme_bar: ScrollBar,

    /// Keyed text input state map for dynamic settings rows.
    pub text_edits: HashMap<String, TextEdit>,
    /// Keyed transient draft text inputs.
    pub draft_edits: HashMap<String, TextEdit>,
    /// Keyed dynamic slider states for schema controls.
    pub slider_fields: HashMap<String, SliderFieldState>,

    /// Error banner shown at the top of the page when persistence or IPC fails.
    pub save_error: Option<String>,
    /// Informational banner shown after editor launches, reloads, or resets.
    pub status_banner: Option<String>,
    /// Set to `true` when the user closes the window (`Esc` or close button) so the Wayland
    /// `calloop` event loop exits cleanly.
    pub should_close: bool,
    /// Set to `true` when typography families changed externally and need `Tx::set_font_families`.
    pub pending_font_sync: bool,
}

impl SettingsState {
    /// Creates a new [`SettingsState`] populated from `host` and opened on `initial_page`.
    #[must_use]
    pub fn new(host: Arc<dyn KylverSettingsHost>, initial_page: SettingsPage) -> Self {
        let theme_snapshot = host.theme_snapshot();
        let theme_catalog = host.theme_catalog();
        let shell_config = host.shell_config();
        let pinned_items = host.pinned_items();
        let decorations = host.list_decorations();
        let keybinds = host.keybinds();
        let resize_step_px = host.resize_step_px();
        let lockscreen_keybind_policy = host.lockscreen_keybind_policy();
        let extensions = host.list_extensions();
        let luau_configs = host.luau_configs();
        let diagnostics = host.diagnostics();
        let selected_extension_id = extensions.first().map(|e| e.id.clone());

        let look = build_look(&theme_snapshot, &shell_config, true);
        let t = &theme_snapshot.tokens;

        let roundness_pct = f64::from((t.roundness * 100.0).round());
        let bg_trans_pct = f64::from(((1.0 - t.transparency.surface_opacity) * 100.0).round());
        let raised_trans_pct = f64::from(((1.0 - t.transparency.raised_opacity) * 100.0).round());

        Self {
            host,
            look,
            roundness_field: NumberFieldState::new(
                roundness_pct,
                Range::new(0.0, 200.0, 10.0).page(20.0),
            )
            .suffix("%"),
            base_radius_field: NumberFieldState::new(
                f64::from(t.base_radius),
                Range::new(0.0, 16.0, 1.0).page(4.0),
            )
            .suffix("px"),
            scrollbar_hover_width: SliderFieldState::new(
                f64::from(shell_config.scrollbars.hover_width),
                Range::new(6.0, 24.0, 1.0).page(4.0),
                "px",
            ),
            bg_transparency: SliderFieldState::new(
                bg_trans_pct,
                Range::new(0.0, 100.0, 1.0).page(10.0),
                "%",
            ),
            raised_transparency: SliderFieldState::new(
                raised_trans_pct,
                Range::new(0.0, 100.0, 1.0).page(10.0),
                "%",
            ),
            backdrop_blur: SliderFieldState::new(
                f64::from(t.transparency.backdrop_blur),
                Range::new(0.0, 64.0, 1.0).page(8.0),
                "px",
            ),
            unfocused_multiplier: SliderFieldState::new(
                f64::from(t.transparency.unfocused_multiplier),
                Range::new(0.0, 2.0, 0.05).page(0.25),
                "\u{00D7}",
            ),
            glow_blur: SliderFieldState::new(
                f64::from(t.effects.glow_blur),
                Range::new(0.0, 48.0, 1.0).page(8.0),
                "px",
            ),
            glow_spread: SliderFieldState::new(
                f64::from(t.effects.glow_spread),
                Range::new(-12.0, 24.0, 1.0).page(4.0),
                "px",
            ),
            shadow_blur: SliderFieldState::new(
                f64::from(t.effects.shadow_blur),
                Range::new(0.0, 48.0, 1.0).page(8.0),
                "px",
            ),
            shadow_spread: SliderFieldState::new(
                f64::from(t.effects.shadow_spread),
                Range::new(-12.0, 24.0, 1.0).page(4.0),
                "px",
            ),
            shadow_offset_y: SliderFieldState::new(
                f64::from(t.effects.shadow_offset_y),
                Range::new(-24.0, 24.0, 1.0).page(4.0),
                "px",
            ),
            menu_backdrop_dim: SliderFieldState::new(
                f64::from(shell_config.launcher.backdrop_dim),
                Range::new(0.0, 100.0, 1.0).page(10.0),
                "%",
            ),
            workspace_slide_gap: SliderFieldState::new(
                f64::from(t.motion.workspace_slide_gap),
                Range::new(0.0, 128.0, 4.0).page(16.0),
                "px",
            ),
            bar_height_scale: SliderFieldState::new(
                f64::from(shell_config.bar.bar_height_scale),
                Range::new(0.5, 2.0, 0.05).page(0.25),
                "\u{00D7}",
            ),
            theme_snapshot,
            theme_catalog,
            shell_config,
            pinned_items,
            decorations,
            keybinds,
            resize_step_px,
            lockscreen_keybind_policy,
            extensions,
            luau_configs,
            diagnostics,
            window_active: true,
            page: initial_page,
            search_query: TextEdit::new(""),
            theme_query: TextEdit::new(""),
            theme_filter: ThemeFilter::All,
            open_choice: None,
            recording_keybind: None,
            recording_generation: 0,
            pending_recording_cancel: None,
            selected_extension_id,
            expanded_tracebacks: BTreeSet::new(),
            confirm_reset_all: false,
            font_picker_sans: FontPickerState::new(FontSlot::Sans),
            font_picker_mono: FontPickerState::new(FontSlot::Mono),
            page_bar: settings_bar(),
            theme_bar: settings_bar(),
            text_edits: HashMap::new(),
            draft_edits: HashMap::new(),
            slider_fields: HashMap::new(),
            save_error: None,
            status_banner: None,
            should_close: false,
            pending_font_sync: false,
        }
    }

    /// Computes the live [`PanelGlassSpec`] emitted on `kylver_rune_surface_v1.commit_frame` so
    /// the compositor applies frosted-glass backdrop blur and opacity behind the settings window.
    #[must_use]
    pub fn glass_spec(&self) -> PanelGlassSpec {
        let t = &self.look.transparency;
        if !t.enabled {
            return PanelGlassSpec::default();
        }
        let blur_px = if t.frosted_glass && t.backdrop_blur.is_finite() && t.backdrop_blur > 0.0 {
            t.backdrop_blur.round().clamp(0.0, 64.0) as u32
        } else {
            0
        };
        let opacity_u8 = (t.surface_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        PanelGlassSpec {
            blur_px,
            opacity_u8,
        }
    }

    /// Closes both Interface and Monospace font picker popovers.
    pub fn close_font_pickers(&mut self) {
        self.font_picker_sans.close();
        self.font_picker_mono.close();
    }

    /// Switches active page and dismisses open popovers / keybind recording.
    pub fn navigate_to(&mut self, page: SettingsPage) {
        self.page = page;
        self.open_choice = None;
        self.recording_keybind = None;
        self.confirm_reset_all = false;
        self.close_font_pickers();
        self.page_bar.release();
        self.theme_bar.release();
    }

    /// Jumps directly to the Extensions page with `ext_id` selected (used by Bar zone gear icons).
    pub fn open_extension_settings(&mut self, ext_id: &str) {
        self.selected_extension_id = Some(ext_id.to_owned());
        self.navigate_to(SettingsPage::Extensions);
    }

    /// Updates compositor window activation state so the unfocused transparency multiplier applies
    /// live.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        self.rebuild_look();
    }

    /// Applies the active typography families to Rune via `Tx::set_font_families`, preserving
    /// registered Nerd Font fallbacks when supplied by the host.
    pub fn sync_font_families(&self, tx: &mut Tx) {
        let sans = self.theme_snapshot.tokens.typography.sans.as_str();
        let mono = self.theme_snapshot.tokens.typography.mono.as_str();
        if let Some((resolved_sans, resolved_mono)) =
            self.host.resolve_font_families(Some(sans), Some(mono))
        {
            tx.set_font_families(resolved_sans, resolved_mono);
        } else {
            let (fallback_sans, fallback_mono) = self.look.font_families();
            tx.set_font_families(fallback_sans, fallback_mono);
        }
    }

    /// Refreshes all host snapshots, rebuilds [`Self::look`], and syncs numeric/slider controls.
    pub fn refresh_from_host(&mut self) {
        let prev_families = self.look.families.clone();
        self.theme_snapshot = self.host.theme_snapshot();
        self.theme_catalog = self.host.theme_catalog();
        self.shell_config = self.host.shell_config();
        self.pinned_items = self.host.pinned_items();
        self.decorations = self.host.list_decorations();
        self.keybinds = self.host.keybinds();
        self.resize_step_px = self.host.resize_step_px();
        self.lockscreen_keybind_policy = self.host.lockscreen_keybind_policy();
        self.extensions = self.host.list_extensions();
        self.luau_configs = self.host.luau_configs();
        self.diagnostics = self.host.diagnostics();

        if self
            .selected_extension_id
            .as_deref()
            .is_none_or(|id| !self.extensions.iter().any(|e| e.id == id))
        {
            self.selected_extension_id = self.extensions.first().map(|e| e.id.clone());
        }

        self.rebuild_look();
        if self.look.families != prev_families {
            self.pending_font_sync = true;
        }
        self.sync_controls();
    }

    /// Rebuilds [`Self::look`] from [`Self::theme_snapshot`], [`Self::shell_config`], and
    /// [`Self::window_active`].
    pub fn rebuild_look(&mut self) {
        self.look = build_look(&self.theme_snapshot, &self.shell_config, self.window_active);
    }

    /// Syncs all slider and numeric field states from [`Self::theme_snapshot`] and
    /// [`Self::shell_config`] without clobbering focused inputs or actively dragged sliders.
    pub fn sync_controls(&mut self) {
        let t = &self.theme_snapshot.tokens;
        self.roundness_field
            .sync(f64::from((t.roundness * 100.0).round()));
        self.base_radius_field.sync(f64::from(t.base_radius));
        self.scrollbar_hover_width
            .sync(f64::from(self.shell_config.scrollbars.hover_width));
        self.bg_transparency.sync(f64::from(
            ((1.0 - t.transparency.surface_opacity) * 100.0).round(),
        ));
        self.raised_transparency.sync(f64::from(
            ((1.0 - t.transparency.raised_opacity) * 100.0).round(),
        ));
        self.backdrop_blur
            .sync(f64::from(t.transparency.backdrop_blur));
        self.unfocused_multiplier
            .sync(f64::from(t.transparency.unfocused_multiplier));
        self.glow_blur.sync(f64::from(t.effects.glow_blur));
        self.glow_spread.sync(f64::from(t.effects.glow_spread));
        self.shadow_blur.sync(f64::from(t.effects.shadow_blur));
        self.shadow_spread.sync(f64::from(t.effects.shadow_spread));
        self.shadow_offset_y
            .sync(f64::from(t.effects.shadow_offset_y));
        self.menu_backdrop_dim
            .sync(f64::from(self.shell_config.launcher.backdrop_dim));
        self.workspace_slide_gap
            .sync(f64::from(t.motion.workspace_slide_gap));
        self.bar_height_scale
            .sync(f64::from(self.shell_config.bar.bar_height_scale));
    }

    /// Clears unfocused dynamic text/draft/slider caches after resets or reloads.
    pub fn clear_cached_editors(&mut self) {
        self.text_edits.retain(|_, ed| ed.focused);
        self.draft_edits.clear();
        self.slider_fields.retain(|_, sf| sf.slider.dragging());
    }

    /// Clears unfocused dynamic text & slider caches on external config reloads without clobbering
    /// any currently focused text box, draft input, or actively dragged slider.
    pub fn refresh_unfocused_editors(&mut self) {
        self.text_edits.retain(|_, ed| ed.focused);
        self.slider_fields.retain(|_, sf| sf.slider.dragging());
    }

    /// Returns `true` when any text or numeric input inside Settings currently holds keyboard
    /// focus.
    #[must_use]
    pub fn has_focused_text_input(&self) -> bool {
        self.search_query.focused
            || self.theme_query.focused
            || self.font_picker_sans.query_focused()
            || self.font_picker_mono.query_focused()
            || self.roundness_field.edit.focused
            || self.base_radius_field.edit.focused
            || self.scrollbar_hover_width.focused()
            || self.bg_transparency.focused()
            || self.raised_transparency.focused()
            || self.backdrop_blur.focused()
            || self.unfocused_multiplier.focused()
            || self.glow_blur.focused()
            || self.glow_spread.focused()
            || self.shadow_blur.focused()
            || self.shadow_spread.focused()
            || self.shadow_offset_y.focused()
            || self.menu_backdrop_dim.focused()
            || self.workspace_slide_gap.focused()
            || self.bar_height_scale.focused()
            || self.text_edits.values().any(|ed| ed.focused)
            || self.draft_edits.values().any(|ed| ed.focused)
    }

    /// Returns `true` if `page` contains any setting matching [`Self::search_query`].
    #[must_use]
    pub fn page_matches_search(&self, page: SettingsPage) -> bool {
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        match page {
            SettingsPage::Appearance => pages::appearance::matches_search(self, &needle),
            SettingsPage::Bar => pages::bar::matches_search(self, &needle),
            SettingsPage::Launcher => pages::launcher::matches_search(self, &needle),
            SettingsPage::Notifications => pages::notifications::matches_search(self, &needle),
            SettingsPage::Keybinds => pages::keybinds::matches_search(self, &needle),
            SettingsPage::Extensions => pages::extensions::matches_search(self, &needle),
            SettingsPage::System => pages::system::matches_search(self, &needle),
            SettingsPage::About => pages::about::matches_search(self, &needle),
        }
    }

    /// Lists all [`SettingsPage`]s matching the current [`Self::search_query`].
    #[must_use]
    pub fn matching_pages(&self) -> Vec<SettingsPage> {
        SettingsPage::ALL
            .into_iter()
            .filter(|&p| self.page_matches_search(p))
            .collect()
    }

    /// Returns the effective 5-zone [`BarLayoutConfig`] (configured override or default layout).
    #[must_use]
    pub fn effective_bar_layout(&self) -> BarLayoutConfig {
        self.shell_config
            .bar
            .layout
            .clone()
            .unwrap_or_else(default_bar_layout)
    }

    /// Requests closing the Settings window.
    pub fn close(&mut self, tx: &mut Tx) {
        self.open_choice = None;
        self.recording_keybind = None;
        self.close_font_pickers();
        self.should_close = true;
        tx.quit();
    }

    /// Commits numeric inputs when they lose focus, drains async font discovery, and pushes
    /// pending font-family updates.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = font_picker::drain_loaded(self, tx);

        if self.recording_keybind.is_some() && self.has_focused_text_input() {
            self.recording_keybind = None;
            changed = true;
        }

        if self.pending_font_sync {
            self.pending_font_sync = false;
            self.sync_font_families(tx);
            changed = true;
        }

        if let Some(moved) = self.roundness_field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                pages::appearance::apply_roundness(self, v, tx);
            }
        }
        if let Some(moved) = self.base_radius_field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                pages::appearance::apply_base_radius(self, v, tx);
            }
        }
        if let Some(moved) = self.scrollbar_hover_width.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.scrollbar_hover_width.set_from_field(v);
                pages::appearance::apply_scrollbar_hover_width(self, v, tx);
            }
        }
        if let Some(moved) = self.bg_transparency.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.bg_transparency.set_from_field(v);
                pages::appearance::apply_background_transparency(self, v, tx);
            }
        }
        if let Some(moved) = self.raised_transparency.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.raised_transparency.set_from_field(v);
                pages::appearance::apply_raised_transparency(self, v, tx);
            }
        }
        if let Some(moved) = self.backdrop_blur.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.backdrop_blur.set_from_field(v);
                pages::appearance::apply_backdrop_blur(self, v, tx);
            }
        }
        if let Some(moved) = self.unfocused_multiplier.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.unfocused_multiplier.set_from_field(v);
                pages::appearance::apply_unfocused_multiplier(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_blur.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_blur.set_from_field(v);
                pages::appearance::apply_glow_blur(self, v, tx);
            }
        }
        if let Some(moved) = self.glow_spread.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.glow_spread.set_from_field(v);
                pages::appearance::apply_glow_spread(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_blur.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_blur.set_from_field(v);
                pages::appearance::apply_shadow_blur(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_spread.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_spread.set_from_field(v);
                pages::appearance::apply_shadow_spread(self, v, tx);
            }
        }
        if let Some(moved) = self.shadow_offset_y.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.shadow_offset_y.set_from_field(v);
                pages::appearance::apply_shadow_offset_y(self, v, tx);
            }
        }
        if let Some(moved) = self.menu_backdrop_dim.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.menu_backdrop_dim.set_from_field(v);
                pages::appearance::apply_menu_backdrop_dim(self, v, tx);
            }
        }
        if let Some(moved) = self.workspace_slide_gap.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.workspace_slide_gap.set_from_field(v);
                pages::appearance::apply_workspace_slide_gap(self, v, tx);
            }
        }
        if let Some(moved) = self.bar_height_scale.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.bar_height_scale.set_from_field(v);
                pages::bar::apply_bar_height_scale(self, v, tx);
            }
        }

        changed
    }

    /// Window-level fallback keyboard handler (`Esc` cancels recording, dismisses popovers, disarms
    /// reset confirmation, or closes the Settings window; when keybind recording is active, captures
    /// the next non-modifier key chord cleanly).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(active_id) = self.recording_keybind.clone() {
            if self.has_focused_text_input() {
                self.recording_keybind = None;
                return false;
            }
            if tx.key_repeat() {
                return true;
            }
            if ev.key == Key::Escape {
                self.recording_keybind = None;
                return true;
            }
            match classify_key_event(ev) {
                RecordedKey::Chord(chord) => {
                    self.set_keybind(&active_id, &chord);
                }
                RecordedKey::NeedsModifier => {
                    self.status_banner = Some(
                        "Shortcut requires Mod (Super/Alt) or Ctrl for printable keys \u{2014} press Escape to cancel"
                            .to_owned(),
                    );
                }
                RecordedKey::Ignore => {
                    // Modifier-only / lock keys wait without finishing recording.
                }
            }
            return true;
        }

        if ev.key == Key::Escape && !tx.key_repeat() {
            if self.font_picker_sans.close_open_popover(true, tx) {
                return true;
            }
            if self.font_picker_mono.close_open_popover(true, tx) {
                return true;
            }
            if self.open_choice.is_some() {
                self.open_choice = None;
                return true;
            }
            if self.confirm_reset_all {
                self.confirm_reset_all = false;
                return true;
            }
            self.close(tx);
            return true;
        }
        false
    }

    // ── Host Mutation Helpers ─────────────────────────────────────────────────

    fn record_host_result(&mut self, result: Result<(), String>, ok_banner: Option<String>) {
        match result {
            Ok(()) => {
                self.save_error = None;
                self.status_banner = ok_banner;
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings host mutation failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Switches active theme preset and rebuilds [`Self::look`] immediately.
    pub fn set_theme_preset(&mut self, slug: &str, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(self.host.set_theme_preset(slug), None);
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Applies a sparse [`ThemeOverride`] patch and rebuilds [`Self::look`] immediately.
    pub fn patch_theme(&mut self, patch: ThemeOverride) {
        self.record_host_result(self.host.patch_theme(&patch), None);
        self.refresh_from_host();
    }

    /// Applies a sparse [`ThemeOverride`] patch and syncs Rune font families when changed.
    pub fn patch_theme_tx(&mut self, patch: ThemeOverride, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(self.host.patch_theme(&patch), None);
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Updates proportional UI font (`typography.sans`) and applies live to Rune.
    pub fn set_sans_font(&mut self, family: String, tx: &mut Tx) {
        self.patch_theme_tx(
            ThemeOverride {
                typography: Some(TypeOverride {
                    sans: Some(family),
                    ..TypeOverride::default()
                }),
                ..ThemeOverride::default()
            },
            tx,
        );
    }

    /// Updates monospace font (`typography.mono`) and applies live to Rune.
    pub fn set_mono_font(&mut self, family: String, tx: &mut Tx) {
        self.patch_theme_tx(
            ThemeOverride {
                typography: Some(TypeOverride {
                    mono: Some(family),
                    ..TypeOverride::default()
                }),
                ..ThemeOverride::default()
            },
            tx,
        );
    }

    /// Updates `typography.base_size` (`9..=20` px).
    pub fn set_base_font_size(&mut self, px: f32) {
        self.patch_theme(ThemeOverride {
            typography: Some(TypeOverride {
                base_size: Some(px.clamp(8.0, 28.0)),
                ..TypeOverride::default()
            }),
            ..ThemeOverride::default()
        });
    }

    /// Toggles transparency effects on or off cleanly.
    pub fn set_transparency_enabled(&mut self, enabled: bool) {
        let patch = if enabled {
            ThemeOverride {
                transparency: Some(TransparencyOverride {
                    surface_opacity: Some(0.92),
                    raised_opacity: Some(0.95),
                    frosted_glass: Some(true),
                    ..TransparencyOverride::default()
                }),
                ..ThemeOverride::default()
            }
        } else {
            ThemeOverride {
                transparency: Some(TransparencyOverride {
                    surface_opacity: Some(1.0),
                    raised_opacity: Some(1.0),
                    frosted_glass: Some(false),
                    ..TransparencyOverride::default()
                }),
                ..ThemeOverride::default()
            }
        };
        self.patch_theme(patch);
    }

    /// Updates `[effects]` overrides atomically.
    pub fn patch_effects(&mut self, effects: SurfaceEffectsOverride) {
        self.patch_theme(ThemeOverride {
            effects: Some(effects),
            ..ThemeOverride::default()
        });
    }

    /// Updates `[transparency]` overrides atomically.
    pub fn patch_transparency(&mut self, transparency: TransparencyOverride) {
        self.patch_theme(ThemeOverride {
            transparency: Some(transparency),
            ..ThemeOverride::default()
        });
    }

    /// Updates `[motion]` overrides atomically.
    pub fn patch_motion(&mut self, motion: MotionOverride) {
        self.patch_theme(ThemeOverride {
            motion: Some(motion),
            ..ThemeOverride::default()
        });
    }

    /// Clears sparse user theme overrides while keeping the active preset.
    pub fn reset_theme_overrides(&mut self, tx: &mut Tx) {
        let prev_families = self.look.families.clone();
        self.record_host_result(
            self.host.reset_theme_overrides(),
            Some("Reset theme overrides to preset defaults".to_owned()),
        );
        self.refresh_from_host();
        if self.look.families != prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    /// Updates wallpaper scaling fit mode.
    pub fn set_wallpaper_fit(&mut self, fit: WallpaperFit) {
        self.record_host_result(self.host.set_wallpaper_fit(fit), None);
        self.refresh_from_host();
    }

    /// Clears the active theme's wallpaper.
    pub fn clear_wallpaper(&mut self) {
        self.record_host_result(
            self.host.clear_wallpaper(),
            Some("Cleared desktop wallpaper".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Opens the interactive shell wallpaper picker modal.
    pub fn open_wallpaper_picker(&mut self) {
        self.record_host_result(self.host.open_wallpaper_picker(), None);
    }

    /// Switches active window decoration pack.
    pub fn set_decoration(&mut self, id: &str) {
        self.record_host_result(self.host.set_decoration(id), None);
        self.refresh_from_host();
    }

    /// Persists an updated [`ShellConfig`] and rebuilds [`Self::look`] + controls.
    pub fn commit_shell_config(&mut self, next: ShellConfig) {
        let normalized = next.normalized();
        self.record_host_result(self.host.save_shell_config(&normalized), None);
        self.refresh_from_host();
    }

    /// Mutates a cloned [`ShellConfig`] via `mutate` and commits it atomically.
    pub fn update_shell_config(&mut self, mutate: impl FnOnce(&mut ShellConfig)) {
        let mut next = self.shell_config.clone();
        mutate(&mut next);
        self.commit_shell_config(next);
    }

    /// Updates `[bar] position`.
    pub fn set_bar_position(&mut self, pos: BarPosition) {
        self.update_shell_config(|cfg| cfg.bar.position = pos);
    }

    /// Updates `[bar] background`.
    pub fn set_bar_background(&mut self, bg: BarBackgroundMode) {
        self.update_shell_config(|cfg| cfg.bar.background = bg);
    }

    /// Shows or hides the status bar via compositor IPC.
    pub fn set_bar_visible(&mut self, visible: bool) {
        self.record_host_result(self.host.set_bar_visible(visible), None);
        self.refresh_from_host();
    }

    /// Appends `widget_id` to `zone` in `[bar.layout]`, rejecting blanks or duplicates across all
    /// five zones. Returns `true` when added.
    pub fn add_widget_to_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        let mut layout = self.effective_bar_layout();
        if !layout.add_to_zone(zone, widget_id) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
    }

    /// Removes `widget_id` from `zone` in `[bar.layout]`.
    pub fn remove_widget_from_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        let mut layout = self.effective_bar_layout();
        if !layout.remove_from_zone(zone, widget_id) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
    }

    /// Reorders `widget_id` within `zone` by `delta` (`-1` up, `+1` down).
    pub fn move_widget_in_zone(&mut self, zone: BarZone, widget_id: &str, delta: isize) -> bool {
        let mut layout = self.effective_bar_layout();
        if !layout.move_in_zone(zone, widget_id, delta) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
    }

    /// Moves `widget_id` from its current zone to `target`.
    pub fn move_widget_to_zone(&mut self, widget_id: &str, target: BarZone) -> bool {
        let mut layout = self.effective_bar_layout();
        if !layout.move_to_zone(widget_id, target) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
    }

    /// Updates `[launcher] layout`.
    pub fn set_launcher_layout(&mut self, layout: LauncherLayout) {
        self.update_shell_config(|cfg| cfg.launcher.layout = layout);
    }

    /// Updates `[launcher] pinned_layout`.
    pub fn set_pinned_layout(&mut self, layout: PinnedLayout) {
        self.update_shell_config(|cfg| cfg.launcher.pinned_layout = layout);
    }

    /// Removes a pinned item from `pins.toml`.
    pub fn unpin_launcher_item(&mut self, id: &str) {
        self.record_host_result(self.host.unpin_item(id), None);
        self.refresh_from_host();
    }

    /// Reloads launcher providers (`.desktop` apps, `pins.toml`, recents).
    pub fn reload_launcher(&mut self) {
        self.record_host_result(
            self.host.reload_launcher(),
            Some("Reloaded launcher providers".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Updates `[notifications]` configuration in `shell.toml` with bounds clamping.
    pub fn set_notifications_config(&mut self, cfg: NotificationsConfig) {
        let clamped = cfg.clamped();
        self.update_shell_config(|shell| shell.notifications = clamped);
    }

    /// Toggles Do Not Disturb mode on the live notification daemon.
    pub fn set_dnd(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_dnd(enabled), None);
        self.refresh_from_host();
    }

    /// Sends a test notification toast via `kylver-shell`.
    pub fn send_test_notification(&mut self) {
        self.record_host_result(
            self.host.send_test_notification(),
            Some("Sent test notification toast".to_owned()),
        );
    }

    /// Removes `app_name` (case-insensitively) from `[notifications] muted_apps`.
    pub fn remove_muted_notification_app(&mut self, app_name: &str) {
        let needle = app_name.trim().to_ascii_lowercase();
        let mut next = self.shell_config.notifications.clone();
        next.muted_apps
            .retain(|entry| entry.trim().to_ascii_lowercase() != needle);
        self.set_notifications_config(next);
    }

    /// Updates a single extension setting value via the host.
    pub fn update_extension_setting(&mut self, id: &str, key: &str, value: Value) {
        self.record_host_result(self.host.update_extension_setting(id, key, value), None);
        self.refresh_from_host();
    }

    // ── Page 5: Keybinds ──────────────────────────────────────────────────────

    /// Begins or toggles interactive key chord capture for action `id`.
    pub fn start_recording_keybind(&mut self, id: &str) {
        self.open_choice = None;
        self.close_font_pickers();
        self.save_error = None;
        self.recording_generation = self.recording_generation.wrapping_add(1);
        self.pending_recording_cancel = None;
        if self.recording_keybind.as_deref() == Some(id) {
            self.recording_keybind = None;
        } else {
            self.recording_keybind = Some(id.to_owned());
        }
    }

    /// Cancels any active keybind chord capture without mutating `keybinds.toml`.
    pub fn cancel_recording_keybind(&mut self) {
        self.recording_keybind = None;
        self.pending_recording_cancel = None;
    }

    /// Validates and persists a chord override for action `id`, refreshing conflicts immediately.
    pub fn set_keybind(&mut self, id: &str, chord: &str) {
        self.recording_keybind = None;
        let parsed = match validate_chord(chord) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.save_error = Some(err.to_string());
                self.status_banner = None;
                return;
            }
        };
        let canonical = format_key_chord(&parsed);
        self.record_host_result(self.host.set_keybind(id, &canonical), None);
        self.refresh_from_host();

        if self.save_error.is_none()
            && let Some(entry) = self.keybinds.iter().find(|kb| kb.id == id)
            && !entry.conflict_with.is_empty()
        {
            let others: Vec<String> = entry
                .conflict_with
                .iter()
                .map(|other_id| {
                    self.keybinds
                        .iter()
                        .find(|kb| kb.id == *other_id)
                        .map_or_else(|| other_id.clone(), |kb| kb.label.clone())
                })
                .collect();
            self.status_banner = Some(format!(
                "Chord {} for {} conflicts with: {}",
                entry.current_chord,
                entry.label,
                others.join(", ")
            ));
        }
    }

    /// Restores keybind `id` back to its built-in default chord.
    pub fn reset_keybind(&mut self, id: &str) {
        if self.recording_keybind.as_deref() == Some(id) {
            self.recording_keybind = None;
        }
        self.record_host_result(self.host.reset_keybind(id), None);
        self.refresh_from_host();
    }

    /// Updates window resize step (`16..=160 px`) in `keybinds.toml`.
    pub fn set_resize_step_px(&mut self, px: i32) {
        let clamped = px.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX);
        self.record_host_result(self.host.set_resize_step_px(clamped), None);
        self.refresh_from_host();
    }

    /// Updates the `[lockscreen]` hardware keybind allowlist policy in `keybinds.toml`.
    pub fn set_lockscreen_keybind_policy(&mut self, policy: LockscreenKeybindPolicy) {
        self.record_host_result(self.host.set_lockscreen_keybind_policy(policy), None);
        self.refresh_from_host();
    }

    /// Toggles all lock-screen hardware keybind groups (audio, media, and brightness) together in
    /// `keybinds.toml`.
    pub fn set_lockscreen_hardware_keys_allowed(&mut self, allowed: bool) {
        self.set_lockscreen_keybind_policy(LockscreenKeybindPolicy {
            allow_audio_keys: allowed,
            allow_media_keys: allowed,
            allow_brightness_keys: allowed,
        });
    }

    /// Resets all keybinds and resize step back to built-in defaults.
    pub fn reset_all_keybinds(&mut self) {
        self.recording_keybind = None;
        self.record_host_result(
            self.host.reset_all_keybinds(),
            Some("Reset all keybinds to defaults".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Triggers compositor workflow reload for `keybinds.luau` and `keybinds.toml`.
    pub fn reload_workflows(&mut self) {
        self.record_host_result(
            self.host.reload_workflows(),
            Some("Reloaded Luau workflows and keybinds".to_owned()),
        );
        self.refresh_from_host();
    }

    // ── Page 6: Extensions & Scripts ──────────────────────────────────────────

    /// Activates workspace layout plugin `id` on the compositor.
    pub fn set_layout(&mut self, id: &str) {
        self.record_host_result(self.host.set_layout(id), None);
        self.refresh_from_host();
    }

    /// Reloads `.luau` window decoration packs on the compositor.
    pub fn reload_decorations(&mut self) {
        self.record_host_result(
            self.host.reload_decorations(),
            Some("Reloaded window decoration packs".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Selects extension `id` to show its declarative settings schema panel.
    pub fn select_extension(&mut self, id: &str) {
        self.selected_extension_id = Some(id.to_owned());
    }

    /// Toggles visibility of the Luau error traceback box for extension `id`.
    pub fn toggle_extension_traceback(&mut self, id: &str) {
        if !self.expanded_tracebacks.remove(id) {
            self.expanded_tracebacks.insert(id.to_owned());
        }
    }

    /// Enables or disables shell extension `id`.
    pub fn set_extension_enabled(&mut self, id: &str, enabled: bool) {
        self.record_host_result(self.host.set_extension_enabled(id, enabled), None);
        self.refresh_from_host();
    }

    /// Hot-reloads shell extension `id`.
    pub fn reload_extension(&mut self, id: &str) {
        self.record_host_result(
            self.host.reload_extension(id),
            Some(format!("Reloaded extension `{id}`")),
        );
        self.refresh_from_host();
    }

    /// Appends a non-empty string item to a `StringList` extension setting.
    pub fn add_extension_string_list_item(&mut self, ext_id: &str, key: &str, raw_item: &str) {
        let item = raw_item.trim();
        if item.is_empty() {
            return;
        }
        let mut list = self
            .extensions
            .iter()
            .find(|e| e.id == ext_id)
            .and_then(|e| e.values.get(key))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        list.push(item.to_owned());
        let json_list = Value::Array(list.into_iter().map(Value::String).collect());
        self.update_extension_setting(ext_id, key, json_list);
    }

    /// Removes the element at `index` from a `StringList` extension setting.
    pub fn remove_extension_string_list_item(&mut self, ext_id: &str, key: &str, index: usize) {
        let mut list = self
            .extensions
            .iter()
            .find(|e| e.id == ext_id)
            .and_then(|e| e.values.get(key))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if index < list.len() {
            list.remove(index);
            let json_list = Value::Array(list.into_iter().map(Value::String).collect());
            self.update_extension_setting(ext_id, key, json_list);
        }
    }

    // ── Page 7: System & Integrations ─────────────────────────────────────────

    /// Toggles stay-awake idle inhibition.
    pub fn set_stay_awake(&mut self, enabled: bool) {
        self.record_host_result(self.host.set_stay_awake(enabled), None);
        self.refresh_from_host();
    }

    /// Updates `[idle] screensaver_secs` (`0..=3600`, `0` disables).
    pub fn set_screensaver_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(3600);
        self.update_shell_config(|cfg| cfg.idle.screensaver_secs = clamped);
    }

    /// Updates `[idle] dim_percent` (`5..=80`%).
    pub fn set_dim_percent(&mut self, percent: u32) {
        let clamped = percent.clamp(5, 80);
        self.update_shell_config(|cfg| cfg.idle.dim_percent = clamped);
    }

    /// Updates `[idle] dpms_secs` (`0..=86400`, `0` disables).
    pub fn set_dpms_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(86_400);
        self.update_shell_config(|cfg| cfg.idle.dpms_secs = clamped);
    }

    /// Updates `[idle] lock_secs` (`0..=7200`, `0` disables).
    pub fn set_lock_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(7200);
        self.update_shell_config(|cfg| cfg.idle.lock_secs = clamped);
    }

    /// Updates `[idle] suspend_secs` (`0..=86400`, `0` disables).
    pub fn set_suspend_timeout_secs(&mut self, secs: u64) {
        let clamped = secs.min(86_400);
        self.update_shell_config(|cfg| cfg.idle.suspend_secs = clamped);
    }

    /// Updates `[idle] suspend_on_battery_only`.
    pub fn set_suspend_on_battery_only(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.idle.suspend_on_battery_only = enabled);
    }

    /// Updates `[lock] lock_on_sleep`.
    pub fn set_lock_on_sleep(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.lock_on_sleep = enabled);
    }

    /// Updates `[lock] lock_on_vt_return`.
    pub fn set_lock_on_vt_return(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.lock_on_vt_return = enabled);
    }

    /// Updates `[lock] allow_media_keys`.
    pub fn set_allow_media_keys_on_lock(&mut self, enabled: bool) {
        self.update_shell_config(|cfg| cfg.lock.allow_media_keys = enabled);
    }

    /// Updates `[lock] lid_close_action`.
    pub fn set_lid_close_action(&mut self, action: LidCloseAction) {
        self.update_shell_config(|cfg| cfg.lock.lid_close_action = action);
    }

    /// Updates `[lock] power_button_action`.
    pub fn set_power_button_action(&mut self, action: PowerButtonAction) {
        self.update_shell_config(|cfg| cfg.lock.power_button_action = action);
    }

    /// Updates `[general] editor` (blank collapses to `None` for automatic detection).
    pub fn set_preferred_editor(&mut self, editor: Option<String>) {
        let cleaned = editor
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let edit_text = cleaned.clone().unwrap_or_default();
        self.update_shell_config(|cfg| cfg.general.editor = cleaned);
        self.text_edits.insert(
            "system-preferred-editor".to_owned(),
            TextEdit::new(edit_text),
        );
    }

    // ── Page 8: About & Diagnostics ───────────────────────────────────────────

    /// Reloads theme, shell config, extensions, decorations, and workflows across the desktop.
    pub fn reload_all(&mut self) {
        self.record_host_result(
            self.host.reload_all(),
            Some("Reloaded theme, shell config, extensions, decorations, and workflows".to_owned()),
        );
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    /// Arms the two-step `"Reset Defaults"` confirmation on the About page.
    pub fn arm_reset_all(&mut self) {
        self.confirm_reset_all = true;
    }

    /// Cancels the two-step `"Reset Defaults"` confirmation without resetting anything.
    pub fn cancel_reset_all(&mut self) {
        self.confirm_reset_all = false;
    }

    /// Executes the full reset only when [`Self::confirm_reset_all`] is armed.
    pub fn confirm_reset_all_defaults(&mut self) {
        if !self.confirm_reset_all {
            return;
        }
        self.confirm_reset_all = false;
        self.reset_defaults(None);
    }

    /// Opens `target` in the resolved text editor and displays a status banner on success.
    pub fn open_in_editor(&mut self, target: &EditorTarget) {
        match self.host.open_in_editor(target) {
            Ok(msg) => {
                self.save_error = None;
                self.status_banner = Some(msg);
            }
            Err(err) => {
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Opens a theme `.toml` file in the resolved text editor, performing non-destructive
    /// copy-on-edit into the user's `themes/` directory whenever `source_path` resides outside it.
    pub fn open_theme_in_editor(&mut self, source_path: &Path) {
        match self.host.open_theme_in_editor(source_path) {
            Ok(msg) => {
                self.save_error = None;
                self.status_banner = Some(msg);
                self.refresh_from_host();
            }
            Err(err) => {
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Resets defaults for `scope` (`Some("appearance" | "bar" | "launcher" | "notifications" |
    /// "keybinds")` or `None` for all).
    pub fn reset_defaults(&mut self, scope: Option<&str>) {
        let label = scope.unwrap_or("all");
        self.record_host_result(
            self.host.reset_defaults(scope),
            Some(format!("Reset {label} settings to defaults")),
        );
        self.clear_cached_editors();
        self.refresh_from_host();
    }
}

fn build_look(snapshot: &ThemeSnapshot, shell: &ShellConfig, window_active: bool) -> KylverLook {
    let hover_width = shell
        .scrollbars
        .expand_on_hover
        .then_some(shell.scrollbars.hover_width as f32);
    KylverLook::from_tokens_with_focus(&snapshot.tokens, window_active)
        .with_scrollbar_hover_width(hover_width)
}

enum RecordedKey {
    Chord(String),
    NeedsModifier,
    Ignore,
}

fn classify_key_event(ev: &KeyEvent) -> RecordedKey {
    // On Wayland, `ev.mods.cmd` mirrors `ev.mods.ctrl` for Rune text-editing commands, so `Mod`
    // must only map from `logo` (Super) or `alt` — never `cmd`.
    let has_mod = ev.mods.logo || ev.mods.alt;
    let has_ctrl = ev.mods.ctrl;
    let has_primary_mod = has_mod || has_ctrl;

    let (key_name, requires_primary_mod): (String, bool) = match &ev.key {
        Key::Enter => ("Return".to_owned(), false),
        Key::Tab => ("Tab".to_owned(), false),
        Key::Backspace => ("BackSpace".to_owned(), false),
        Key::Delete => ("Delete".to_owned(), false),
        Key::Insert => ("Insert".to_owned(), false),
        Key::Left => ("Left".to_owned(), false),
        Key::Right => ("Right".to_owned(), false),
        Key::Up => ("Up".to_owned(), false),
        Key::Down => ("Down".to_owned(), false),
        Key::Home => ("Home".to_owned(), false),
        Key::End => ("End".to_owned(), false),
        Key::PageUp => ("Prior".to_owned(), false),
        Key::PageDown => ("Next".to_owned(), false),
        Key::PrintScreen => ("Print".to_owned(), false),
        Key::Pause => ("Pause".to_owned(), false),
        Key::ContextMenu => ("Menu".to_owned(), false),
        Key::BrowserBack => ("XF86Back".to_owned(), false),
        Key::BrowserForward => ("XF86Forward".to_owned(), false),
        Key::Function(n) => (format!("F{n}"), false),
        Key::Command(ch) => {
            let Some(name) = char_to_chord_key(*ch, ev.mods.shift) else {
                return RecordedKey::Ignore;
            };
            (name, true)
        }
        Key::Text(txt) => {
            let mut chars = txt.chars();
            let Some(ch) = chars.next() else {
                return RecordedKey::Ignore;
            };
            if chars.next().is_some() {
                return RecordedKey::Ignore;
            }
            let Some(name) = char_to_chord_key(ch, ev.mods.shift) else {
                return RecordedKey::Ignore;
            };
            (name, true)
        }
        Key::Escape | Key::CapsLock | Key::NumLock | Key::ScrollLock => {
            return RecordedKey::Ignore;
        }
        _ => return RecordedKey::Ignore,
    };

    if requires_primary_mod && !has_primary_mod {
        return RecordedKey::NeedsModifier;
    }

    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if has_mod {
        parts.push("Mod");
    }
    if has_ctrl {
        parts.push("Ctrl");
    }
    if ev.mods.shift {
        parts.push("Shift");
    }
    parts.push(&key_name);
    let raw = parts.join("+");
    let Ok(parsed) = validate_chord(&raw) else {
        return RecordedKey::Ignore;
    };
    RecordedKey::Chord(format_key_chord(&parsed))
}

/// Converts a Rune [`KeyEvent`] into a canonical keybind chord string (e.g. `"Mod+Shift+D"`),
/// returning `None` for modifier-only / lock keys or bare printable characters without `Mod`/`Ctrl`.
#[must_use]
pub fn key_event_to_chord(ev: &KeyEvent) -> Option<String> {
    match classify_key_event(ev) {
        RecordedKey::Chord(chord) => Some(chord),
        RecordedKey::NeedsModifier | RecordedKey::Ignore => None,
    }
}

fn char_to_chord_key(ch: char, shift: bool) -> Option<String> {
    if ch.is_control() {
        return None;
    }
    if shift {
        let unshifted = match ch {
            '!' => Some("1"),
            '@' => Some("2"),
            '#' => Some("3"),
            '$' => Some("4"),
            '%' => Some("5"),
            '^' => Some("6"),
            '&' => Some("7"),
            '*' => Some("8"),
            '(' => Some("9"),
            ')' => Some("0"),
            _ => None,
        };
        if let Some(digit) = unshifted {
            return Some(digit.to_owned());
        }
    }
    match ch {
        ' ' => Some("Space".to_owned()),
        ',' | '<' => Some("Comma".to_owned()),
        '.' | '>' => Some("Period".to_owned()),
        '-' | '_' => Some("Minus".to_owned()),
        '=' | '+' => Some("Equal".to_owned()),
        '`' | '~' => Some("Grave".to_owned()),
        '[' | '{' => Some("BracketLeft".to_owned()),
        ']' | '}' => Some("BracketRight".to_owned()),
        ';' | ':' => Some("Semicolon".to_owned()),
        '\'' | '"' => Some("Apostrophe".to_owned()),
        '/' | '?' => Some("Slash".to_owned()),
        '\\' | '|' => Some("Backslash".to_owned()),
        c if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_services::{LidCloseAction, PowerButtonAction, ShellConfig};
    use tempfile::TempDir;

    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::pages;
    use crate::state::{SettingsPage, SettingsState};

    #[test]
    fn system_idle_and_lock_setters_clamp_persist_and_round_trip_shell_toml() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::System);

        state.set_screensaver_timeout_secs(120);
        state.set_dim_percent(35);
        state.set_dpms_timeout_secs(240);
        state.set_lock_timeout_secs(360);
        state.set_suspend_timeout_secs(1800);
        state.set_suspend_on_battery_only(false);
        state.set_lock_on_sleep(false);
        state.set_lock_on_vt_return(true);
        state.set_allow_media_keys_on_lock(false);
        state.set_lid_close_action(LidCloseAction::DisableInternalPanel);
        state.set_power_button_action(PowerButtonAction::Lock);

        assert_eq!(state.shell_config.idle.screensaver_secs, 120);
        assert_eq!(state.shell_config.idle.dim_percent, 35);
        assert_eq!(state.shell_config.idle.dpms_secs, 240);
        assert_eq!(state.shell_config.idle.lock_secs, 360);
        assert_eq!(state.shell_config.idle.suspend_secs, 1800);
        assert!(!state.shell_config.idle.suspend_on_battery_only);
        assert!(!state.shell_config.lock.lock_on_sleep);
        assert!(state.shell_config.lock.lock_on_vt_return);
        assert!(!state.shell_config.lock.allow_media_keys);
        assert_eq!(
            state.shell_config.lock.lid_close_action,
            LidCloseAction::DisableInternalPanel
        );
        assert_eq!(
            state.shell_config.lock.power_button_action,
            PowerButtonAction::Lock
        );

        // Verify clamping bounds for dim_percent (5%..=80%) and timeouts.
        state.set_dim_percent(1);
        assert_eq!(state.shell_config.idle.dim_percent, 5);
        state.set_dim_percent(99);
        assert_eq!(state.shell_config.idle.dim_percent, 80);
        state.set_dim_percent(25);
        state.set_dpms_timeout_secs(100_000);
        assert_eq!(state.shell_config.idle.dpms_secs, 86_400);
        state.set_suspend_timeout_secs(100_000);
        assert_eq!(state.shell_config.idle.suspend_secs, 86_400);
        state.set_dpms_timeout_secs(300);
        state.set_suspend_timeout_secs(900);

        // Atomic shell.toml save + reload round-trip preserves every idle & lock field.
        let tmp = TempDir::new().expect("tempdir");
        let cfg_path = tmp.path().join("shell.toml");
        state
            .shell_config
            .save_atomic(&cfg_path)
            .expect("atomic save shell.toml");
        let reloaded = ShellConfig::load_from_path(&cfg_path).expect("reload shell.toml");
        assert_eq!(reloaded.idle, state.shell_config.idle);
        assert_eq!(reloaded.lock, state.shell_config.lock);

        // System page builds cleanly both unfiltered and for targeted search queries.
        let full_sections = pages::system::build(&state);
        assert!(
            full_sections.len() >= 4,
            "expected idle/lock/power and editor/integrations sections"
        );
        for needle in [
            "dpms",
            "suspend",
            "battery",
            "brightness",
            "vt",
            "media keys",
            "lid",
            "power button",
        ] {
            assert!(
                pages::system::matches_search(&state, needle),
                "System page search must match `{needle}`"
            );
            state.search_query = rune::TextEdit::new(needle.to_owned());
            let filtered = pages::system::build(&state);
            assert!(
                !filtered.is_empty(),
                "System page filtered build for `{needle}` must produce visible controls"
            );
        }
    }

    #[test]
    fn keybinds_page_renders_hardware_overlays_and_persists_lockscreen_policy() {
        use kylver_luau::{KeybindCategory, KeybindOverrides, LockscreenKeybindPolicy};

        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::Keybinds);

        // Defaults allow hardware keys on lock screen and expose all 5 categories.
        assert!(state.lockscreen_keybind_policy.is_default());
        for category in KeybindCategory::ALL {
            assert!(
                state.keybinds.iter().any(|kb| kb.category == category),
                "Keybinds state must include entries for {category:?}"
            );
        }

        // Toggle off lock-screen hardware keys -> updates all 3 flags and resets back to default.
        state.set_lockscreen_hardware_keys_allowed(false);
        assert_eq!(
            state.lockscreen_keybind_policy,
            LockscreenKeybindPolicy {
                allow_audio_keys: false,
                allow_media_keys: false,
                allow_brightness_keys: false,
            }
        );

        // Verify keybinds.toml atomic persistence round-trip via LiveSettingsHost.
        let tmp = TempDir::new().expect("tempdir");
        let kb_path = tmp.path().join("config/keybinds.toml");
        let live_host = crate::host::LiveSettingsHost::with_service_paths(
            kylver_services::ServicePaths::in_dir(tmp.path()),
            Some(kb_path.clone()),
            tmp.path().join("missing.sock"),
            None,
        );
        live_host
            .set_lockscreen_keybind_policy(LockscreenKeybindPolicy {
                allow_audio_keys: false,
                allow_media_keys: false,
                allow_brightness_keys: false,
            })
            .expect("persist lockscreen policy");
        let reloaded = KeybindOverrides::load_from_path(&kb_path).expect("reload keybinds.toml");
        assert!(!reloaded.lockscreen.allow_audio_keys);
        assert!(!reloaded.lockscreen.allow_media_keys);
        assert!(!reloaded.lockscreen.allow_brightness_keys);

        // Reset restores defaults.
        state.reset_all_keybinds();
        assert!(state.lockscreen_keybind_policy.is_default());

        // Keybinds page renders cleanly both unfiltered and for hardware/overlay search queries.
        let full = pages::keybinds::build(&state);
        assert!(
            full.len() >= 10,
            "expected all 5 categories + advanced workflows + reset action"
        );
        for needle in [
            "volume",
            "brightness",
            "media",
            "mute",
            "lock",
            "clipboard",
            "emoji",
            "theme",
            "power",
            "dnd",
            "cheatsheet",
        ] {
            assert!(
                pages::keybinds::matches_search(&state, needle),
                "Keybinds page search must match `{needle}`"
            );
            state.search_query = rune::TextEdit::new(needle.to_owned());
            let filtered = pages::keybinds::build(&state);
            assert!(
                !filtered.is_empty(),
                "Keybinds page filtered build for `{needle}` must render matching controls"
            );
        }
    }
}
