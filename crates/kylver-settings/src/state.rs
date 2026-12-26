// SPDX-License-Identifier: MIT

//! Core state model (`SettingsState`), navigation (`SettingsPage`), live [`KylverLook`]
//! synchronization, and mutation helpers for Kylver Desktop Settings.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use kylver_kit::{KylverLook, ScrollBar};
use kylver_luau::{LockscreenKeybindPolicy, UniversalCopyPastePolicy, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{OutputSummary, SyncPreviewReport, WindowRuleSummary};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    AutostartEntry, BarZone, BluetoothSnapshot, DesktopApp, NotificationsConfig, PipeWireSnapshot,
    ShellConfig, SyncPluginDescriptor,
};
use kylver_tokens::{ThemeSnapshot, ThemeTone};
use rune::{TextEdit, Tx};

use crate::controls::{MonitorCanvasState, NumberFieldState, SliderFieldState, settings_bar};
use crate::font_picker::{FontPickerState, FontSlot};
use crate::host::{
    ConfigFileKind, ConfigHealth, DecorationPackSummary, DisplaysSnapshot,
    ExtensionSettingsDescriptor, HdrSettingsSnapshot, InputConfigSnapshot, KeybindEntry,
    KylverSettingsHost, LayoutPluginSummary, LuauConfigEntry, NetworkSettingsSnapshot,
    PinnedItemSummary, PowerLockSnapshot, ReloadAllReport, ResetSelection, SettingsDiagnostics,
    ThemeCatalogEntry,
};
use crate::pages::bar::{ActiveBarWidgetDrag, BarWidgetDragState};
use crate::pages::launcher::PinnedItemDragState;
use crate::pages::startup::StartupAppPickerState;
use crate::watcher::ConfigChange;

mod appearance;
mod bar;
mod bluetooth;
mod devices;
mod displays;
mod extensions;
mod fields;
mod hdr;
mod keyboard;
mod launcher;
mod navigation;
mod network;
mod poll;
mod rules;
mod sync;
mod system;

pub use bluetooth::{
    BluetoothAdapterPendingOp, BluetoothDevicePendingOp, BluetoothDiscoveryFailure,
};
pub use network::{NetworkDeviceFailure, NetworkDevicePendingOp};
pub use rules::TransparencyRuleDraft;

pub use keyboard::{KeybindFilter, KeybindSearchState, key_event_to_chord};
pub use navigation::{
    NAV_ENTRIES, NAV_GROUPS, NavEntry, NavGroup, NavSection, PageTarget, SettingRowLink,
    SettingsPage, parse_page_target,
};
pub use sync::{
    SyncPauseScope, SyncRevertConflict, SyncWriteConfirm, is_safe_sync_target_id,
    target_has_conflict,
};

/// Duration in seconds before unconfirmed display configuration changes automatically revert.
pub const DISPLAY_REVERT_TIMEOUT_SECS: u8 = 15;

/// Active 15-second safety countdown after applying display changes so an unsupported mode or
/// layout automatically reverts if unconfirmed.
#[derive(Clone, Debug)]
pub struct DisplayRevertPending {
    /// Output layout snapshot captured immediately before applying the staged draft.
    pub previous_outputs: Vec<OutputSummary>,
    /// Whole seconds remaining before automatic revert triggers (`0..=15`).
    pub remaining_secs: u8,
    /// Timestamp of the last countdown tick (or initial apply).
    pub last_tick: Instant,
    /// Connectors currently awaiting compositor-authoritative HDR confirmation.
    pub compositor_hdr_outputs: BTreeSet<String>,
    /// Outputs whose non-HDR editable fields already differed from `previous_outputs` during an
    /// active unconfirmed countdown before entering `compositor_hdr_outputs`.
    pub pre_hdr_local_revert_outputs: BTreeSet<String>,
    /// Whether unconfirmed local non-HDR display edits remain pending (`false` when mirroring a
    /// purely compositor-initiated HDR confirmation).
    pub has_local_non_hdr_changes: bool,
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RailState {
    pub(crate) collapsed: bool,
    pub(crate) pending_scroll: bool,
}

#[derive(Debug, Default)]
pub(crate) struct PageScrollState {
    offsets: HashMap<SettingsPage, f32>,
    pub(crate) pending_offset: Option<f32>,
    awaiting_sync: Rc<Cell<bool>>,
}

#[derive(Debug, Default)]
pub(crate) struct NavState {
    pub(crate) rail: RailState,
    pub(crate) page_scroll: PageScrollState,
    pub(crate) status_banner_page: Option<SettingsPage>,
    pub(crate) pending_focus_target: Option<String>,
    pub(crate) search_return: Option<crate::search_results::SearchReturnState>,
    pub(crate) revealed_row_key: Option<String>,
    pub(crate) expanded_disclosures: BTreeSet<String>,
    pub(crate) collapsed_search_disclosures: BTreeMap<String, u64>,
    pub(crate) keybind_search: KeybindSearchState,
}

impl PageScrollState {
    pub(crate) fn save(&mut self, page: SettingsPage, offset: f32) {
        if !offset.is_finite() {
            return;
        }
        let clamped = offset.max(0.0);
        if clamped > 0.0 {
            self.offsets.insert(page, clamped);
        } else {
            self.offsets.remove(&page);
        }
    }

    pub(crate) fn saved_offset(&self, page: SettingsPage) -> f32 {
        self.offsets.get(&page).copied().unwrap_or(0.0)
    }

    pub(crate) fn mark_awaiting_sync(&self) {
        self.awaiting_sync.set(true);
    }

    pub(crate) fn clear_awaiting_sync(&self) {
        self.awaiting_sync.set(false);
    }

    pub(crate) fn is_awaiting_sync(&self) -> bool {
        self.awaiting_sync.get()
    }

    pub(crate) fn sync_handle(&self) -> Rc<Cell<bool>> {
        Rc::clone(&self.awaiting_sync)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupUiState {
    pub add_open: bool,
    pub draft_name: String,
    pub draft_exec: String,
    pub draft_comment: String,
    pub draft_terminal: bool,
    pub remove_confirm_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct HardwareOps {
    pub(crate) bluetooth: bluetooth::BluetoothOpsState,
    pub(crate) network: network::NetworkDeviceOpsState,
}

/// Complete application state owned by `CpuPanelRuntime<SettingsState>`.
pub struct SettingsState {
    /// Decoupled host bridge (`LiveSettingsHost` in production, `InMemorySettingsHost` in tests).
    pub host: Arc<dyn KylverSettingsHost>,
    /// Live derived visual look bundle (`KylverLook::from_tokens_with_focus`).
    pub look: KylverLook,
    /// Unmodified active palette, also used as the starting point for App Sync previews.
    pub theme_snapshot: ThemeSnapshot,
    /// Cached Theme Library entries (built-in + custom `.toml` themes).
    pub theme_catalog: Vec<ThemeCatalogEntry>,
    /// Cached `shell.toml` configuration.
    pub shell_config: ShellConfig,
    /// Cached `pins.toml` entries.
    pub pinned_items: Vec<PinnedItemSummary>,
    /// Cached window decoration packs.
    pub decorations: Vec<DecorationPackSummary>,
    pub layouts: Vec<LayoutPluginSummary>,
    pub workspace_layouts: WorkspaceLayoutConfig,
    /// Cached declarative keybind entries with conflict markers.
    pub keybinds: Vec<KeybindEntry>,
    /// Cached window resize step in logical pixels.
    pub resize_step_px: i32,
    /// Cached lock-screen hardware keybind allowlist policy (`[lockscreen]` in `keybinds.toml`).
    pub lockscreen_keybind_policy: LockscreenKeybindPolicy,
    pub universal_copy_paste_policy: UniversalCopyPastePolicy,
    /// Cached shell extension descriptors.
    pub extensions: Vec<ExtensionSettingsDescriptor>,
    /// Cached programmatic `.luau` config entries.
    pub luau_configs: Vec<LuauConfigEntry>,
    /// Cached runtime and filesystem diagnostics.
    pub diagnostics: SettingsDiagnostics,
    pub config_health: ConfigHealth,
    /// Cached `input.toml` config, discovered cursor themes, and live compositor input devices.
    pub input_config: InputConfigSnapshot,
    /// Cached display outputs, Night Light settings, backlight, and DDC/CI brightness.
    pub displays: DisplaysSnapshot,
    /// Active optimistic brightness holds preventing stale readbacks from snapping sliders back.
    pub(crate) brightness_holds: BTreeMap<displays::BrightnessHoldKey, displays::BrightnessHold>,
    /// Cached HDR defaults, calibration, capture settings, window rules, and presets.
    pub hdr: HdrSettingsSnapshot,
    pub(crate) calibration_owns_stay_awake: bool,
    /// Search filter input for the Per-Window HDR Profiles accordion.
    pub hdr_windows_query: TextEdit,
    /// Currently expanded row key in the Per-Window HDR Profiles accordion (`rule:<id>` or `win:<id>`).
    pub selected_hdr_rule_id: Option<String>,
    /// Whether the inline `"+ Add Window Profile"` creator form is expanded.
    pub hdr_add_profile_open: bool,
    pub hdr_installed_apps: Vec<DesktopApp>,
    /// Whether a newly created custom HDR profile scopes to the selected output.
    pub hdr_draft_output_scoped: bool,
    pub window_rules: Vec<WindowRuleSummary>,
    pub transparency_add_open: bool,
    pub transparency_draft: TransparencyRuleDraft,
    /// Post-layout scroll anchor key drained in [`Self::poll`] / focus handling.
    pub pending_scroll_target: Option<String>,
    /// Cached NetworkManager devices, Wi-Fi networks, saved profiles, VPNs, and link metadata.
    pub network: NetworkSettingsSnapshot,
    /// Cached BlueZ adapter and paired/nearby Bluetooth devices.
    pub bluetooth: BluetoothSnapshot,
    /// Cached PipeWire sinks, sources, application streams, and live microphone peak meter.
    pub audio: PipeWireSnapshot,
    /// Cached UPower battery, power profiles, charge-limit, stay-awake, and idle monitor state.
    pub power_lock: PowerLockSnapshot,
    /// Whether the Power & Lock active sleep-inhibitor list is expanded beyond its preview limit.
    pub power_inhibitors_expanded: bool,
    /// Cached XDG autostart `.desktop` applications.
    pub autostart_entries: Vec<AutostartEntry>,
    /// Master toggle controlling whether external theme/settings sync is enabled.
    pub sync_enabled: bool,
    /// Whether changes to theme, input, wallpaper, or sync config automatically run sync.
    pub sync_auto: bool,
    /// Global Strata-style [`ThemeTone`] applied to external sync targets without an override.
    pub sync_global_tone: ThemeTone,
    /// Discovered external sync plugin descriptors with RuneShell schemas and live statuses.
    pub sync_targets: Vec<SyncPluginDescriptor>,
    /// Explicitly opened App Sync drawer, if any.
    pub selected_sync_target: Option<String>,
    /// Search revision for which the user closed the automatic App Sync result.
    pub(crate) collapsed_sync_search: Option<u64>,
    /// Most recent dry-run preview report containing unified diffs, GSettings, and reload hooks.
    pub sync_preview: Option<SyncPreviewReport>,
    /// Whether the inline/modal dry-run diff preview panel is currently open.
    pub sync_preview_modal_open: bool,
    pub expanded_sync_diffs: BTreeSet<(String, usize)>,
    /// Status toast / banner message shown after Sync Now, Revert, Reset, or Reducer edits.
    pub sync_feedback: Option<String>,
    pub sync_revert_conflict: Option<SyncRevertConflict>,
    pub sync_write_confirm: Option<SyncWriteConfirm>,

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
    pub wallpaper_target_output: Option<String>,
    pub(crate) wallpaper_hdr_cache: (Option<String>, bool),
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
    /// Explicitly opened extension drawer, including jumps from the Bar page.
    pub selected_extension_id: Option<String>,
    /// Search revision for which the user closed the automatic extension result.
    pub(crate) collapsed_extension_search: Option<u64>,
    pub selected_layout_id: Option<String>,
    pub(crate) collapsed_layout_search: Option<u64>,
    /// Expanded Luau traceback panels keyed by extension ID.
    pub expanded_tracebacks: BTreeSet<String>,
    /// Two-step reset-all confirmation state (used by Page 8).
    pub confirm_reset_all: bool,
    pub reset_selection: ResetSelection,
    pub confirm_reset_bar: bool,

    /// Connector name currently selected on the Displays & Color page.
    pub selected_display_connector: Option<String>,
    /// Staged multi-monitor layout & mode draft edited before clicking `"Apply Display Changes"`.
    pub display_draft_outputs: Vec<OutputSummary>,
    /// Active 15-second revert countdown after applying display changes.
    pub display_revert_pending: Option<DisplayRevertPending>,
    /// Transient layout and drag state for the Displays arrangement canvas.
    pub display_canvas_state: MonitorCanvasState,
    /// Transient layout geometry and active drag session for the Bar 5-zone widget builder.
    pub bar_widget_drag: BarWidgetDragState,
    /// Transient layout geometry and active drag session for Launcher pinned-item reordering.
    pub pinned_item_drag: PinnedItemDragState,
    /// Selected XKB layout code staged in the Input page's layout-picker menu.
    pub selected_xkb_layout_add: Option<String>,
    /// Secured Wi-Fi SSID whose inline passphrase prompt is currently expanded.
    pub wifi_passphrase_target_ssid: Option<String>,
    /// Draft passphrase string for [`Self::wifi_passphrase_target_ssid`].
    pub wifi_passphrase_draft: String,
    /// Paired Bluetooth device MAC address awaiting two-step removal confirmation.
    pub bluetooth_remove_confirm_addr: Option<String>,
    pub network_forget_confirm_uuid: Option<String>,
    pub(crate) hardware_ops: HardwareOps,
    pub startup: StartupUiState,
    pub startup_app_picker: StartupAppPickerState,

    /// Searchable Interface (`sans`) font picker state.
    pub font_picker_sans: FontPickerState,
    /// Searchable Monospace (`mono`) font picker state.
    pub font_picker_mono: FontPickerState,

    /// Inner spacing between adjacent tiled windows (`0–64 px`) slider + field.
    pub window_inner_gap: SliderFieldState,
    /// Outer spacing between tiled windows and screen edges (`0–64 px`) slider + field.
    pub window_outer_gap: SliderFieldState,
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

    pub(crate) nav: NavState,
    /// Left-rail navigation viewport scrollbar.
    pub rail_bar: ScrollBar,
    /// Main page viewport scrollbar.
    pub page_bar: ScrollBar,
    /// Theme Library inner viewport scrollbar.
    pub theme_bar: ScrollBar,
    /// App Sync dry-run diff preview inner viewport scrollbar.
    pub sync_preview_bar: ScrollBar,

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
    /// Last per-subsystem outcome from [`Self::reload_all`].
    pub last_reload_report: Option<ReloadAllReport>,
    /// Set to `true` when the user closes the window (`Esc` or close button) so the Wayland
    /// `calloop` event loop exits cleanly.
    pub should_close: bool,
    /// Set to `true` when typography families changed externally and need `Tx::set_font_families`.
    pub pending_font_sync: bool,
}

impl SettingsState {
    /// Creates a new [`SettingsState`] populated from `host` and opened on `initial_target`.
    #[must_use]
    pub fn new(host: Arc<dyn KylverSettingsHost>, initial_target: impl Into<PageTarget>) -> Self {
        let (theme_snapshot, shell_config) = (host.theme_snapshot(), host.shell_config());
        let t = &theme_snapshot.tokens;

        let mut state = Self {
            look: build_look(&theme_snapshot, &shell_config, true),
            window_inner_gap: fields::window_gap(f64::from(t.space.inner_gap)),
            window_outer_gap: fields::window_gap(f64::from(t.space.outer_gap)),
            roundness_field: fields::roundness(t),
            base_radius_field: fields::base_radius(t),
            scrollbar_hover_width: fields::hover_width(&shell_config),
            bg_transparency: fields::opacity_pct(t.transparency.surface_opacity),
            raised_transparency: fields::opacity_pct(t.transparency.raised_opacity),
            backdrop_blur: fields::backdrop_blur(t),
            unfocused_multiplier: fields::unfocused_multiplier(t),
            glow_blur: fields::effect_blur(f64::from(t.effects.glow_blur)),
            glow_spread: fields::effect_spread(f64::from(t.effects.glow_spread)),
            shadow_blur: fields::effect_blur(f64::from(t.effects.shadow_blur)),
            shadow_spread: fields::effect_spread(f64::from(t.effects.shadow_spread)),
            shadow_offset_y: fields::shadow_offset(t),
            menu_backdrop_dim: fields::percentage(f64::from(shell_config.launcher.backdrop_dim)),
            workspace_slide_gap: fields::slide_gap(t),
            bar_height_scale: fields::bar_scale(&shell_config),
            theme_catalog: host.theme_catalog(),
            pinned_items: host.pinned_items(),
            decorations: host.list_decorations(),
            layouts: host.list_layouts(),
            workspace_layouts: host.workspace_layouts(),
            keybinds: Vec::new(),
            resize_step_px: kylver_luau::DEFAULT_RESIZE_STEP_PX,
            lockscreen_keybind_policy: LockscreenKeybindPolicy::default(),
            universal_copy_paste_policy: UniversalCopyPastePolicy::default(),
            extensions: host.list_extensions(),
            luau_configs: host.luau_configs(),
            diagnostics: host.diagnostics(),
            config_health: ConfigHealth::default(),
            input_config: host.load_input_config(),
            displays: host.load_displays(),
            brightness_holds: BTreeMap::new(),
            hdr: host.load_hdr_settings(),
            calibration_owns_stay_awake: false,
            hdr_windows_query: TextEdit::new(""),
            selected_hdr_rule_id: None,
            hdr_add_profile_open: false,
            hdr_installed_apps: Vec::new(),
            hdr_draft_output_scoped: false,
            window_rules: host.load_window_rules(),
            transparency_add_open: false,
            transparency_draft: TransparencyRuleDraft::default(),
            pending_scroll_target: None,
            network: host.load_network(),
            bluetooth: host.load_bluetooth(),
            audio: host.load_audio(),
            power_lock: host.load_power_lock(),
            power_inhibitors_expanded: false,
            autostart_entries: host.list_autostart(),
            sync_enabled: false,
            sync_auto: false,
            sync_global_tone: ThemeTone::Default,
            sync_targets: Vec::new(),
            selected_sync_target: None,
            collapsed_sync_search: None,
            sync_preview: None,
            sync_preview_modal_open: false,
            expanded_sync_diffs: BTreeSet::new(),
            sync_feedback: None,
            sync_revert_conflict: None,
            sync_write_confirm: None,
            window_active: true,
            page: SettingsPage::default(),
            search_query: TextEdit::new(""),
            theme_query: TextEdit::new(""),
            theme_filter: ThemeFilter::All,
            wallpaper_target_output: None,
            wallpaper_hdr_cache: (None, false),
            open_choice: None,
            recording_keybind: None,
            recording_generation: 0,
            pending_recording_cancel: None,
            selected_extension_id: None,
            collapsed_extension_search: None,
            selected_layout_id: None,
            collapsed_layout_search: None,
            expanded_tracebacks: BTreeSet::new(),
            confirm_reset_all: false,
            reset_selection: ResetSelection::default(),
            confirm_reset_bar: false,
            selected_display_connector: None,
            display_draft_outputs: Vec::new(),
            display_revert_pending: None,
            display_canvas_state: MonitorCanvasState::default(),
            bar_widget_drag: BarWidgetDragState::default(),
            pinned_item_drag: PinnedItemDragState::default(),
            selected_xkb_layout_add: None,
            wifi_passphrase_target_ssid: None,
            wifi_passphrase_draft: String::new(),
            bluetooth_remove_confirm_addr: None,
            network_forget_confirm_uuid: None,
            hardware_ops: HardwareOps::default(),
            startup: StartupUiState::default(),
            startup_app_picker: StartupAppPickerState::new(),
            font_picker_sans: FontPickerState::new(FontSlot::Sans),
            font_picker_mono: FontPickerState::new(FontSlot::Mono),
            nav: NavState::default(),
            rail_bar: settings_bar(),
            page_bar: settings_bar(),
            theme_bar: settings_bar(),
            sync_preview_bar: settings_bar(),
            text_edits: HashMap::new(),
            draft_edits: HashMap::new(),
            slider_fields: HashMap::new(),
            save_error: None,
            status_banner: None,
            last_reload_report: None,
            should_close: false,
            pending_font_sync: false,
            theme_snapshot,
            shell_config,
            host,
        };
        state.finalize_init(&initial_target.into());
        state
    }

    fn refresh_keybinds(&mut self) {
        self.keybinds = self.host.keybinds();
        self.resize_step_px = self.host.resize_step_px();
        self.lockscreen_keybind_policy = self.host.lockscreen_keybind_policy();
        self.universal_copy_paste_policy = self.host.universal_copy_paste_policy();
        self.sync_shortcut_conflicts();
    }

    fn finalize_init(&mut self, target: &PageTarget) {
        self.refresh_keybinds();
        self.refresh_sync();
        self.refresh_wallpaper_hdr_cache();
        self.selected_display_connector = default_selected_display(&self.displays.outputs);
        self.display_draft_outputs
            .clone_from(&self.displays.outputs);
        let _ = self.sync_compositor_hdr_revert_state(&[]);
        self.apply_page_target(target);
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.clear_awaiting_sync();
    }

    /// Applies a cold- or hot-launch [`PageTarget`], clearing global search whenever `section` is
    /// specified, pre-selecting the requested (or first HDR-capable) display connector, and arming
    /// [`Self::pending_scroll_target`].
    pub fn apply_page_target(&mut self, target: &PageTarget) {
        if target.section.is_some() {
            self.search_query.clear();
        }
        self.navigate_to(target.page);
        self.nav.rail.pending_scroll = true;
        if target.page == SettingsPage::Displays {
            if let Some(conn) = target.connector.as_deref()
                && self.displays.outputs.iter().any(|o| o.name == conn)
            {
                self.select_display(conn);
            } else if target.section.as_deref() == Some("hdr")
                && let Some(first_hdr) = self
                    .displays
                    .outputs
                    .iter()
                    .find(|o| o.hdr_capable)
                    .map(|o| o.name.clone())
            {
                self.select_display(&first_hdr);
            }
        }
        self.pending_scroll_target = target
            .section
            .as_deref()
            .and_then(navigation::scroll_key_for_section);
        if self.pending_scroll_target.is_some() {
            self.nav.page_scroll.pending_offset = None;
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
        let blur_px = if t.frosted_glass && valid_blur(t.backdrop_blur) {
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

    pub fn set_rail_collapsed(&mut self, collapsed: bool) {
        if self.nav.rail.collapsed == collapsed {
            return;
        }
        self.nav.rail.collapsed = collapsed;
        self.nav.rail.pending_scroll = true;
    }

    pub fn toggle_rail(&mut self) {
        self.set_rail_collapsed(!self.nav.rail.collapsed);
    }

    /// Starts a bar widget pointer drag session for `widget_id` originating at `(zone, index)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "drag press captures source identity, window coordinates, and preview width"
    )]
    pub fn begin_bar_widget_drag(
        &mut self,
        zone: BarZone,
        index: usize,
        widget_id: String,
        widget_label: String,
        start_window: [f32; 2],
        grab_offset: [f32; 2],
        ghost_width: f32,
    ) {
        self.open_choice = None;
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.bar_widget_drag.active = Some(ActiveBarWidgetDrag {
            widget_id,
            widget_label,
            source_zone: zone,
            source_index: index,
            start_window,
            pointer_window: start_window,
            grab_offset,
            ghost_width,
            dragging: false,
            drop_target: None,
        });
    }

    /// Switches active page and dismisses open popovers, inline forms, and keybind recording.
    pub fn navigate_to(&mut self, page: SettingsPage) {
        let page_changed = self.page != page;
        if page_changed {
            self.save_current_page_scroll();
        }
        self.page = page;
        self.pending_scroll_target = None;
        self.nav.pending_focus_target = None;
        self.nav.revealed_row_key = None;
        if page_changed {
            self.nav.page_scroll.pending_offset = Some(self.nav.page_scroll.saved_offset(page));
            self.nav.page_scroll.mark_awaiting_sync();
            self.nav.rail.pending_scroll = true;
        }
        self.open_choice = None;
        self.recording_keybind = None;
        self.nav.keybind_search.recording = false;
        self.confirm_reset_all = false;
        self.confirm_reset_bar = false;
        self.sync_preview_modal_open = false;
        self.expanded_sync_diffs.clear();
        self.sync_revert_conflict = None;
        self.sync_write_confirm = None;
        self.cancel_wifi_passphrase();
        self.bluetooth_remove_confirm_addr = None;
        self.network_forget_confirm_uuid = None;
        self.display_canvas_state.dragging_name = None;
        self.display_canvas_state.drag_preview_logical = None;
        let _ = self.cancel_active_drag();
        if page_changed {
            self.startup.remove_confirm_id = None;
            self.startup_app_picker.close();
            self.bar_widget_drag.clear_geometry();
            self.pinned_item_drag.clear_geometry();
            if self
                .nav
                .status_banner_page
                .is_some_and(|origin| origin != page)
            {
                self.clear_status_banner();
            }
        }
        self.close_font_pickers();
        self.page_bar.release();
        self.theme_bar.release();
        self.sync_preview_bar.release();
    }

    /// Jumps directly to the Extensions page with `ext_id` selected (used by Bar zone gear icons).
    pub fn open_extension_settings(&mut self, ext_id: &str) {
        self.search_query.clear();
        self.select_extension(ext_id);
        self.navigate_to(SettingsPage::Extensions);
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.mark_awaiting_sync();
    }

    pub fn open_extension_errors(&mut self) -> Option<String> {
        let first_id = self
            .extensions
            .iter()
            .find(|ext| matches!(ext.health, crate::host::ExtensionHealth::Error(_)))
            .map(|ext| ext.id.clone())?;
        self.clear_search_return();
        self.open_extension_settings(&first_id);
        self.search_query.replace_text("error");
        self.expanded_tracebacks.insert(first_id.clone());
        Some(first_id)
    }

    /// Updates compositor window activation state so the unfocused transparency multiplier applies
    /// live.
    pub fn set_window_active(&mut self, active: bool) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        if !active {
            let _ = self.cancel_active_drag();
            self.display_canvas_state.dragging_name = None;
            self.display_canvas_state.drag_preview_logical = None;
        }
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
        self.layouts = self.host.list_layouts();
        self.workspace_layouts = self.host.workspace_layouts();
        self.refresh_keybinds();
        self.extensions = self.host.list_extensions();
        self.luau_configs = self.host.luau_configs();
        self.diagnostics = self.host.diagnostics();
        self.refresh_input();
        self.refresh_displays();
        self.refresh_hdr();
        self.refresh_network();
        self.refresh_bluetooth();
        self.refresh_audio();
        self.refresh_power_lock();
        self.refresh_autostart();
        self.refresh_sync();
        self.config_health = self.host.config_health();

        self.reconcile_extension_selection();
        self.reconcile_layout_selection();
        self.refresh_wallpaper_hdr_cache();
        self.rebuild_look();
        if self.look.families != prev_families {
            self.pending_font_sync = true;
        }
        self.sync_controls();
    }

    /// Selectively reloads state affected by a filesystem watcher [`ConfigChange`].
    pub fn reload_for_change(&mut self, change: ConfigChange) {
        self.refresh_unfocused_editors();
        match change {
            ConfigChange::Input => self.refresh_input(),
            ConfigChange::Monitors => self.refresh_displays(),
            ConfigChange::Hdr => self.refresh_hdr(),
            ConfigChange::Autostart => self.refresh_autostart(),
            ConfigChange::SyncConfig => self.refresh_sync(),
            ConfigChange::Sync => {
                let _ = self.host.sync_reload_plugins();
                self.refresh_sync();
            }
            ConfigChange::Theme
            | ConfigChange::ShellConfig
            | ConfigChange::Keybinds
            | ConfigChange::Pins => self.refresh_from_host(),
        }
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
        self.window_inner_gap.sync(f64::from(t.space.inner_gap));
        self.window_outer_gap.sync(f64::from(t.space.outer_gap));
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
        let keep_startup_draft = self.has_startup_draft();
        self.text_edits.retain(|_, ed| ed.focused);
        self.draft_edits.retain(|key, ed| {
            ed.focused || (keep_startup_draft && crate::pages::startup::is_draft_key(key))
        });
        if !keep_startup_draft {
            self.clear_startup_draft_fallbacks();
        }
        self.slider_fields.retain(|_, sf| sf.slider.dragging());
    }

    /// Clears unfocused dynamic text & slider caches on external config reloads without clobbering
    /// any currently focused text box, draft input, or actively dragged slider.
    pub fn refresh_unfocused_editors(&mut self) {
        self.text_edits.retain(|_, ed| ed.focused);
        self.slider_fields.retain(|_, sf| sf.slider.dragging());
    }

    /// Requests closing the Settings window.
    pub fn close(&mut self, tx: &mut Tx) {
        self.open_choice = None;
        self.recording_keybind = None;
        self.nav.keybind_search.recording = false;
        let _ = self.cancel_active_drag();
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.notify_calibration_window_closed();
        self.should_close = true;
        tx.quit();
    }

    // ── Host Mutation Helpers ─────────────────────────────────────────────────

    pub(crate) fn set_status_banner(&mut self, msg: String) {
        self.set_status_banner_for_page(msg, self.page);
    }

    pub(crate) fn set_status_banner_for_page(&mut self, msg: String, page: SettingsPage) {
        if page != self.page && self.visible_status_banner().is_some() {
            return;
        }
        self.status_banner = Some(msg);
        self.nav.status_banner_page = Some(page);
    }

    pub(crate) fn clear_status_banner(&mut self) {
        self.status_banner = None;
        self.nav.status_banner_page = None;
    }

    #[must_use]
    pub fn visible_status_banner(&self) -> Option<&str> {
        match self.nav.status_banner_page {
            Some(origin) if origin != self.page => None,
            _ => self.status_banner.as_deref(),
        }
    }

    fn record_host_result(&mut self, result: Result<(), String>, ok_banner: Option<String>) {
        self.record_host_result_for_page(result, ok_banner, self.page);
    }

    pub(crate) fn record_host_result_for_page(
        &mut self,
        result: Result<(), String>,
        ok_banner: Option<String>,
        origin_page: SettingsPage,
    ) {
        match result {
            Ok(()) => {
                self.save_error = None;
                match ok_banner {
                    Some(msg) => self.set_status_banner_for_page(msg, origin_page),
                    None if origin_page == self.page
                        || self.nav.status_banner_page == Some(origin_page) =>
                    {
                        self.clear_status_banner();
                    }
                    None => {}
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings host mutation failed");
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub(crate) fn guard_config_write(&mut self, kind: ConfigFileKind) -> bool {
        if let Some(msg) = self.config_health.write_guard_error(kind) {
            self.save_error = Some(msg);
            self.clear_status_banner();
            return false;
        }
        true
    }

    pub fn open_config_file(&mut self, kind: ConfigFileKind) {
        let path = self
            .config_health
            .error_for(kind)
            .map(|(p, _)| p.to_path_buf())
            .unwrap_or_else(|| self.diagnostics.config_dir.join(kind.file_name()));
        self.open_in_editor(&kylver_services::EditorTarget::File(path));
    }

    pub fn retry_config_file(&mut self, kind: ConfigFileKind) {
        self.refresh_from_host();
        if !self.config_health.status(kind).is_error() {
            self.save_error = None;
            self.set_status_banner(format!("Reloaded {}", kind.file_name()));
        } else {
            self.save_error = None;
            self.clear_status_banner();
        }
    }

    pub fn backup_and_reset_config(&mut self, kind: ConfigFileKind) {
        match self.host.backup_and_reset_config(kind) {
            Ok(msg) => {
                self.save_error = None;
                self.set_status_banner(msg);
                self.clear_cached_editors();
                self.refresh_from_host();
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    /// Persists an updated [`ShellConfig`] and rebuilds [`Self::look`] + controls.
    pub fn commit_shell_config(&mut self, next: ShellConfig) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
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

    /// Removes a pinned item from `pins.toml`.
    pub fn unpin_launcher_item(&mut self, id: &str) {
        self.record_host_result(self.host.unpin_item(id), None);
        self.refresh_from_host();
    }

    /// Reloads launcher providers (`.desktop` apps, `pins.toml`, recents).
    pub fn reload_launcher(&mut self) {
        match self.host.reload_launcher() {
            Ok(status) => {
                self.save_error = None;
                self.set_status_banner(status.banner_message());
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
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

    pub fn send_test_notification(&mut self) {
        match self.host.send_test_notification() {
            Ok(outcome) => self.record_host_result(Ok(()), Some(outcome.status_message())),
            Err(err) => self.record_host_result(Err(err), None),
        }
    }

    /// Removes `app_name` (case-insensitively) from `[notifications] muted_apps`.
    pub fn remove_muted_notification_app(&mut self, app_name: &str) {
        let needle = app_name.trim().to_ascii_lowercase();
        let mut next = self.shell_config.notifications.clone();
        next.muted_apps
            .retain(|entry| entry.trim().to_ascii_lowercase() != needle);
        self.set_notifications_config(next);
    }
}

fn valid_blur(blur: f32) -> bool {
    blur.is_finite() && blur > 0.0
}

fn default_selected_display(outputs: &[OutputSummary]) -> Option<String> {
    outputs
        .iter()
        .find(|o| o.focused)
        .or_else(|| outputs.first())
        .map(|o| o.name.clone())
}

fn build_look(snapshot: &ThemeSnapshot, shell: &ShellConfig, window_active: bool) -> KylverLook {
    let hover_width = shell
        .scrollbars
        .expand_on_hover
        .then_some(shell.scrollbars.hover_width as f32);
    let theme = shell.shell_theme(snapshot.clone());
    KylverLook::from_tokens_with_focus(&theme.tokens, window_active)
        .with_scrollbar_hover_width(hover_width)
}

#[cfg(test)]
mod tests;
