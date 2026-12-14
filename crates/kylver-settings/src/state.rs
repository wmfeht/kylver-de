//! Core state model (`SettingsState`), navigation (`SettingsPage`), live [`KylverLook`]
//! synchronization, and mutation helpers for Kylver Desktop Settings.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_kit::{IconName, KylverLook, ScrollBar};
use kylver_luau::{
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, ManifestSource,
    format_key_chord, validate_chord,
};
use kylver_protocol::ipc::{
    OutputSummary, SyncPreviewReport, SyncTargetMode, SyncTargetState, SyncToneOverride,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    AutostartEntry, BarBackgroundMode, BarDisplayMode, BarLayoutConfig, BarPosition, BarZone,
    BluetoothSnapshot, EditorTarget, LauncherLayout, LidCloseAction, NewAutostartSpec,
    NotificationsConfig, PinnedLayout, PipeWireSnapshot, PowerButtonAction, ShellConfig,
    SyncPluginDescriptor, primary_output_summary,
};
use kylver_tokens::{
    InputConfig, MAX_WINDOW_GAP, MotionOverride, SpaceOverride, SurfaceEffectsOverride,
    ThemeOverride, ThemeSnapshot, ThemeTone, TransparencyOverride, TypeOverride, WallpaperFit,
};
use rune::{Key, KeyEvent, TextEdit, Tx};
use serde_json::Value;

use crate::controls::{
    MonitorCanvasState, NumberFieldState, Range, SliderFieldState, settings_bar,
};
use crate::font_picker::{self, FontPickerState, FontSlot};
use crate::host::{
    DecorationPackSummary, DisplaysSnapshot, ExtensionSettingsDescriptor, InputConfigSnapshot,
    KeybindEntry, KylverSettingsHost, LuauConfigEntry, NetworkSettingsSnapshot, NightLightSettings,
    PinnedItemSummary, PowerLockSnapshot, SettingsDiagnostics, ThemeCatalogEntry,
    default_bar_layout,
};
use crate::pages;
use crate::pages::bar::{ActiveBarWidgetDrag, BAR_DRAG_ACTIVATE_THRESHOLD_PX, BarWidgetDragState};
use crate::watcher::ConfigChange;

/// Duration in seconds before unconfirmed display configuration changes automatically revert.
pub const DISPLAY_REVERT_TIMEOUT_SECS: u8 = 15;

/// Logical left-rail navigation section grouping related [`SettingsPage`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavSection {
    /// Theme, app sync, bar, launcher, and notification personalization.
    Personalization,
    /// Keyboard shortcuts and Luau extensions/scripts.
    Workspace,
    /// Displays, input hardware, audio, network, and Bluetooth.
    Devices,
    /// Power/lock, startup apps, system integrations, and about/diagnostics.
    System,
}

impl NavSection {
    /// Uppercase left-rail section heading label.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Personalization => "PERSONALIZATION",
            Self::Workspace => "WORKSPACE",
            Self::Devices => "DEVICES & CONNECTIVITY",
            Self::System => "SYSTEM",
        }
    }

    /// Stable lowercase key used for Rune element keys.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Personalization => "personalization",
            Self::Workspace => "workspace",
            Self::Devices => "devices",
            Self::System => "system",
        }
    }
}

/// Active page inside the Kylver Settings window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    /// Theme library, swatches, wallpaper, decoration pack, fonts, shape, scrollbars, glass,
    /// effects & motion.
    #[default]
    Appearance,
    /// External theme & settings sync, global ThemeTone, per-target overrides, diff preview &
    /// Luau reducer customization.
    AppSync,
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
    /// Multi-monitor arrangement, mode/scale/rotation, backlight/DDC brightness, and Night Light.
    Displays,
    /// Keyboard XKB layouts & repeat, mouse pointer profile, touchpad gestures, and cursor theme.
    Input,
    /// PipeWire output/input selection, live mic level meter, per-app mixer, and system sounds.
    Audio,
    /// Active Ethernet/Wi-Fi telemetry, available networks, saved profiles, and VPN toggles.
    Network,
    /// BlueZ adapter controls, discovery scanning, paired devices, and nearby pairing.
    Bluetooth,
    /// Power profiles, battery telemetry & charge limit, lid/button actions, idle & lock screen.
    PowerLock,
    /// XDG autostart `.desktop` applications launched at session login.
    Startup,
    /// Preferred editor, compositor IPC socket, XDG Desktop Portal & session integrations.
    System,
    /// Identity card, extension health summary, configuration paths, reload & reset maintenance.
    About,
}

impl SettingsPage {
    /// All sixteen settings pages in left-rail declaration order.
    pub const ALL: [Self; 16] = [
        Self::Appearance,
        Self::AppSync,
        Self::Bar,
        Self::Launcher,
        Self::Notifications,
        Self::Keybinds,
        Self::Extensions,
        Self::Displays,
        Self::Input,
        Self::Audio,
        Self::Network,
        Self::Bluetooth,
        Self::PowerLock,
        Self::Startup,
        Self::System,
        Self::About,
    ];

    /// Parses a case-insensitive page slug or alias (used by CLI, single-instance socket, and
    /// `kylverctl settings [page]`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "appearance" | "theme" | "style" | "themes" => Some(Self::Appearance),
            "app-sync" | "appsync" | "sync" | "theme-sync" | "tone" => Some(Self::AppSync),
            "bar" | "panel" | "zones" => Some(Self::Bar),
            "launcher" | "startmenu" | "menu" | "pins" => Some(Self::Launcher),
            "notifications" | "notification" | "notif" | "toasts" | "dnd" => {
                Some(Self::Notifications)
            }
            "keybinds" | "keybind" | "keys" | "shortcuts" | "hotkeys" => Some(Self::Keybinds),
            "extensions" | "extension" | "widgets" | "plugins" | "scripts" | "luau" => {
                Some(Self::Extensions)
            }
            "displays" | "display" | "monitors" | "monitor" | "night-light" | "nightlight"
            | "color" => Some(Self::Displays),
            "input" | "keyboard" | "mouse" | "touchpad" | "cursor" => Some(Self::Input),
            "audio" | "sound" | "volume" | "mic" | "pipewire" => Some(Self::Audio),
            "network" | "wifi" | "wi-fi" | "ethernet" | "vpn" => Some(Self::Network),
            "bluetooth" | "bt" => Some(Self::Bluetooth),
            "power-lock" | "powerlock" | "power" | "battery" | "idle" | "lock" | "lockscreen" => {
                Some(Self::PowerLock)
            }
            "startup" | "autostart" | "startup-apps" => Some(Self::Startup),
            "system" | "integrations" | "editor" | "ipc" => Some(Self::System),
            "about" | "diagnostics" | "info" => Some(Self::About),
            _ => None,
        }
    }

    /// Logical left-rail [`NavSection`] containing this page.
    #[must_use]
    pub const fn section(self) -> NavSection {
        match self {
            Self::Appearance | Self::AppSync | Self::Bar | Self::Launcher | Self::Notifications => {
                NavSection::Personalization
            }
            Self::Keybinds | Self::Extensions => NavSection::Workspace,
            Self::Displays | Self::Input | Self::Audio | Self::Network | Self::Bluetooth => {
                NavSection::Devices
            }
            Self::PowerLock | Self::Startup | Self::System | Self::About => NavSection::System,
        }
    }

    /// Display title rendered in the main topbar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::AppSync => "App Sync",
            Self::Bar => "Bar",
            Self::Launcher => "Launcher",
            Self::Notifications => "Notifications",
            Self::Keybinds => "Keybinds",
            Self::Extensions => "Extensions & Scripts",
            Self::Displays => "Displays & Color",
            Self::Input => "Input",
            Self::Audio => "Audio",
            Self::Network => "Network",
            Self::Bluetooth => "Bluetooth",
            Self::PowerLock => "Power & Lock",
            Self::Startup => "Startup Apps",
            Self::System => "System & Integrations",
            Self::About => "About & Diagnostics",
        }
    }

    /// Stable canonical slug key used for UI element keys, navigation, and reset scopes.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::AppSync => "app-sync",
            Self::Bar => "bar",
            Self::Launcher => "launcher",
            Self::Notifications => "notifications",
            Self::Keybinds => "keybinds",
            Self::Extensions => "extensions",
            Self::Displays => "displays",
            Self::Input => "input",
            Self::Audio => "audio",
            Self::Network => "network",
            Self::Bluetooth => "bluetooth",
            Self::PowerLock => "power-lock",
            Self::Startup => "startup",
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

/// Grouped section of left-rail navigation entries.
#[derive(Clone, Copy, Debug)]
pub struct NavGroup {
    /// Logical section category.
    pub section: NavSection,
    /// Uppercase section header title.
    pub title: &'static str,
    /// Ordered navigation entries within this section.
    pub entries: &'static [NavEntry],
}

const PERSONALIZATION_ENTRIES: [NavEntry; 5] = [
    NavEntry {
        page: SettingsPage::Appearance,
        label: "Appearance",
        subtitle: "Theme, font, roundness, glow",
        icon: IconName::Palette,
    },
    NavEntry {
        page: SettingsPage::AppSync,
        label: "App Sync",
        subtitle: "External themes, tone, reducers",
        icon: IconName::Refresh,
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
];

const WORKSPACE_ENTRIES: [NavEntry; 2] = [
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
];

const DEVICES_ENTRIES: [NavEntry; 5] = [
    NavEntry {
        page: SettingsPage::Displays,
        label: "Displays & Color",
        subtitle: "Arrangement, scale, Night Light",
        icon: IconName::Monitor,
    },
    NavEntry {
        page: SettingsPage::Input,
        label: "Input",
        subtitle: "Keyboard, mouse, touchpad, cursor",
        icon: IconName::Keyboard,
    },
    NavEntry {
        page: SettingsPage::Audio,
        label: "Audio",
        subtitle: "Output, mic meter, app mixer",
        icon: IconName::Volume,
    },
    NavEntry {
        page: SettingsPage::Network,
        label: "Network",
        subtitle: "Ethernet, Wi-Fi, saved, VPN",
        icon: IconName::Wifi,
    },
    NavEntry {
        page: SettingsPage::Bluetooth,
        label: "Bluetooth",
        subtitle: "Adapter, paired & nearby devices",
        icon: IconName::Bluetooth,
    },
];

const SYSTEM_ENTRIES: [NavEntry; 4] = [
    NavEntry {
        page: SettingsPage::PowerLock,
        label: "Power & Lock",
        subtitle: "Profiles, battery, idle, locker",
        icon: IconName::Lock,
    },
    NavEntry {
        page: SettingsPage::Startup,
        label: "Startup Apps",
        subtitle: "XDG autostart applications",
        icon: IconName::Rocket,
    },
    NavEntry {
        page: SettingsPage::System,
        label: "System",
        subtitle: "Editor, IPC socket, portal",
        icon: IconName::Sliders,
    },
    NavEntry {
        page: SettingsPage::About,
        label: "About",
        subtitle: "Versions, paths, diagnostics",
        icon: IconName::Info,
    },
];

/// Grouped left-rail navigation sections for all 16 Settings pages.
pub const NAV_GROUPS: &[NavGroup] = &[
    NavGroup {
        section: NavSection::Personalization,
        title: NavSection::Personalization.title(),
        entries: &PERSONALIZATION_ENTRIES,
    },
    NavGroup {
        section: NavSection::Workspace,
        title: NavSection::Workspace.title(),
        entries: &WORKSPACE_ENTRIES,
    },
    NavGroup {
        section: NavSection::Devices,
        title: NavSection::Devices.title(),
        entries: &DEVICES_ENTRIES,
    },
    NavGroup {
        section: NavSection::System,
        title: NavSection::System.title(),
        entries: &SYSTEM_ENTRIES,
    },
];

/// Flat canonical left-rail navigation entries for all 16 pages.
pub const NAV_ENTRIES: [NavEntry; 16] = [
    PERSONALIZATION_ENTRIES[0],
    PERSONALIZATION_ENTRIES[1],
    PERSONALIZATION_ENTRIES[2],
    PERSONALIZATION_ENTRIES[3],
    PERSONALIZATION_ENTRIES[4],
    WORKSPACE_ENTRIES[0],
    WORKSPACE_ENTRIES[1],
    DEVICES_ENTRIES[0],
    DEVICES_ENTRIES[1],
    DEVICES_ENTRIES[2],
    DEVICES_ENTRIES[3],
    DEVICES_ENTRIES[4],
    SYSTEM_ENTRIES[0],
    SYSTEM_ENTRIES[1],
    SYSTEM_ENTRIES[2],
    SYSTEM_ENTRIES[3],
];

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
    /// Cached `input.toml` config, discovered cursor themes, and live compositor input devices.
    pub input_config: InputConfigSnapshot,
    /// Cached display outputs, Night Light settings, backlight, and DDC/CI brightness.
    pub displays: DisplaysSnapshot,
    /// Cached NetworkManager devices, Wi-Fi networks, saved profiles, VPNs, and link metadata.
    pub network: NetworkSettingsSnapshot,
    /// Cached BlueZ adapter and paired/nearby Bluetooth devices.
    pub bluetooth: BluetoothSnapshot,
    /// Cached PipeWire sinks, sources, application streams, and live microphone peak meter.
    pub audio: PipeWireSnapshot,
    /// Cached UPower battery, power profiles, charge-limit, stay-awake, and idle monitor state.
    pub power_lock: PowerLockSnapshot,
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
    /// Currently selected external sync target ID on the App Sync page.
    pub selected_sync_target: Option<String>,
    /// Most recent dry-run preview report containing unified diffs, GSettings, and reload hooks.
    pub sync_preview: Option<SyncPreviewReport>,
    /// Whether the inline/modal dry-run diff preview panel is currently open.
    pub sync_preview_modal_open: bool,
    /// Status toast / banner message shown after Sync Now, Revert, Reset, or Reducer edits.
    pub sync_feedback: Option<String>,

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
    /// Selected XKB layout code staged in the Input page's layout-picker menu.
    pub selected_xkb_layout_add: Option<String>,
    /// Secured Wi-Fi SSID whose inline passphrase prompt is currently expanded.
    pub wifi_passphrase_target_ssid: Option<String>,
    /// Draft passphrase string for [`Self::wifi_passphrase_target_ssid`].
    pub wifi_passphrase_draft: String,
    /// Paired Bluetooth device MAC address awaiting two-step removal confirmation.
    pub bluetooth_remove_confirm_addr: Option<String>,
    /// Whether the inline `"+ Add Startup App"` creation form is expanded.
    pub startup_add_open: bool,
    /// Draft application display name for the Startup Apps creation form.
    pub startup_draft_name: String,
    /// Draft `Exec=` command line for the Startup Apps creation form.
    pub startup_draft_exec: String,
    /// Draft optional comment for the Startup Apps creation form.
    pub startup_draft_comment: String,
    /// Draft `Terminal=` flag for the Startup Apps creation form.
    pub startup_draft_terminal: bool,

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
        let input_config = host.load_input_config();
        let displays = host.load_displays();
        let network = host.load_network();
        let bluetooth = host.load_bluetooth();
        let audio = host.load_audio();
        let power_lock = host.load_power_lock();
        let autostart_entries = host.list_autostart();
        let sync_status = host.sync_status();
        let sync_targets = host.sync_plugin_descriptors();
        let selected_sync_target = sync_targets.first().map(|t| t.id.clone());
        let selected_extension_id = extensions.first().map(|e| e.id.clone());
        let selected_display_connector = default_selected_display(&displays.outputs);
        let display_draft_outputs = displays.outputs.clone();

        let look = build_look(&theme_snapshot, &shell_config, true);
        let t = &theme_snapshot.tokens;

        let roundness_pct = f64::from((t.roundness * 100.0).round());
        let bg_trans_pct = f64::from(((1.0 - t.transparency.surface_opacity) * 100.0).round());
        let raised_trans_pct = f64::from(((1.0 - t.transparency.raised_opacity) * 100.0).round());

        Self {
            host,
            look,
            window_inner_gap: SliderFieldState::new(
                f64::from(t.space.inner_gap),
                Range::new(0.0, f64::from(MAX_WINDOW_GAP), 1.0).page(8.0),
                "px",
            ),
            window_outer_gap: SliderFieldState::new(
                f64::from(t.space.outer_gap),
                Range::new(0.0, f64::from(MAX_WINDOW_GAP), 1.0).page(8.0),
                "px",
            ),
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
            input_config,
            displays,
            network,
            bluetooth,
            audio,
            power_lock,
            autostart_entries,
            sync_enabled: sync_status.enabled,
            sync_auto: sync_status.auto_sync_on_change,
            sync_global_tone: sync_status.global_tone,
            sync_targets,
            selected_sync_target,
            sync_preview: None,
            sync_preview_modal_open: false,
            sync_feedback: None,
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
            selected_display_connector,
            display_draft_outputs,
            display_revert_pending: None,
            display_canvas_state: MonitorCanvasState::default(),
            bar_widget_drag: BarWidgetDragState::default(),
            selected_xkb_layout_add: None,
            wifi_passphrase_target_ssid: None,
            wifi_passphrase_draft: String::new(),
            bluetooth_remove_confirm_addr: None,
            startup_add_open: false,
            startup_draft_name: String::new(),
            startup_draft_exec: String::new(),
            startup_draft_comment: String::new(),
            startup_draft_terminal: false,
            font_picker_sans: FontPickerState::new(FontSlot::Sans),
            font_picker_mono: FontPickerState::new(FontSlot::Mono),
            rail_bar: settings_bar(),
            page_bar: settings_bar(),
            theme_bar: settings_bar(),
            sync_preview_bar: settings_bar(),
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

    /// Switches active page and dismisses open popovers, inline forms, and keybind recording.
    pub fn navigate_to(&mut self, page: SettingsPage) {
        let page_changed = self.page != page;
        self.page = page;
        self.open_choice = None;
        self.recording_keybind = None;
        self.confirm_reset_all = false;
        self.sync_preview_modal_open = false;
        self.cancel_wifi_passphrase();
        self.cancel_startup_add_form();
        self.bluetooth_remove_confirm_addr = None;
        self.display_canvas_state.dragging_name = None;
        self.display_canvas_state.drag_preview_logical = None;
        self.bar_widget_drag.cancel();
        if page_changed {
            self.bar_widget_drag.clear_geometry();
        }
        self.close_font_pickers();
        self.page_bar.release();
        self.theme_bar.release();
        self.sync_preview_bar.release();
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
        if !active {
            self.bar_widget_drag.cancel();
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
        self.keybinds = self.host.keybinds();
        self.resize_step_px = self.host.resize_step_px();
        self.lockscreen_keybind_policy = self.host.lockscreen_keybind_policy();
        self.extensions = self.host.list_extensions();
        self.luau_configs = self.host.luau_configs();
        self.diagnostics = self.host.diagnostics();
        self.refresh_input();
        self.refresh_displays();
        self.refresh_network();
        self.refresh_bluetooth();
        self.refresh_audio();
        self.refresh_power_lock();
        self.refresh_autostart();
        self.refresh_sync();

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

    /// Selectively reloads state affected by a filesystem watcher [`ConfigChange`].
    pub fn reload_for_change(&mut self, change: ConfigChange) {
        self.refresh_unfocused_editors();
        match change {
            ConfigChange::Input => self.refresh_input(),
            ConfigChange::Monitors => self.refresh_displays(),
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
            || self.window_inner_gap.focused()
            || self.window_outer_gap.focused()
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
            SettingsPage::AppSync => pages::app_sync::matches_search(self, &needle),
            SettingsPage::Bar => pages::bar::matches_search(self, &needle),
            SettingsPage::Launcher => pages::launcher::matches_search(self, &needle),
            SettingsPage::Notifications => pages::notifications::matches_search(self, &needle),
            SettingsPage::Keybinds => pages::keybinds::matches_search(self, &needle),
            SettingsPage::Extensions => pages::extensions::matches_search(self, &needle),
            SettingsPage::Displays => pages::displays::matches_search(self, &needle),
            SettingsPage::Input => pages::input::matches_search(self, &needle),
            SettingsPage::Audio => pages::audio::matches_search(self, &needle),
            SettingsPage::Network => pages::network::matches_search(self, &needle),
            SettingsPage::Bluetooth => pages::bluetooth::matches_search(self, &needle),
            SettingsPage::PowerLock => pages::power_lock::matches_search(self, &needle),
            SettingsPage::Startup => pages::startup::matches_search(self, &needle),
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
        self.bar_widget_drag.cancel();
        self.close_font_pickers();
        self.should_close = true;
        tx.quit();
    }

    /// Commits numeric inputs when they lose focus, ticks any active display-revert countdown,
    /// drains async font discovery, and pushes pending font-family updates.
    pub fn poll(&mut self, tx: &mut Tx) -> bool {
        let mut changed = font_picker::drain_loaded(self, tx);

        if self.tick_display_revert_countdown(Instant::now()) {
            changed = true;
        }

        if self.recording_keybind.is_some() && self.has_focused_text_input() {
            self.recording_keybind = None;
            changed = true;
        }

        if self.pending_font_sync {
            self.pending_font_sync = false;
            self.sync_font_families(tx);
            changed = true;
        }

        if let Some(moved) = self.window_inner_gap.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.window_inner_gap.set_from_field(v);
                pages::appearance::apply_window_inner_gap(self, v, tx);
            }
        }
        if let Some(moved) = self.window_outer_gap.field.poll_blur() {
            changed = true;
            if let Some(v) = moved {
                self.window_outer_gap.set_from_field(v);
                pages::appearance::apply_window_outer_gap(self, v, tx);
            }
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
    /// confirmations / inline forms, or closes the Settings window; when keybind recording is
    /// active, captures the next non-modifier key chord cleanly).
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
            if self.bar_widget_drag.cancel() {
                return true;
            }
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
            if self.sync_preview_modal_open {
                self.close_sync_preview();
                return true;
            }
            if self.confirm_reset_all {
                self.confirm_reset_all = false;
                return true;
            }
            if self.wifi_passphrase_target_ssid.is_some() {
                self.cancel_wifi_passphrase();
                return true;
            }
            if self.bluetooth_remove_confirm_addr.is_some() {
                self.cancel_bluetooth_remove();
                return true;
            }
            if self.startup_add_open {
                self.cancel_startup_add_form();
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

    /// Updates `[space]` overrides atomically.
    pub fn patch_space(&mut self, space: SpaceOverride) {
        self.patch_theme(ThemeOverride {
            space: Some(space),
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

    /// Updates top-level `workspace_count` (`1..=10`) in `shell.toml` and clears any legacy
    /// extension-local `kylver.workspaces.min_slots` override so the unified workspace count
    /// applies live across the compositor, overview, built-in status bar, and `kylver.workspaces`.
    pub fn set_workspace_count(&mut self, count: u32) {
        let clamped = kylver_services::clamp_workspace_count(count);
        self.update_shell_config(|cfg| {
            cfg.workspace_count = clamped;
            let _ = cfg.extensions.set_extension_setting(
                "kylver.workspaces",
                "min_slots",
                serde_json::Value::Null,
            );
        });
    }

    /// Shows or hides the status bar via compositor IPC.
    pub fn set_bar_visible(&mut self, visible: bool) {
        self.record_host_result(self.host.set_bar_visible(visible), None);
        self.refresh_from_host();
    }

    /// Updates `[bar] display_mode` (`"all"`, `"primary"`, or `"output"`).
    ///
    /// When switching to [`BarDisplayMode::Output`] without a configured target connector, seeds
    /// `display_output` with the current primary connected display (if any).
    pub fn set_bar_display_mode(&mut self, mode: BarDisplayMode) {
        let fallback_connector = primary_output_summary(&self.displays.outputs)
            .or_else(|| self.displays.outputs.first())
            .map(|out| out.name.clone());
        self.update_shell_config(|cfg| {
            cfg.bar.display_mode = mode;
            if mode == BarDisplayMode::Output
                && cfg
                    .bar
                    .display_output
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                cfg.bar.display_output = fallback_connector;
            }
        });
    }

    /// Updates `[bar] display_output` and activates [`BarDisplayMode::Output`].
    pub fn set_bar_display_output(&mut self, connector: impl Into<String>) {
        let cleaned = connector.into().trim().to_owned();
        self.update_shell_config(|cfg| {
            cfg.bar.display_mode = BarDisplayMode::Output;
            cfg.bar.display_output = (!cleaned.is_empty()).then_some(cleaned);
        });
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
        self.bar_widget_drag.cancel();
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

    /// Moves `widget_id` to `target_zone` at insertion slot `target_slot` (clamped to bounds),
    /// persisting the updated `[bar.layout]` to `shell.toml` and triggering a live bar reload.
    ///
    /// Returns `true` when the widget's zone or order changed, or `false` on a no-op / missing ID.
    pub fn move_widget_to_zone_at(
        &mut self,
        widget_id: &str,
        target_zone: BarZone,
        target_slot: usize,
    ) -> bool {
        let mut layout = self.effective_bar_layout();
        if !layout.move_to_zone_at(widget_id, target_zone, target_slot) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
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

    /// Updates an active bar widget drag session with the latest window-point `pointer_window`.
    ///
    /// Returns `true` when visual drag state changed (crossing the activation threshold, moving
    /// the ghost overlay, or changing the resolved drop target).
    pub fn update_bar_widget_drag(&mut self, pointer_window: [f32; 2]) -> bool {
        let Some(active) = self.bar_widget_drag.active.as_ref() else {
            return false;
        };
        let dx = pointer_window[0] - active.start_window[0];
        let dy = pointer_window[1] - active.start_window[1];
        let should_drag = active.dragging || dx.hypot(dy) >= BAR_DRAG_ACTIVATE_THRESHOLD_PX;
        let next_target = if should_drag {
            let layout = self.effective_bar_layout();
            let needle = self.search_query.text.trim().to_ascii_lowercase();
            self.bar_widget_drag
                .resolve_drop_target(pointer_window, &layout, &needle)
        } else {
            None
        };

        let Some(active_mut) = self.bar_widget_drag.active.as_mut() else {
            return false;
        };
        let changed = active_mut.dragging != should_drag
            || active_mut.drop_target != next_target
            || (should_drag
                && ((active_mut.pointer_window[0] - pointer_window[0]).abs() > 0.25
                    || (active_mut.pointer_window[1] - pointer_window[1]).abs() > 0.25));
        if changed {
            active_mut.dragging = should_drag;
            active_mut.pointer_window = pointer_window;
            active_mut.drop_target = next_target;
        }
        changed
    }

    /// Completes or cancels the active bar widget drag session on pointer release.
    ///
    /// Persists the reordered layout to `shell.toml` when `!cancelled`, dragging was active, and
    /// `pointer_window` resolves to an effective drop slot. Always clears active drag state.
    pub fn finish_bar_widget_drag(&mut self, pointer_window: [f32; 2], cancelled: bool) -> bool {
        let Some(active) = self.bar_widget_drag.active.take() else {
            return false;
        };
        if cancelled || !active.dragging {
            return false;
        }
        let layout = self.effective_bar_layout();
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        let resolved = if pointer_window[0].is_finite() && pointer_window[1].is_finite() {
            self.bar_widget_drag
                .resolve_drop_target(pointer_window, &layout, &needle)
        } else {
            active.drop_target
        };
        let Some(target) = resolved else {
            return false;
        };
        self.move_widget_to_zone_at(&active.widget_id, target.zone, target.slot)
    }

    /// Cancels any active bar widget drag session without mutating `[bar.layout]`.
    pub fn cancel_bar_widget_drag(&mut self) -> bool {
        self.bar_widget_drag.cancel()
    }

    /// Records a bar zone card's measured layout rect and refreshes the active drag drop target
    /// (returning `true` only if the active visual drop target changed).
    pub fn record_bar_zone_rect(&mut self, zone: BarZone, rect: [f32; 4]) -> bool {
        self.bar_widget_drag.record_zone_rect(zone, rect);
        self.refresh_active_bar_drag_target()
    }

    /// Records a bar widget row's measured layout rect and refreshes the active drag drop target
    /// (returning `true` only if the active visual drop target changed).
    pub fn record_bar_widget_row_rect(
        &mut self,
        zone: BarZone,
        widget_id: &str,
        rect: [f32; 4],
    ) -> bool {
        self.bar_widget_drag.record_row_rect(zone, widget_id, rect);
        self.refresh_active_bar_drag_target()
    }

    fn refresh_active_bar_drag_target(&mut self) -> bool {
        let Some(pointer) = self
            .bar_widget_drag
            .active
            .as_ref()
            .filter(|a| a.dragging)
            .map(|a| a.pointer_window)
        else {
            return false;
        };
        let layout = self.effective_bar_layout();
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        let next_target = self
            .bar_widget_drag
            .resolve_drop_target(pointer, &layout, &needle);
        if let Some(active) = self.bar_widget_drag.active.as_mut()
            && active.drop_target != next_target
        {
            active.drop_target = next_target;
            return true;
        }
        false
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
        self.bar_widget_drag.cancel();
        let label = scope.unwrap_or("all");
        self.record_host_result(
            self.host.reset_defaults(scope),
            Some(format!("Reset {label} settings to defaults")),
        );
        self.clear_cached_editors();
        self.refresh_from_host();
    }

    // ── Hardware & Autostart Domain Refresh Helpers ───────────────────────────

    /// Refreshes [`Self::input_config`] from [`Self::host`].
    pub fn refresh_input(&mut self) {
        self.input_config = self.host.load_input_config();
    }

    /// Refreshes [`Self::displays`] from [`Self::host`], preserving staged draft edits if the user
    /// has unapplied changes in [`Self::display_draft_outputs`].
    pub fn refresh_displays(&mut self) {
        let had_unsaved_draft = self.display_draft_has_changes();
        self.displays = self.host.load_displays();
        if !had_unsaved_draft || self.display_draft_outputs.is_empty() {
            self.display_draft_outputs = self.displays.outputs.clone();
        }
        if self
            .selected_display_connector
            .as_deref()
            .is_none_or(|name| !self.displays.outputs.iter().any(|o| o.name == name))
        {
            self.selected_display_connector = default_selected_display(&self.displays.outputs);
        }
    }

    /// Refreshes [`Self::network`] from [`Self::host`].
    pub fn refresh_network(&mut self) {
        self.network = self.host.load_network();
    }

    /// Refreshes [`Self::bluetooth`] from [`Self::host`].
    pub fn refresh_bluetooth(&mut self) {
        self.bluetooth = self.host.load_bluetooth();
    }

    /// Refreshes [`Self::audio`] from [`Self::host`].
    pub fn refresh_audio(&mut self) {
        self.audio = self.host.load_audio();
    }

    /// Refreshes [`Self::power_lock`] from [`Self::host`] and mirrors `stay_awake` into
    /// [`Self::diagnostics`].
    pub fn refresh_power_lock(&mut self) {
        self.power_lock = self.host.load_power_lock();
        self.diagnostics.stay_awake = self.power_lock.stay_awake;
    }

    /// Refreshes [`Self::autostart_entries`] from [`Self::host`].
    pub fn refresh_autostart(&mut self) {
        self.autostart_entries = self.host.list_autostart();
    }

    // ── External App Sync ─────────────────────────────────────────────────────

    /// Refreshes external app sync configuration, tone, and discovered target descriptors from
    /// [`Self::host`].
    pub fn refresh_sync(&mut self) {
        let status = self.host.sync_status();
        self.sync_enabled = status.enabled;
        self.sync_auto = status.auto_sync_on_change;
        self.sync_global_tone = status.global_tone;
        self.sync_targets = self.host.sync_plugin_descriptors();
        if self
            .selected_sync_target
            .as_deref()
            .is_none_or(|id| !self.sync_targets.iter().any(|t| t.id == id))
        {
            self.selected_sync_target = self.sync_targets.first().map(|t| t.id.clone());
        }
    }

    /// Selects sync target `id` to inspect its mode, tone override, actions, and schema settings.
    pub fn select_sync_target(&mut self, id: &str) {
        self.selected_sync_target = Some(id.to_owned());
    }

    fn record_sync_ok(&mut self, feedback: Option<String>) {
        self.save_error = None;
        self.status_banner = None;
        if let Some(msg) = feedback {
            self.sync_feedback = Some(msg);
        }
    }

    fn record_sync_err(&mut self, err: String) {
        self.save_error = Some(err);
        self.status_banner = None;
        self.sync_feedback = None;
    }

    /// Updates the master external app sync enabled toggle.
    pub fn set_sync_enabled(&mut self, enabled: bool) {
        match self.host.sync_set_enabled(enabled) {
            Ok(()) => self.record_sync_ok(Some(if enabled {
                "External app sync enabled".to_owned()
            } else {
                "External app sync paused".to_owned()
            })),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates whether theme, wallpaper, input, and setting edits auto-sync external apps.
    pub fn set_sync_auto(&mut self, auto_sync: bool) {
        match self.host.sync_set_auto(auto_sync) {
            Ok(()) => self.record_sync_ok(Some(if auto_sync {
                "Auto-sync on theme and setting changes enabled".to_owned()
            } else {
                "Auto-sync disabled — use Sync Now to apply changes manually".to_owned()
            })),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates the global Strata-style [`ThemeTone`] applied to synced app palettes.
    pub fn set_sync_global_tone(&mut self, tone: ThemeTone) {
        match self.host.sync_set_global_tone(tone) {
            Ok(()) => {
                self.record_sync_ok(Some(format!("Global theme tone set to {}", tone.as_str())));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates the activation mode (`auto`, `enabled`, or `disabled`) for sync target `id`.
    pub fn set_sync_target_mode(&mut self, id: &str, mode: SyncTargetMode) {
        match self.host.sync_set_target_mode(id, mode) {
            Ok(()) => {
                self.record_sync_ok(Some(format!("Set `{id}` mode to {}", mode.as_str())));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates or clears (`SyncToneOverride::Inherit`) the tone override for sync target `id`.
    pub fn set_sync_target_tone(&mut self, id: &str, tone: SyncToneOverride) {
        match self.host.sync_set_target_tone(id, tone) {
            Ok(()) => {
                self.record_sync_ok(Some(format!("Set `{id}` tone to {}", tone.as_str())));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Updates a single RuneShell-style setting value for sync target `id`.
    pub fn update_sync_target_setting(&mut self, id: &str, key: &str, value: Value) {
        match self.host.sync_set_target_setting(id, key, value) {
            Ok(()) => self.record_sync_ok(None),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Appends a non-empty string item to a `StringList` setting on sync target `id`.
    pub fn add_sync_target_string_list_item(&mut self, id: &str, key: &str, raw_item: &str) {
        let item = raw_item.trim();
        if item.is_empty() {
            return;
        }
        let mut list = self
            .sync_targets
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.resolved_settings.get(key))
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
        self.update_sync_target_setting(id, key, json_list);
    }

    /// Removes the element at `index` from a `StringList` setting on sync target `id`.
    pub fn remove_sync_target_string_list_item(&mut self, id: &str, key: &str, index: usize) {
        let mut list = self
            .sync_targets
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.resolved_settings.get(key))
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
            self.update_sync_target_setting(id, key, json_list);
        }
    }

    /// Resets all user setting overrides for sync target `id` back to manifest `[defaults]`.
    pub fn reset_sync_target_settings(&mut self, id: &str) {
        match self.host.sync_reset_target_settings(id) {
            Ok(()) => {
                self.clear_cached_editors();
                self.record_sync_ok(Some(format!("Reset settings for `{id}` to defaults")));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Executes external app sync immediately for all active targets (`target = None`) or a single
    /// target (`target = Some(id)`), optionally force-overwriting conflicting files.
    pub fn run_sync_now(&mut self, target: Option<String>, force: bool) {
        match self.host.sync_run(target.as_deref(), force) {
            Ok(report) => {
                let total = report.targets.len();
                let written: usize = report.targets.iter().map(|t| t.files_written).sum();
                let reloads: usize = report.targets.iter().map(|t| t.reloads_fired).sum();
                let conflicts = report
                    .targets
                    .iter()
                    .filter(|t| t.status == SyncTargetState::Conflict)
                    .count();
                let errors = report
                    .targets
                    .iter()
                    .filter(|t| t.status == SyncTargetState::Error)
                    .count();
                let summary = if errors > 0 {
                    format!(
                        "Sync completed with {errors} error(s) across {total} target(s) ({written} file(s) written)"
                    )
                } else if conflicts > 0 {
                    format!(
                        "Sync paused on {conflicts} conflict(s) — review Preview Diff or use Force Overwrite"
                    )
                } else if total == 0 {
                    "No active sync targets to update".to_owned()
                } else if force {
                    format!(
                        "Force-synced {total} target(s) ({written} file(s) written, {reloads} reload(s))"
                    )
                } else {
                    format!(
                        "Synced {total} target(s) ({written} file(s) written, {reloads} reload(s))"
                    )
                };
                self.record_sync_ok(Some(summary));
            }
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Evaluates dry-run unified diffs, planned GSettings mutations, and reload hooks without
    /// modifying disk, opening the diff preview panel.
    pub fn preview_sync_target(&mut self, target: Option<String>) {
        match self.host.sync_preview(target.as_deref()) {
            Ok(report) => {
                self.record_sync_ok(None);
                self.sync_preview = Some(report);
                self.sync_preview_modal_open = true;
                self.sync_preview_bar.release();
            }
            Err(err) => self.record_sync_err(err),
        }
    }

    /// Closes the dry-run diff preview panel.
    pub fn close_sync_preview(&mut self) {
        self.sync_preview_modal_open = false;
        self.sync_preview_bar.release();
    }

    /// Cleanly reverts all Kylver-managed files and blocks for sync target `id`.
    pub fn revert_sync_target(&mut self, id: &str) {
        match self.host.sync_revert(id) {
            Ok(outcome) => self.record_sync_ok(Some(format!(
                "Reverted `{}` ({} file(s) restored or removed)",
                outcome.target_id, outcome.files_written
            ))),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Opens sync target `id`'s `sync.luau` reducer in the native text editor, safely copying a
    /// bundled plugin directory into `~/.config/kylver/sync/<id>/` on first edit.
    pub fn customize_sync_reducer(&mut self, id: &str) {
        if !is_safe_sync_target_id(id) {
            self.record_sync_err(format!("Invalid sync target ID `{id}`"));
            return;
        }
        let Some(desc) = self.sync_targets.iter().find(|t| t.id == id).cloned() else {
            self.record_sync_err(format!("Unknown sync target `{id}`"));
            return;
        };
        if !is_safe_sync_target_id(&desc.id) {
            self.record_sync_err(format!("Invalid sync target ID `{}`", desc.id));
            return;
        }

        let entry_file = desc
            .entry_path
            .strip_prefix(&desc.plugin_dir)
            .ok()
            .and_then(|rel| rel.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("sync.luau")
            .to_owned();

        let target = if desc.source == ManifestSource::Bundled {
            EditorTarget::BundledPlugin {
                bundled_dir: desc.plugin_dir,
                user_dir: self.diagnostics.sync_dir.join(&desc.id),
                entry_file,
            }
        } else {
            EditorTarget::File(desc.entry_path)
        };

        match self.host.open_in_editor(&target) {
            Ok(msg) => {
                self.record_sync_ok(Some(msg));
                let _ = self.host.sync_reload_plugins();
                self.refresh_sync();
            }
            Err(err) => self.record_sync_err(err),
        }
    }

    /// Re-discovers sync plugins from disk and refreshes the App Sync page state.
    pub fn reload_sync_plugins(&mut self) {
        match self.host.sync_reload_plugins() {
            Ok(()) => self.record_sync_ok(Some("Reloaded external sync plugins".to_owned())),
            Err(err) => self.record_sync_err(err),
        }
        self.refresh_sync();
    }

    /// Dismisses any visible App Sync status feedback banner.
    pub fn dismiss_sync_feedback(&mut self) {
        self.sync_feedback = None;
    }

    /// Refreshes only the live hardware snapshot backing the currently active [`Self::page`],
    /// returning `true` when the cached snapshot actually changed (for adaptive polling).
    pub fn refresh_active_hardware_page(&mut self) -> bool {
        match self.page {
            SettingsPage::Audio => {
                let next = self.host.load_audio();
                if next != self.audio {
                    self.audio = next;
                    true
                } else {
                    false
                }
            }
            SettingsPage::Bluetooth => {
                let next = self.host.load_bluetooth();
                if next != self.bluetooth {
                    self.bluetooth = next;
                    true
                } else {
                    false
                }
            }
            SettingsPage::Network => {
                let next = self.host.load_network();
                if next != self.network {
                    self.network = next;
                    true
                } else {
                    false
                }
            }
            SettingsPage::PowerLock => {
                let next = self.host.load_power_lock();
                if next != self.power_lock {
                    self.diagnostics.stay_awake = next.stay_awake;
                    self.power_lock = next;
                    true
                } else {
                    false
                }
            }
            SettingsPage::Displays => {
                let next = self.host.load_displays();
                if next != self.displays {
                    let had_unsaved_draft = self.display_draft_has_changes();
                    self.displays = next;
                    if !had_unsaved_draft || self.display_draft_outputs.is_empty() {
                        self.display_draft_outputs = self.displays.outputs.clone();
                    }
                    if self
                        .selected_display_connector
                        .as_deref()
                        .is_none_or(|name| !self.displays.outputs.iter().any(|o| o.name == name))
                    {
                        self.selected_display_connector =
                            default_selected_display(&self.displays.outputs);
                    }
                    true
                } else {
                    false
                }
            }
            SettingsPage::Appearance
            | SettingsPage::AppSync
            | SettingsPage::Bar
            | SettingsPage::Launcher
            | SettingsPage::Notifications
            | SettingsPage::Keybinds
            | SettingsPage::Extensions
            | SettingsPage::Input
            | SettingsPage::Startup
            | SettingsPage::System
            | SettingsPage::About => false,
        }
    }

    // ── Input Page Mutations ──────────────────────────────────────────────────

    /// Persists an updated [`InputConfig`] to `input.toml`, notifies the compositor, and refreshes
    /// [`Self::input_config`].
    pub fn save_input_config(&mut self, config: InputConfig) {
        let normalized = config.normalized();
        self.record_host_result(self.host.save_input_config(&normalized), None);
        self.refresh_input();
    }

    /// Clones the cached [`InputConfig`], applies `mutate`, and persists it via
    /// [`Self::save_input_config`].
    pub fn update_input_config(&mut self, mutate: impl FnOnce(&mut InputConfig)) {
        let mut next = self.input_config.config.clone();
        mutate(&mut next);
        self.save_input_config(next);
    }

    /// Resets `input.toml` back to [`InputConfig::default`] and refreshes [`Self::input_config`].
    pub fn reset_input_defaults(&mut self) {
        self.record_host_result(
            self.host.save_input_config(&InputConfig::default()),
            Some("Reset input settings to defaults".to_owned()),
        );
        self.refresh_input();
    }

    /// Opens `~/.config/kylver/input.toml` in the resolved text editor.
    pub fn open_input_config_in_editor(&mut self) {
        let path = self.diagnostics.config_dir.join("input.toml");
        self.open_in_editor(&EditorTarget::File(path));
    }

    // ── Displays & Color Page Mutations ───────────────────────────────────────

    /// Selects display `connector` for editing on the Displays & Color page.
    pub fn select_display(&mut self, connector: &str) {
        if self
            .display_draft_outputs
            .iter()
            .any(|o| o.name == connector)
            || self.displays.outputs.iter().any(|o| o.name == connector)
        {
            self.selected_display_connector = Some(connector.to_owned());
        }
    }

    /// Returns the currently selected display from [`Self::display_draft_outputs`].
    #[must_use]
    pub fn selected_display_draft(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.display_draft_outputs
            .iter()
            .find(|o| o.name == target)
            .or_else(|| self.display_draft_outputs.first())
    }

    /// Returns the currently selected display from the live [`Self::displays`] snapshot.
    #[must_use]
    pub fn selected_display_live(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.displays
            .outputs
            .iter()
            .find(|o| o.name == target)
            .or_else(|| self.displays.outputs.first())
    }

    /// Returns `true` when editable fields of [`Self::display_draft_outputs`] differ from live
    /// [`Self::displays`]` outputs` (ignoring runtime-only `vrr_active` telemetry).
    #[must_use]
    pub fn display_draft_has_changes(&self) -> bool {
        if self.display_draft_outputs.len() != self.displays.outputs.len() {
            return true;
        }
        self.display_draft_outputs
            .iter()
            .zip(&self.displays.outputs)
            .any(|(draft, live)| {
                let mut d = draft.clone();
                let mut l = live.clone();
                d.vrr_active = false;
                l.vrr_active = false;
                d != l
            })
    }

    /// Discards unapplied display draft edits, resetting [`Self::display_draft_outputs`] back to
    /// the live outputs snapshot.
    pub fn reset_display_draft(&mut self) {
        self.display_draft_outputs = self.displays.outputs.clone();
    }

    /// Mutates the staged [`OutputSummary`] draft for `connector` in place.
    pub fn update_display_draft(
        &mut self,
        connector: &str,
        mutate: impl FnOnce(&mut OutputSummary),
    ) {
        if let Some(output) = self
            .display_draft_outputs
            .iter_mut()
            .find(|o| o.name == connector)
        {
            mutate(output);
        }
    }

    /// Applies [`Self::display_draft_outputs`] via [`Self::host`] and arms a 15-second
    /// [`DisplayRevertPending`] safety countdown so unconfirmed display changes auto-revert.
    ///
    /// If a revert countdown is already active, preserves the original confirmed baseline layout
    /// so subsequent unconfirmed edits still revert to the last known-good configuration.
    pub fn apply_display_draft(&mut self) {
        let previous = self.display_revert_pending.as_ref().map_or_else(
            || self.displays.outputs.clone(),
            |pending| pending.previous_outputs.clone(),
        );
        match self.host.save_display_layout(&self.display_draft_outputs) {
            Ok(()) => {
                self.save_error = None;
                self.status_banner = None;
                self.display_revert_pending = Some(DisplayRevertPending {
                    previous_outputs: previous,
                    remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
                    last_tick: Instant::now(),
                });
                self.displays = self.host.load_displays();
                self.display_draft_outputs = self.displays.outputs.clone();
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings display layout apply failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Confirms the applied display layout and cancels any active revert countdown.
    pub fn keep_display_changes(&mut self) {
        self.display_revert_pending = None;
        self.save_error = None;
        self.status_banner = Some("Display changes kept".to_owned());
    }

    /// Reverts the active display layout back to the snapshot captured before
    /// [`Self::apply_display_draft`].
    pub fn revert_display_changes(&mut self) {
        let Some(pending) = self.display_revert_pending.take() else {
            return;
        };
        self.record_host_result(
            self.host.save_display_layout(&pending.previous_outputs),
            Some("Reverted display settings to previous configuration".to_owned()),
        );
        self.displays = self.host.load_displays();
        self.display_draft_outputs = self.displays.outputs.clone();
    }

    /// Advances any active [`Self::display_revert_pending`] countdown using `now`, automatically
    /// reverting unconfirmed display changes when remaining seconds reach `0`.
    ///
    /// Advances `last_tick` by whole seconds (`Duration::from_secs(elapsed_secs)`) so sub-second
    /// polling remainders never drift the 15-second countdown.
    ///
    /// Returns `true` when countdown state changed and the UI should redraw.
    pub fn tick_display_revert_countdown(&mut self, now: Instant) -> bool {
        let Some(pending) = self.display_revert_pending.as_mut() else {
            return false;
        };
        let elapsed_secs = now.saturating_duration_since(pending.last_tick).as_secs();
        if elapsed_secs == 0 {
            return false;
        }
        let step = elapsed_secs.min(u64::from(u8::MAX)) as u8;
        pending.last_tick += Duration::from_secs(elapsed_secs);
        pending.remaining_secs = pending.remaining_secs.saturating_sub(step);
        if pending.remaining_secs == 0 {
            self.revert_display_changes();
        }
        true
    }

    /// Sets internal panel sysfs backlight brightness (`1..=100%`).
    pub fn set_display_backlight(&mut self, percent: u32) {
        match self.host.set_backlight_percent(percent.clamp(1, 100)) {
            Ok(status) => {
                self.displays.backlight = status;
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings backlight update failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Sets external monitor DDC/CI brightness (`0..=100%`) for `connector`.
    pub fn set_display_ddc_brightness(&mut self, connector: &str, percent: u32) {
        match self.host.set_ddc_brightness(connector, percent.min(100)) {
            Ok(updated) => {
                self.displays
                    .ddc_brightness
                    .insert(connector.to_owned(), updated);
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(error = %err, connector, "kylver-settings DDC brightness update failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Applies and persists updated [`NightLightSettings`] via [`Self::host`].
    pub fn set_night_light(&mut self, settings: NightLightSettings) {
        match self.host.set_night_light(&settings) {
            Ok(updated) => {
                self.displays.night_light = updated;
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings Night Light update failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    // ── Network & VPN Page Mutations ──────────────────────────────────────────

    /// Expands the inline Wi-Fi passphrase prompt for `ssid`, clearing any previously staged
    /// plaintext passphrase first.
    pub fn open_wifi_passphrase(&mut self, ssid: &str) {
        self.cancel_wifi_passphrase();
        self.wifi_passphrase_target_ssid = Some(ssid.to_owned());
        self.draft_edits.remove(&format!("wifi-passphrase-{ssid}"));
    }

    /// Dismisses the inline Wi-Fi passphrase prompt and clears all staged passphrase text from
    /// memory.
    pub fn cancel_wifi_passphrase(&mut self) {
        self.wifi_passphrase_target_ssid = None;
        self.wifi_passphrase_draft.clear();
        self.draft_edits
            .retain(|key, _| !key.starts_with("wifi-passphrase-"));
    }

    /// Enables or disables the Wi-Fi radio and refreshes [`Self::network`].
    pub fn network_set_wifi(&mut self, enabled: bool) {
        self.record_host_result(self.host.network_set_wifi(enabled), None);
        self.refresh_network();
    }

    /// Requests a fresh Wi-Fi access point scan and refreshes [`Self::network`].
    pub fn network_scan(&mut self) {
        self.record_host_result(
            self.host.network_scan(),
            Some("Scanning for Wi-Fi networks\u{2026}".to_owned()),
        );
        self.refresh_network();
    }

    /// Connects to Wi-Fi network `ssid` with an optional `passphrase`, clearing the passphrase
    /// prompt on success and refreshing [`Self::network`].
    pub fn network_connect(&mut self, ssid: &str, passphrase: Option<&str>) {
        self.record_host_result(self.host.network_connect(ssid, passphrase), None);
        if self.save_error.is_none() {
            self.cancel_wifi_passphrase();
        }
        self.refresh_network();
    }

    /// Disconnects `iface` (or the active primary network interface when `None`).
    pub fn network_disconnect(&mut self, iface: Option<&str>) {
        self.record_host_result(self.host.network_disconnect(iface), None);
        self.refresh_network();
    }

    /// Forgets the saved Wi-Fi connection profile matching `ssid`.
    pub fn network_forget(&mut self, ssid: &str) {
        self.record_host_result(
            self.host.network_forget(ssid),
            Some(format!("Forgot saved network `{ssid}`")),
        );
        self.refresh_network();
    }

    /// Updates `connection.autoconnect` for saved NetworkManager profile `uuid`.
    pub fn network_set_autoconnect(&mut self, uuid: &str, autoconnect: bool) {
        self.record_host_result(self.host.network_set_autoconnect(uuid, autoconnect), None);
        self.refresh_network();
    }

    /// Connects (`active == true`) or disconnects (`active == false`) VPN profile `uuid`.
    pub fn network_vpn_toggle(&mut self, uuid: &str, active: bool) {
        self.record_host_result(self.host.network_vpn_toggle(uuid, active), None);
        self.refresh_network();
    }

    // ── Bluetooth Page Mutations ──────────────────────────────────────────────

    /// Arms two-step removal confirmation for paired Bluetooth device `addr`.
    pub fn arm_bluetooth_remove(&mut self, addr: &str) {
        self.bluetooth_remove_confirm_addr = Some(addr.to_owned());
    }

    /// Disarms any pending Bluetooth device removal confirmation.
    pub fn cancel_bluetooth_remove(&mut self) {
        self.bluetooth_remove_confirm_addr = None;
    }

    /// Powers the default Bluetooth adapter on or off and refreshes [`Self::bluetooth`].
    pub fn bluetooth_set_powered(&mut self, powered: bool) {
        self.record_host_result(self.host.bluetooth_set_powered(powered), None);
        self.refresh_bluetooth();
    }

    /// Sets whether the default Bluetooth adapter is discoverable by nearby peers.
    pub fn bluetooth_set_discoverable(&mut self, discoverable: bool) {
        self.record_host_result(self.host.bluetooth_set_discoverable(discoverable), None);
        self.refresh_bluetooth();
    }

    /// Starts or stops active Bluetooth device discovery scanning.
    pub fn bluetooth_set_discovery(&mut self, discovering: bool) {
        self.record_host_result(self.host.bluetooth_set_discovery(discovering), None);
        self.refresh_bluetooth();
    }

    /// Connects to paired Bluetooth device `address`.
    pub fn bluetooth_connect(&mut self, address: &str) {
        self.record_host_result(self.host.bluetooth_connect(address), None);
        self.refresh_bluetooth();
    }

    /// Disconnects Bluetooth device `address`.
    pub fn bluetooth_disconnect(&mut self, address: &str) {
        self.record_host_result(self.host.bluetooth_disconnect(address), None);
        self.refresh_bluetooth();
    }

    /// Initiates pairing with nearby Bluetooth device `address`.
    pub fn bluetooth_pair(&mut self, address: &str) {
        self.record_host_result(self.host.bluetooth_pair(address), None);
        self.refresh_bluetooth();
    }

    /// Marks Bluetooth device `address` as trusted or untrusted.
    pub fn bluetooth_set_trusted(&mut self, address: &str, trusted: bool) {
        self.record_host_result(self.host.bluetooth_set_trusted(address, trusted), None);
        self.refresh_bluetooth();
    }

    /// Removes (forgets) Bluetooth device `address` and clears removal confirmation.
    pub fn bluetooth_remove(&mut self, address: &str) {
        self.bluetooth_remove_confirm_addr = None;
        self.record_host_result(
            self.host.bluetooth_remove(address),
            Some(format!("Removed Bluetooth device `{address}`")),
        );
        self.refresh_bluetooth();
    }

    // ── Audio Page Mutations ──────────────────────────────────────────────────

    /// Switches the default audio output sink to PipeWire node `id`.
    pub fn audio_set_default_sink(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_sink(id), None);
        self.refresh_audio();
    }

    /// Switches the default audio input source to PipeWire node `id`.
    pub fn audio_set_default_source(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_source(id), None);
        self.refresh_audio();
    }

    /// Sets linear volume (`0.0..=1.5`) for audio sink or source `id`.
    pub fn audio_set_volume(&mut self, id: u32, volume: f64) {
        self.record_host_result(self.host.audio_set_volume(id, volume), None);
        self.refresh_audio();
    }

    /// Sets mute state for audio sink or source `id`.
    pub fn audio_set_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_muted(id, muted), None);
        self.refresh_audio();
    }

    /// Sets linear volume (`0.0..=1.5`) for application audio stream `id`.
    pub fn audio_set_stream_volume(&mut self, id: u32, volume: f64) {
        self.record_host_result(self.host.audio_set_stream_volume(id, volume), None);
        self.refresh_audio();
    }

    /// Sets mute state for application audio stream `id`.
    pub fn audio_set_stream_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_stream_muted(id, muted), None);
        self.refresh_audio();
    }

    /// Plays a brief test chime on the default audio output sink.
    pub fn audio_test_sound(&mut self) {
        self.record_host_result(
            self.host.audio_test_sound(),
            Some("Played test sound on default output".to_owned()),
        );
    }

    // ── Power & Lock Page Mutations ───────────────────────────────────────────

    /// Switches the active `power-profiles-daemon` profile (`"power-saver"`, `"balanced"`,
    /// `"performance"`).
    pub fn power_set_profile(&mut self, profile: &str) {
        self.record_host_result(self.host.power_set_profile(profile), None);
        self.refresh_power_lock();
    }

    /// Enables or disables the sysfs battery charge-threshold limit (`pct` clamped to `50..=95`).
    pub fn power_set_charge_limit(&mut self, enabled: bool, pct: u8) {
        self.record_host_result(self.host.power_set_charge_limit(enabled, pct), None);
        self.refresh_power_lock();
    }

    /// Enables or disables persistent stay-awake idle inhibition and refreshes
    /// [`Self::power_lock`].
    pub fn power_set_stay_awake(&mut self, enabled: bool) {
        self.record_host_result(self.host.power_set_stay_awake(enabled), None);
        self.refresh_power_lock();
    }

    // ── Startup Apps & Launcher Command History Mutations ─────────────────────

    /// Expands the inline `"+ Add Startup App"` creation form with clean draft fields.
    pub fn open_startup_add_form(&mut self) {
        self.startup_add_open = true;
        self.startup_draft_name.clear();
        self.startup_draft_exec.clear();
        self.startup_draft_comment.clear();
        self.startup_draft_terminal = false;
        self.draft_edits.remove("startup-name");
        self.draft_edits.remove("startup-exec");
        self.draft_edits.remove("startup-comment");
    }

    /// Closes the inline `"+ Add Startup App"` creation form and clears draft inputs.
    pub fn cancel_startup_add_form(&mut self) {
        self.startup_add_open = false;
        self.startup_draft_name.clear();
        self.startup_draft_exec.clear();
        self.startup_draft_comment.clear();
        self.startup_draft_terminal = false;
        self.draft_edits.remove("startup-name");
        self.draft_edits.remove("startup-exec");
        self.draft_edits.remove("startup-comment");
    }

    /// Enables or disables XDG autostart application `id`.
    pub fn set_autostart_enabled(&mut self, id: &str, enabled: bool) {
        let res = self.host.set_autostart_enabled(id, enabled).map(|_| ());
        self.record_host_result(res, None);
        self.refresh_autostart();
    }

    /// Creates a new user-owned XDG autostart application from `spec`, closing the creation form
    /// and refreshing [`Self::autostart_entries`] on success. Returns `true` when created.
    pub fn create_autostart(&mut self, spec: &NewAutostartSpec) -> bool {
        match self.host.create_autostart(spec) {
            Ok(entry) => {
                self.save_error = None;
                self.status_banner = Some(format!("Added startup app `{}`", entry.name));
                self.cancel_startup_add_form();
                self.refresh_autostart();
                true
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings create_autostart failed");
                self.save_error = Some(err);
                self.status_banner = None;
                false
            }
        }
    }

    /// Deletes a user-owned XDG autostart application by `id`.
    pub fn remove_autostart(&mut self, id: &str) {
        self.record_host_result(
            self.host.remove_autostart(id),
            Some("Removed startup application".to_owned()),
        );
        self.refresh_autostart();
    }

    /// Clears persisted `>` launcher command runner history.
    pub fn clear_command_history(&mut self) {
        self.record_host_result(
            self.host.clear_command_history(),
            Some("Cleared launcher command history".to_owned()),
        );
    }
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

/// Validates that a sync target plugin `id` is a single normal path segment safe to join onto
/// `~/.config/kylver/sync/` (rejecting empty strings, `.`, `..`, path separators, NUL bytes, or
/// any `..` substring).
#[must_use]
pub fn is_safe_sync_target_id(id: &str) -> bool {
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(id).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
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

    #[test]
    fn settings_page_parse_covers_all_fifteen_pages_and_aliases() {
        use crate::state::{NAV_ENTRIES, NAV_GROUPS, NavSection};

        let cases: &[(&str, SettingsPage)] = &[
            ("appearance", SettingsPage::Appearance),
            ("THEME", SettingsPage::Appearance),
            ("style", SettingsPage::Appearance),
            ("themes", SettingsPage::Appearance),
            ("app-sync", SettingsPage::AppSync),
            ("appsync", SettingsPage::AppSync),
            ("sync", SettingsPage::AppSync),
            ("theme-sync", SettingsPage::AppSync),
            ("tone", SettingsPage::AppSync),
            ("bar", SettingsPage::Bar),
            ("panel", SettingsPage::Bar),
            ("zones", SettingsPage::Bar),
            ("launcher", SettingsPage::Launcher),
            ("startmenu", SettingsPage::Launcher),
            ("menu", SettingsPage::Launcher),
            ("pins", SettingsPage::Launcher),
            ("notifications", SettingsPage::Notifications),
            ("notif", SettingsPage::Notifications),
            ("toasts", SettingsPage::Notifications),
            ("dnd", SettingsPage::Notifications),
            ("keybinds", SettingsPage::Keybinds),
            ("shortcuts", SettingsPage::Keybinds),
            ("hotkeys", SettingsPage::Keybinds),
            ("extensions", SettingsPage::Extensions),
            ("widgets", SettingsPage::Extensions),
            ("luau", SettingsPage::Extensions),
            ("displays", SettingsPage::Displays),
            ("display", SettingsPage::Displays),
            ("monitors", SettingsPage::Displays),
            ("monitor", SettingsPage::Displays),
            ("night-light", SettingsPage::Displays),
            ("input", SettingsPage::Input),
            ("keyboard", SettingsPage::Input),
            ("mouse", SettingsPage::Input),
            ("touchpad", SettingsPage::Input),
            ("cursor", SettingsPage::Input),
            ("audio", SettingsPage::Audio),
            ("sound", SettingsPage::Audio),
            ("volume", SettingsPage::Audio),
            ("mic", SettingsPage::Audio),
            ("pipewire", SettingsPage::Audio),
            ("network", SettingsPage::Network),
            ("wifi", SettingsPage::Network),
            ("ethernet", SettingsPage::Network),
            ("vpn", SettingsPage::Network),
            ("bluetooth", SettingsPage::Bluetooth),
            ("bt", SettingsPage::Bluetooth),
            ("power-lock", SettingsPage::PowerLock),
            ("power", SettingsPage::PowerLock),
            ("battery", SettingsPage::PowerLock),
            ("idle", SettingsPage::PowerLock),
            ("lock", SettingsPage::PowerLock),
            ("lockscreen", SettingsPage::PowerLock),
            ("startup", SettingsPage::Startup),
            ("autostart", SettingsPage::Startup),
            ("system", SettingsPage::System),
            ("integrations", SettingsPage::System),
            ("editor", SettingsPage::System),
            ("ipc", SettingsPage::System),
            ("about", SettingsPage::About),
            ("diagnostics", SettingsPage::About),
            ("info", SettingsPage::About),
        ];

        for &(slug, expected) in cases {
            assert_eq!(
                SettingsPage::parse(slug),
                Some(expected),
                "slug `{slug}` must parse to {expected:?}"
            );
            assert_eq!(
                SettingsPage::parse(&format!("  {slug}  ")),
                Some(expected),
                "padded slug `{slug}` must parse cleanly"
            );
        }

        // Every canonical key round-trips cleanly.
        for page in SettingsPage::ALL {
            assert_eq!(SettingsPage::parse(page.key()), Some(page));
        }
        assert_eq!(SettingsPage::parse("nonexistent-page"), None);

        // NAV_GROUPS, NAV_ENTRIES, and SettingsPage::ALL stay 1:1 synchronized across all 16 pages.
        assert_eq!(SettingsPage::ALL.len(), 16);
        assert_eq!(NAV_ENTRIES.len(), 16);
        assert_eq!(NAV_GROUPS.len(), 4);
        assert_eq!(NAV_GROUPS[0].section, NavSection::Personalization);
        assert_eq!(NAV_GROUPS[1].section, NavSection::Workspace);
        assert_eq!(NAV_GROUPS[2].section, NavSection::Devices);
        assert_eq!(NAV_GROUPS[3].section, NavSection::System);

        let grouped_pages: Vec<SettingsPage> = NAV_GROUPS
            .iter()
            .flat_map(|g| g.entries.iter().map(|e| e.page))
            .collect();
        assert_eq!(grouped_pages, SettingsPage::ALL.to_vec());
        let flat_pages: Vec<SettingsPage> = NAV_ENTRIES.iter().map(|e| e.page).collect();
        assert_eq!(flat_pages, SettingsPage::ALL.to_vec());
    }

    #[test]
    fn display_revert_countdown_auto_reverts_at_zero_and_supports_keep() {
        use std::time::{Duration, Instant};

        use crate::state::DISPLAY_REVERT_TIMEOUT_SECS;

        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::Displays);

        let connector = state
            .selected_display_connector
            .clone()
            .expect("fixture must have at least one display");
        let original_scale = state
            .displays
            .outputs
            .iter()
            .find(|o| o.name == connector)
            .expect("original display")
            .scale_120;
        let new_scale = if original_scale == 180 { 150 } else { 180 };

        state.update_display_draft(&connector, |out| out.scale_120 = new_scale);
        assert!(state.display_draft_has_changes());
        state.apply_display_draft();

        assert!(state.display_revert_pending.is_some());
        assert_eq!(
            state
                .display_revert_pending
                .as_ref()
                .expect("pending")
                .remaining_secs,
            DISPLAY_REVERT_TIMEOUT_SECS
        );
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("applied display")
                .scale_120,
            new_scale
        );

        // Advance 5 seconds -> 10 seconds remaining, not yet reverted.
        let t0 = state
            .display_revert_pending
            .as_ref()
            .expect("pending")
            .last_tick;
        assert!(state.tick_display_revert_countdown(t0 + Duration::from_secs(5)));
        assert_eq!(
            state
                .display_revert_pending
                .as_ref()
                .expect("pending")
                .remaining_secs,
            10
        );

        // Advance remaining 10 seconds -> reaches 0s and auto-reverts back to original_scale.
        assert!(state.tick_display_revert_countdown(t0 + Duration::from_secs(15)));
        assert!(state.display_revert_pending.is_none());
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("reverted display")
                .scale_120,
            original_scale
        );

        // Apply again and explicitly keep changes -> clears pending without reverting.
        state.update_display_draft(&connector, |out| out.scale_120 = new_scale);
        state.apply_display_draft();
        assert!(state.display_revert_pending.is_some());
        state.keep_display_changes();
        assert!(state.display_revert_pending.is_none());
        assert!(!state.tick_display_revert_countdown(Instant::now() + Duration::from_secs(30)));
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("kept display")
                .scale_120,
            new_scale
        );
    }

    #[test]
    fn reload_for_change_handles_input_monitors_and_autostart() {
        use crate::watcher::ConfigChange;

        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Input);

        // Mutate host directly and verify selective reload updates cached snapshots.
        let mut cfg = host.load_input_config().config;
        cfg.keyboard.layout = "us,de".to_owned();
        host.save_input_config(&cfg).expect("save input");
        state.reload_for_change(ConfigChange::Input);
        assert_eq!(state.input_config.config.keyboard.layout, "us,de");

        let mut nl = host.load_displays().night_light;
        nl.enabled = true;
        nl.mode = "manual".to_owned();
        nl.target_night_kelvin = 3600;
        let _ = host.set_night_light(&nl).expect("set night light");
        state.reload_for_change(ConfigChange::Monitors);
        assert!(state.displays.night_light.enabled);
        assert_eq!(state.displays.night_light.target_night_kelvin, 3600);

        let created = host
            .create_autostart(&kylver_services::NewAutostartSpec {
                name: "Test Watcher App".to_owned(),
                exec: "/usr/bin/true".to_owned(),
                comment: "Test".to_owned(),
                icon: String::new(),
                terminal: false,
            })
            .expect("create autostart");
        state.reload_for_change(ConfigChange::Autostart);
        assert!(
            state
                .autostart_entries
                .iter()
                .any(|e| e.id == created.id && e.name == "Test Watcher App")
        );
    }

    #[test]
    fn reapply_during_display_revert_preserves_confirmed_baseline_and_ticks_without_drift() {
        use std::time::Duration;

        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::Displays);

        let connector = state
            .selected_display_connector
            .clone()
            .expect("fixture must have at least one display");
        let scale_a = state
            .displays
            .outputs
            .iter()
            .find(|o| o.name == connector)
            .expect("confirmed display A")
            .scale_120;
        let scale_b = if scale_a == 150 { 180 } else { 150 };
        let scale_c = if scale_a == 240 { 210 } else { 240 };

        // Apply unconfirmed layout B (A -> B).
        state.update_display_draft(&connector, |out| out.scale_120 = scale_b);
        state.apply_display_draft();
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("display B")
                .scale_120,
            scale_b
        );

        // Before confirming B, apply a second unconfirmed layout C (B -> C).
        // The pending revert baseline must STILL be confirmed layout A, not B.
        state.update_display_draft(&connector, |out| out.scale_120 = scale_c);
        state.apply_display_draft();
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("display C")
                .scale_120,
            scale_c
        );

        // Verify sub-second ticks (e.g. 120ms frame loop / 600ms hops) do not lose remainder.
        let t0 = state
            .display_revert_pending
            .as_ref()
            .expect("pending")
            .last_tick;
        assert!(!state.tick_display_revert_countdown(t0 + Duration::from_millis(600)));
        // 1.2s total -> decrements by 1s, preserving the 200ms remainder on `last_tick`.
        assert!(state.tick_display_revert_countdown(t0 + Duration::from_millis(1200)));
        assert_eq!(
            state
                .display_revert_pending
                .as_ref()
                .expect("pending")
                .remaining_secs,
            14
        );
        // 2.0s total (only 800ms after 1.2s, but 1000ms after t0+1s) -> decrements to 13s cleanly!
        assert!(state.tick_display_revert_countdown(t0 + Duration::from_millis(2000)));
        assert_eq!(
            state
                .display_revert_pending
                .as_ref()
                .expect("pending")
                .remaining_secs,
            13
        );

        // Reverting restores the original confirmed baseline A, NOT intermediate unconfirmed B.
        assert!(state.tick_display_revert_countdown(t0 + Duration::from_secs(15)));
        assert!(state.display_revert_pending.is_none());
        assert_eq!(
            state
                .displays
                .outputs
                .iter()
                .find(|o| o.name == connector)
                .expect("reverted to confirmed A")
                .scale_120,
            scale_a
        );
    }

    #[test]
    fn switching_wifi_ssid_and_navigating_away_clears_all_plaintext_drafts_and_drag_state() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::Network);

        // Open passphrase for SSID A and stage plaintext draft text.
        state.open_wifi_passphrase("HomeNet");
        state.wifi_passphrase_draft = "super-secret-a".to_owned();
        state.draft_edits.insert(
            "wifi-passphrase-HomeNet".to_owned(),
            rune::TextEdit::new("super-secret-a"),
        );

        // Switching to SSID B must purge SSID A's plaintext passphrase immediately.
        state.open_wifi_passphrase("Office5G");
        assert_eq!(
            state.wifi_passphrase_target_ssid.as_deref(),
            Some("Office5G")
        );
        assert!(state.wifi_passphrase_draft.is_empty());
        assert!(
            !state
                .draft_edits
                .keys()
                .any(|k| k.starts_with("wifi-passphrase-")),
            "switching SSIDs must leave zero previous wifi-passphrase-* entries in draft_edits"
        );

        // Stage SSID B passphrase, Startup form drafts, and an active monitor canvas drag.
        state.wifi_passphrase_draft = "super-secret-b".to_owned();
        state.draft_edits.insert(
            "wifi-passphrase-Office5G".to_owned(),
            rune::TextEdit::new("super-secret-b"),
        );
        state.open_startup_add_form();
        state.startup_draft_name = "MyApp".to_owned();
        state
            .draft_edits
            .insert("startup-name".to_owned(), rune::TextEdit::new("MyApp"));
        state.draft_edits.insert(
            "startup-exec".to_owned(),
            rune::TextEdit::new("/usr/bin/myapp"),
        );
        state
            .draft_edits
            .insert("startup-comment".to_owned(), rune::TextEdit::new("desc"));
        state.display_canvas_state.dragging_name = Some("DP-1".to_owned());
        state.display_canvas_state.drag_preview_logical = Some((1920, 0));

        // Navigating away must leave zero wifi-passphrase-* or startup-* entries and clear drag.
        state.navigate_to(SettingsPage::Appearance);
        assert!(state.wifi_passphrase_target_ssid.is_none());
        assert!(state.wifi_passphrase_draft.is_empty());
        assert!(!state.startup_add_open);
        assert!(state.startup_draft_name.is_empty());
        assert!(state.display_canvas_state.dragging_name.is_none());
        assert!(state.display_canvas_state.drag_preview_logical.is_none());
        assert!(
            !state
                .draft_edits
                .keys()
                .any(|k| k.starts_with("wifi-passphrase-") || k.starts_with("startup-")),
            "navigate_to must purge all wifi-passphrase-* and startup-* entries from draft_edits"
        );
    }
}
