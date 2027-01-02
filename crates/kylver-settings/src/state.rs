// SPDX-License-Identifier: MIT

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
    AudioTarget, ConfigFileKind, ConfigHealth, DecorationPackSummary, DesktopWidgetsSnapshot,
    DisplaysSnapshot, ExtensionSettingsDescriptor, HdrSettingsSnapshot, InputConfigSnapshot,
    KeybindEntry, KylverSettingsHost, LayoutPluginSummary, LuauConfigEntry,
    NetworkSettingsSnapshot, PinnedItemSummary, PowerLockSnapshot, ReloadAllReport, ResetSelection,
    SettingsDiagnostics, ThemeCatalogEntry,
};
use crate::pages::bar::{ActiveBarWidgetDrag, BarWidgetDragState};
use crate::pages::power_lock::{IdleStage, SavedIdleDelays};
use crate::pages::startup::StartupAppPickerState;
use crate::watcher::ConfigChange;

mod appearance;
pub(crate) mod audio_routing;
mod audio_volume;
mod bar;
pub use audio_routing::{
    ActiveAudioWireDrag, AppOrderKey, AudioGraphGeometry, AudioMoveIntent, AudioRoutingUiState,
    AudioStableOrder, AudioUndoEntry, AudioViewMode, CONFIRM_PULSE_DURATION, ConfirmPulse,
    DEVICE_SNAP_MARGIN_PX, GRAPH_AUTO_MAX_ROWS, GRAPH_MIN_CONTENT_WIDTH, KeyboardWireOrigin,
    PENDING_MOVE_TIMEOUT, PendingAudioMove, PendingMoveStage, ReconcileEffects, RoutePrefError,
    RoutingFeedback, WIRE_DRAG_THRESHOLD_PX,
};
pub(crate) use bar::builtin_bar_widget_label;
mod bluetooth;
mod color_picker;
mod color_profile;
mod desktop_widgets;
pub use desktop_widgets::{DesktopWidgetsUiState, IMPORT_DRAFT_KEY};
mod devices;
mod diagnostics;
mod displays;
mod extensions;
mod fields;
mod hdr;
mod keybind_search;
mod keyboard;
mod launcher;
mod navigation;
mod network;
mod poll;
mod rules;
mod sync;
mod theme_ownership;
mod updates;
mod window_styles;
pub use color_picker::{ColorLayerTarget, CustomColorPickerState, hsv_to_rgb, rgb_to_hsv};
pub use theme_ownership::{CloneThemeModalState, ResetStockModalState, ThemeOwnershipUiState};
pub use updates::UPDATE_COMMAND_COPY_KEY;
pub use window_styles::WindowStylesUiState;
mod system;

pub use bluetooth::{
    BluetoothAdapterPendingOp, BluetoothDevicePendingOp, BluetoothDiscoveryFailure,
};
pub use diagnostics::{DIAGNOSTICS_COPY_KEY, DiagnosticsRunState};
pub use hdr::{
    HDR_DRAFT_APP_ID_EDIT_KEY, HDR_DRAFT_APP_ID_ERROR, HDR_DRAFT_APP_ID_FIELD_KEY,
    HDR_DRAFT_APP_ID_INPUT_KEY,
};
pub use network::{NetworkDeviceFailure, NetworkDevicePendingOp};
pub use rules::TransparencyRuleDraft;

pub use keyboard::{KeybindFilter, KeybindSearchState, key_event_to_chord};
pub use launcher::{HiddenLauncherItemSummary, LauncherUiState, resolve_hidden_launcher_items};
pub use navigation::{
    NAV_ENTRIES, NAV_GROUPS, NavEntry, NavGroup, NavSection, PageTarget, SettingRowLink,
    SettingsPage, parse_page_target,
};
pub use sync::{
    SyncPauseScope, SyncRevertConflict, SyncWriteConfirm, is_safe_sync_target_id,
    target_has_conflict,
};

pub const DISPLAY_REVERT_TIMEOUT_SECS: u8 = 15;

#[derive(Clone, Debug)]
pub struct DisplayRevertPending {
    pub previous_outputs: Vec<OutputSummary>,
    pub remaining_secs: u8,
    pub last_tick: Instant,
    pub compositor_hdr_outputs: BTreeSet<String>,
    pub pre_hdr_local_revert_outputs: BTreeSet<String>,
    pub has_local_non_hdr_changes: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeFilter {
    #[default]
    All,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RailState {
    pub(crate) collapsed: bool,
    pub(crate) compact: bool,
    pub(crate) pending_scroll: bool,
}

#[derive(Debug, Default)]
pub(crate) struct PageScrollState {
    offsets: HashMap<SettingsPage, f32>,
    pub(crate) pending_offset: Option<f32>,
    awaiting_sync: Rc<Cell<bool>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SearchUiState {
    pub(crate) selected_index: usize,
    pub(crate) last_query: String,
}

#[derive(Debug, Default)]
pub(crate) struct NavState {
    pub(crate) rail: RailState,
    pub(crate) page_scroll: PageScrollState,
    pub(crate) status_banner_page: Option<SettingsPage>,
    pub(crate) pending_focus_target: Option<String>,
    pub(crate) link_return: Option<navigation::LinkReturnState>,
    pub(crate) search_return: Option<crate::search_results::SearchReturnState>,
    pub(crate) search_ui: SearchUiState,
    pub(crate) revealed_row_key: Option<String>,
    pub(crate) expanded_disclosures: BTreeSet<String>,
    pub(crate) collapsed_search_disclosures: BTreeMap<String, u64>,
    pub(crate) collapsed_sync_search: Option<u64>,
    pub(crate) collapsed_extension_search: Option<u64>,
    pub(crate) collapsed_layout_search: Option<u64>,
    pub(crate) keybind_search: KeybindSearchState,
    pub(crate) keybind_query: TextEdit,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartupAddMode {
    PickInstalledApp,
    #[default]
    ManualCommand,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupUiState {
    pub add_open: bool,
    pub add_mode: StartupAddMode,
    pub draft_name: String,
    pub draft_exec: String,
    pub draft_comment: String,
    pub draft_terminal: bool,
    pub remove_confirm_id: Option<String>,
}

#[derive(Default)]
pub(crate) struct HardwareOps {
    pub(crate) bluetooth: bluetooth::BluetoothOpsState,
    pub(crate) diagnostics: diagnostics::SystemDiagnosticsState,
    pub(crate) network: network::NetworkDeviceOpsState,
    pub(crate) saved_idle_delays: SavedIdleDelays,
    pub(crate) slider_sync: SliderSyncState,
    pub(crate) color_profile_ui: crate::pages::displays::color_profile_state::ColorProfileUiState,
    pub(crate) color_profile_worker: Option<color_profile::ColorProfileWorkerHandle>,
    pub(crate) display_identify_lease: displays::DisplayIdentifyLease,
    pub(crate) updates: updates::UpdatesOpsState,
}

pub(crate) type SliderFlushFn = Rc<dyn Fn(&mut SettingsState, Instant, &mut Tx)>;
pub(crate) type KeyedNumberCommitFn = Rc<dyn Fn(&mut SettingsState, f64, &mut Tx)>;

pub(crate) struct PendingSliderCommit {
    pub(crate) due_at: Instant,
    pub(crate) flush: SliderFlushFn,
}

pub(crate) struct PendingBlurCommit {
    pub(crate) is_slider: bool,
    pub(crate) on_change: KeyedNumberCommitFn,
}

#[derive(Default)]
pub(crate) struct SliderSyncState {
    pub(crate) pending_commits: HashMap<String, PendingSliderCommit>,
    pub(crate) pending_blurs: HashMap<String, PendingBlurCommit>,
    pub(crate) audio_volume_holds: BTreeMap<AudioTarget, audio_volume::AudioVolumeHold>,
}

pub struct SettingsState {
    pub host: Arc<dyn KylverSettingsHost>,
    pub look: KylverLook,
    pub theme_snapshot: ThemeSnapshot,
    pub theme_catalog: Vec<ThemeCatalogEntry>,
    pub shell_config: ShellConfig,
    pub pinned_items: Vec<PinnedItemSummary>,
    pub decorations: Vec<DecorationPackSummary>,
    pub layouts: Vec<LayoutPluginSummary>,
    pub workspace_layouts: WorkspaceLayoutConfig,
    pub keybinds: Vec<KeybindEntry>,
    pub app_shortcuts: kylver_tokens::AppShortcutsConfig,
    pub active_app_hotkeys: Vec<kylver_protocol::ipc::AppHotkeySummary>,
    pub resize_step_px: i32,
    pub lockscreen_keybind_policy: LockscreenKeybindPolicy,
    pub universal_copy_paste_policy: UniversalCopyPastePolicy,
    pub extensions: Vec<ExtensionSettingsDescriptor>,
    pub luau_configs: Vec<LuauConfigEntry>,
    pub diagnostics: SettingsDiagnostics,
    pub updates: kylver_tokens::UpdateSnapshot,
    pub config_health: ConfigHealth,
    pub input_config: InputConfigSnapshot,
    pub displays: DisplaysSnapshot,
    pub(crate) brightness_holds: BTreeMap<displays::BrightnessHoldKey, displays::BrightnessHold>,
    pub hdr: HdrSettingsSnapshot,
    pub(crate) calibration_owns_stay_awake: bool,
    pub hdr_windows_query: TextEdit,
    pub selected_hdr_rule_id: Option<String>,
    pub hdr_add_profile_open: bool,
    pub hdr_installed_apps: Vec<DesktopApp>,
    pub hdr_draft_output_scoped: bool,
    pub hdr_draft_app_id_error: Option<&'static str>,
    pub window_rules: Vec<WindowRuleSummary>,
    pub transparency_add_open: bool,
    pub transparency_draft: TransparencyRuleDraft,
    pub pending_scroll_target: Option<String>,
    pub network: NetworkSettingsSnapshot,
    pub bluetooth: BluetoothSnapshot,
    pub audio: PipeWireSnapshot,
    pub audio_routing: AudioRoutingUiState,
    pub power_lock: PowerLockSnapshot,
    pub power_inhibitors_expanded: bool,
    pub autostart_entries: Vec<AutostartEntry>,
    pub sync_enabled: bool,
    pub sync_auto: bool,
    pub sync_global_tone: ThemeTone,
    pub sync_targets: Vec<SyncPluginDescriptor>,
    pub selected_sync_target: Option<String>,
    pub sync_preview: Option<SyncPreviewReport>,
    pub sync_preview_modal_open: bool,
    pub expanded_sync_diffs: BTreeSet<(String, usize)>,
    pub sync_feedback: Option<String>,
    pub sync_revert_conflict: Option<SyncRevertConflict>,
    pub sync_write_confirm: Option<SyncWriteConfirm>,

    pub window_active: bool,
    pub page: SettingsPage,
    pub search_query: TextEdit,
    pub theme_query: TextEdit,
    pub theme_filter: ThemeFilter,
    pub wallpaper_target_output: Option<String>,
    pub(crate) wallpaper_hdr_cache: (Option<String>, bool),
    pub open_choice: Option<String>,
    pub recording_keybind: Option<String>,
    pub recording_app_shortcut: Option<(String, String)>,
    pub(crate) recording_generation: u64,
    pub(crate) pending_recording_cancel: Option<u64>,
    pub selected_extension_id: Option<String>,
    pub selected_layout_id: Option<String>,
    pub expanded_tracebacks: BTreeSet<String>,
    pub confirm_reset_all: bool,
    pub reset_selection: ResetSelection,
    pub confirm_reset_bar: bool,
    pub window_styles_ui: WindowStylesUiState,
    pub theme_ownership_ui: ThemeOwnershipUiState,
    pub desktop_widgets: DesktopWidgetsSnapshot,
    pub desktop_widgets_ui: DesktopWidgetsUiState,

    pub selected_display_connector: Option<String>,
    pub display_draft_outputs: Vec<OutputSummary>,
    pub display_revert_pending: Option<DisplayRevertPending>,
    pub display_canvas_state: MonitorCanvasState,
    pub bar_widget_drag: BarWidgetDragState,
    pub launcher_ui: LauncherUiState,
    pub selected_xkb_layout_add: Option<String>,
    pub wifi_passphrase_target_ssid: Option<String>,
    pub wifi_passphrase_draft: String,
    pub bluetooth_remove_confirm_addr: Option<String>,
    pub network_forget_confirm_uuid: Option<String>,
    pub(crate) hardware_ops: HardwareOps,
    pub startup: StartupUiState,
    pub startup_app_picker: StartupAppPickerState,

    pub font_picker_sans: FontPickerState,
    pub font_picker_mono: FontPickerState,

    pub window_inner_gap: SliderFieldState,
    pub window_outer_gap: SliderFieldState,
    pub roundness_field: NumberFieldState,
    pub base_radius_field: NumberFieldState,
    pub scrollbar_hover_width: SliderFieldState,
    pub bg_transparency: SliderFieldState,
    pub raised_transparency: SliderFieldState,
    pub backdrop_blur: SliderFieldState,
    pub unfocused_multiplier: SliderFieldState,
    pub glow_blur: SliderFieldState,
    pub glow_spread: SliderFieldState,
    pub shadow_blur: SliderFieldState,
    pub shadow_spread: SliderFieldState,
    pub shadow_offset_y: SliderFieldState,
    pub menu_backdrop_dim: SliderFieldState,
    pub workspace_slide_gap: SliderFieldState,
    pub bar_height_scale: SliderFieldState,

    pub(crate) nav: NavState,
    pub rail_bar: ScrollBar,
    pub page_bar: ScrollBar,
    pub theme_bar: ScrollBar,
    pub sync_preview_bar: ScrollBar,
    pub updates_notes_bar: ScrollBar,

    pub text_edits: HashMap<String, TextEdit>,
    pub draft_edits: HashMap<String, TextEdit>,
    pub slider_fields: HashMap<String, SliderFieldState>,

    pub save_error: Option<String>,
    pub status_banner: Option<String>,
    pub last_reload_report: Option<ReloadAllReport>,
    pub should_close: bool,
    pub pending_font_sync: bool,
}

impl SettingsState {
    #[must_use]
    pub fn new(host: Arc<dyn KylverSettingsHost>, initial_target: impl Into<PageTarget>) -> Self {
        let (theme_snapshot, shell_config) = (host.theme_snapshot(), host.shell_config());
        let t = &theme_snapshot.tokens;
        Self {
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
            app_shortcuts: kylver_tokens::AppShortcutsConfig::default(),
            active_app_hotkeys: Vec::new(),
            resize_step_px: kylver_luau::DEFAULT_RESIZE_STEP_PX,
            lockscreen_keybind_policy: LockscreenKeybindPolicy::default(),
            universal_copy_paste_policy: UniversalCopyPastePolicy::default(),
            extensions: host.list_extensions(),
            luau_configs: host.luau_configs(),
            diagnostics: host.diagnostics(),
            updates: updates::normalize_idle_update_snapshot(host.update_snapshot()),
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
            hdr_draft_app_id_error: None,
            window_rules: host.load_window_rules(),
            transparency_add_open: false,
            transparency_draft: TransparencyRuleDraft::default(),
            pending_scroll_target: None,
            network: host.load_network(),
            bluetooth: host.load_bluetooth(),
            audio: host.load_audio(),
            audio_routing: AudioRoutingUiState::default(),
            power_lock: host.load_power_lock(),
            power_inhibitors_expanded: false,
            autostart_entries: host.list_autostart(),
            sync_enabled: false,
            sync_auto: false,
            sync_global_tone: ThemeTone::Default,
            sync_targets: Vec::new(),
            selected_sync_target: None,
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
            recording_app_shortcut: None,
            recording_generation: 0,
            pending_recording_cancel: None,
            selected_extension_id: None,
            selected_layout_id: None,
            expanded_tracebacks: BTreeSet::new(),
            confirm_reset_all: false,
            reset_selection: ResetSelection::default(),
            confirm_reset_bar: false,
            window_styles_ui: WindowStylesUiState::default(),
            theme_ownership_ui: ThemeOwnershipUiState::default(),
            desktop_widgets: host.desktop_widgets_snapshot(),
            desktop_widgets_ui: DesktopWidgetsUiState::default(),
            selected_display_connector: None,
            display_draft_outputs: Vec::new(),
            display_revert_pending: None,
            display_canvas_state: MonitorCanvasState::default(),
            bar_widget_drag: BarWidgetDragState::default(),
            launcher_ui: LauncherUiState::default(),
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
            updates_notes_bar: settings_bar(),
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
        }
        .finalized(&initial_target.into())
    }

    fn finalized(mut self, initial_target: &PageTarget) -> Self {
        self.refresh_hidden_launcher_items();
        self.audio_routing.last_generation = self.audio.routing.generation;
        self.finalize_init(initial_target);
        self
    }

    fn refresh_keybinds(&mut self) {
        self.keybinds = self.host.keybinds();
        self.app_shortcuts = self.host.app_shortcuts_config();
        self.active_app_hotkeys = self.host.active_app_hotkeys();
        self.resize_step_px = self.host.resize_step_px();
        self.lockscreen_keybind_policy = self.host.lockscreen_keybind_policy();
        self.universal_copy_paste_policy = self.host.universal_copy_paste_policy();
        self.sync_shortcut_conflicts();
    }

    fn finalize_init(&mut self, target: &PageTarget) {
        self.hardware_ops.saved_idle_delays =
            SavedIdleDelays::from_idle_config(&self.shell_config.idle);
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

    pub fn apply_page_target(&mut self, target: &PageTarget) {
        if target.section.is_some() {
            self.search_query.clear();
        }
        self.navigate_to(target.page);
        self.nav.rail.pending_scroll = true;
        if target.page == SettingsPage::WindowStyles {
            self.apply_window_styles_page_target(target);
        } else if target.page == SettingsPage::Windows {
            self.apply_windows_page_target(target);
        } else if target.page == SettingsPage::Displays {
            self.apply_displays_page_target(target);
        }
        self.pending_scroll_target = if self.page == SettingsPage::WindowStyles {
            None
        } else {
            target
                .section
                .as_deref()
                .and_then(navigation::scroll_key_for_section)
        };
        if self.pending_scroll_target.is_some() {
            self.nav.page_scroll.pending_offset = None;
        }
    }

    fn apply_window_styles_page_target(&mut self, target: &PageTarget) {
        let style_state = target
            .connector
            .as_deref()
            .or(target.section.as_deref())
            .and_then(kylver_tokens::WindowStyleState::from_slug);
        if let Some(state) = style_state {
            self.select_window_style_state(state);
        }
    }

    fn apply_windows_page_target(&mut self, target: &PageTarget) {
        if matches!(target.section.as_deref(), Some("styles" | "window-styles")) {
            let style_state = target
                .connector
                .as_deref()
                .and_then(kylver_tokens::WindowStyleState::from_slug)
                .unwrap_or(kylver_tokens::WindowStyleState::Dragging);
            self.open_window_styles(style_state);
        }
    }

    fn apply_displays_page_target(&mut self, target: &PageTarget) {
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

    #[must_use]
    pub fn glass_spec(&self) -> PanelGlassSpec {
        let t = &self.look.transparency;
        if !t.enabled {
            return PanelGlassSpec::default();
        }
        let opacity_u8 = (t.surface_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if opacity_u8 == u8::MAX {
            return PanelGlassSpec {
                blur_px: 0,
                opacity_u8,
            };
        }
        let blur_px = if t.frosted_glass && valid_blur(t.backdrop_blur) {
            t.backdrop_blur.round().clamp(0.0, 64.0) as u32
        } else {
            0
        };
        PanelGlassSpec {
            blur_px,
            opacity_u8,
        }
    }

    #[must_use]
    pub fn is_shell_disabled(&self) -> bool {
        self.diagnostics.is_shell_disabled()
    }

    #[must_use]
    pub fn shell_disabled_message(&self) -> Option<&'static str> {
        self.diagnostics.shell_disabled_message()
    }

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

    pub fn navigate_to(&mut self, page: SettingsPage) {
        let prev_page = self.page;
        let page_changed = prev_page != page;
        if page_changed {
            self.save_current_page_scroll();
        }
        self.page = page;
        self.pending_scroll_target = None;
        self.nav.pending_focus_target = None;
        self.nav.link_return = None;
        self.nav.revealed_row_key = None;
        if page_changed {
            self.nav.page_scroll.pending_offset = Some(self.nav.page_scroll.saved_offset(page));
            self.nav.page_scroll.mark_awaiting_sync();
            self.nav.rail.pending_scroll = true;
        }
        self.open_choice = None;
        self.window_styles_ui.custom_color_modal = None;
        self.theme_ownership_ui.reset_modal = None;
        self.theme_ownership_ui.clone_modal = None;
        self.recording_keybind = None;
        self.recording_app_shortcut = None;
        self.nav.keybind_search.recording = false;
        self.confirm_reset_all = false;
        self.confirm_reset_bar = false;
        self.sync_preview_modal_open = false;
        self.expanded_sync_diffs.clear();
        self.sync_revert_conflict = None;
        self.sync_write_confirm = None;
        self.cancel_wifi_passphrase();
        self.clear_bluetooth_remove_confirm();
        self.network_forget_confirm_uuid = None;
        self.display_canvas_state.dragging_name = None;
        self.display_canvas_state.drag_preview_logical = None;
        let _ = self.cancel_active_drag();
        if page_changed {
            self.startup.remove_confirm_id = None;
            self.startup_app_picker.close();
            self.bar_widget_drag.clear_geometry();
            self.launcher_ui.pinned_item_drag.clear_geometry();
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
        self.updates_notes_bar.release();
        if page_changed && page != SettingsPage::Displays {
            self.clear_display_identify();
        }
        if page_changed {
            if prev_page == SettingsPage::Audio || page == SettingsPage::Audio {
                self.audio_routing.order.clear();
            }
            if page == SettingsPage::Audio {
                self.refresh_audio_snapshot();
            } else {
                self.sync_audio_mic_monitor();
            }
        }
    }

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
        self.expanded_tracebacks.insert(first_id.clone());
        Some(first_id)
    }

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
        self.sync_audio_mic_monitor();
        self.rebuild_look();
    }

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

    pub fn refresh_from_host(&mut self) {
        let prev_families = self.look.families.clone();
        self.theme_snapshot = self.host.theme_snapshot();
        self.theme_catalog = self.host.theme_catalog();
        self.shell_config = self.host.shell_config();
        self.pinned_items = self.host.pinned_items();
        self.refresh_hidden_launcher_items();
        self.decorations = self.host.list_decorations();
        self.layouts = self.host.list_layouts();
        self.workspace_layouts = self.host.workspace_layouts();
        self.refresh_keybinds();
        self.extensions = self.host.list_extensions();
        self.desktop_widgets = self.host.desktop_widgets_snapshot();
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
        if !self.is_checking_for_updates() {
            self.refresh_updates_snapshot();
        }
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

    pub fn rebuild_look(&mut self) {
        self.look = build_look(&self.theme_snapshot, &self.shell_config, self.window_active);
    }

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

    pub(crate) fn clear_slider_holds(&mut self) {
        self.hardware_ops.slider_sync.pending_commits.clear();
        for sf in [
            &mut self.window_inner_gap,
            &mut self.window_outer_gap,
            &mut self.scrollbar_hover_width,
            &mut self.bg_transparency,
            &mut self.raised_transparency,
            &mut self.backdrop_blur,
            &mut self.unfocused_multiplier,
            &mut self.glow_blur,
            &mut self.glow_spread,
            &mut self.shadow_blur,
            &mut self.shadow_spread,
            &mut self.shadow_offset_y,
            &mut self.menu_backdrop_dim,
            &mut self.workspace_slide_gap,
            &mut self.bar_height_scale,
        ] {
            sf.clear_hold();
        }
        for sf in self.slider_fields.values_mut() {
            sf.clear_hold();
        }
    }

    fn should_keep_slider_field(&self, key: &str, sf: &SliderFieldState, now: Instant) -> bool {
        let sync = &self.hardware_ops.slider_sync;
        sf.focused()
            || sf.is_drag_or_hold_active(now)
            || sync.pending_commits.contains_key(key)
            || sync.pending_blurs.contains_key(key)
    }

    pub fn clear_cached_editors(&mut self) {
        let now = Instant::now();
        let keep_startup_draft = self.has_startup_draft();
        self.text_edits.retain(|_, ed| ed.focused);
        self.draft_edits.retain(|key, ed| {
            ed.focused || (keep_startup_draft && crate::pages::startup::is_draft_key(key))
        });
        if !keep_startup_draft {
            self.clear_startup_draft_fallbacks();
        }
        let mut fields = std::mem::take(&mut self.slider_fields);
        fields.retain(|key, sf| self.should_keep_slider_field(key, sf, now));
        self.slider_fields = fields;
    }

    pub fn refresh_unfocused_editors(&mut self) {
        let now = Instant::now();
        self.text_edits.retain(|_, ed| ed.focused);
        let mut fields = std::mem::take(&mut self.slider_fields);
        fields.retain(|key, sf| self.should_keep_slider_field(key, sf, now));
        self.slider_fields = fields;
    }

    pub fn close(&mut self, tx: &mut Tx) {
        self.flush_pending_slider_commits(tx);
        self.open_choice = None;
        self.window_styles_ui.custom_color_modal = None;
        self.theme_ownership_ui.reset_modal = None;
        self.theme_ownership_ui.clone_modal = None;
        self.recording_keybind = None;
        self.nav.keybind_search.recording = false;
        let _ = self.cancel_active_drag();
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.notify_calibration_window_closed();
        self.clear_display_identify();
        self.stop_audio_mic_monitor();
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

    pub fn commit_shell_config(&mut self, next: ShellConfig) {
        if !self.guard_config_write(ConfigFileKind::Shell) {
            return;
        }
        let normalized = next.normalized();
        self.record_host_result(self.host.save_shell_config(&normalized), None);
        self.refresh_from_host();
    }

    pub fn update_shell_config(&mut self, mutate: impl FnOnce(&mut ShellConfig)) {
        let mut next = self.shell_config.clone();
        mutate(&mut next);
        self.commit_shell_config(next);
    }

    pub fn unpin_launcher_item(&mut self, id: &str) {
        self.record_host_result(self.host.unpin_item(id), None);
        self.refresh_from_host();
    }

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

    pub fn set_notifications_config(&mut self, cfg: NotificationsConfig) {
        let clamped = cfg.clamped();
        self.update_shell_config(|shell| shell.notifications = clamped);
    }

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
