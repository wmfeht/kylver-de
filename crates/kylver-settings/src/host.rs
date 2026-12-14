//! Decoupled [`KylverSettingsHost`] bridge connecting the Settings UI to live disk stores and
//! compositor/shell IPC ([`LiveSettingsHost`]) or deterministic in-memory fixtures for headless
//! unit tests ([`InMemorySettingsHost`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kylver_kit::ShellFonts;
use kylver_luau::{
    BUILTIN_KEYBINDS, DEFAULT_RESIZE_STEP_PX, EnumOption, KeybindCategory, KeybindOverrides,
    LockscreenKeybindPolicy, ManifestSource, SettingFieldKind, SettingFieldSchema, SyncCategory,
    SyncDefaultMode, WorkspaceLayoutConfig, classify_sync_dir_source, default_keybinds_path,
    default_layouts_config_path, detect_conflicts, format_key_chord, validate_chord,
};
use kylver_protocol::ipc::{
    BarAction, CompositorSnapshot, ControlRequest, ControlResponse, DecorationCommand,
    InputCommand, InputDeviceSummary, InputSnapshot, LauncherAction, MonitorCommand,
    NightLightCommand, NightLightSnapshot, OutputModeSummary, OutputSummary, SyncCommand,
    SyncFileDiff, SyncPreviewReport, SyncRunReport, SyncStatusSnapshot, SyncTargetMode,
    SyncTargetPreview, SyncTargetRunOutcome, SyncTargetState, SyncTargetSummary, SyncToneOverride,
    ThemeCommand, VrrMode, WallpaperCommand, default_socket_path as compositor_socket_path,
    send_request,
};
use kylver_services::bluetooth::validate_bluetooth_address;
use kylver_services::network::VpnConnection;
use kylver_services::pipewire::{clamp_volume, volume_to_percent};
use kylver_services::{
    AppInhibitor, AudioDevice, AudioStream, AudioStreamDirection, AutostartEntry, AutostartSource,
    BacklightStatus, BarLayoutConfig, BatterySnapshot, BatteryState, BluetoothAdapter,
    BluetoothDevice, BluetoothSnapshot, BrightnessBackend, ChargeLimitSnapshot,
    CommandHistoryStore, ConnectivityState, DEFAULT_CHARGE_LIMIT_PERCENT, DisplayBrightnessInfo,
    EditorTarget, HostDetectEnv, HostReloadRunner, IdleMonitorStatus, MAX_CHARGE_LIMIT_PERCENT,
    MIN_CHARGE_LIMIT_PERCENT, MicPeakSnapshot, NetworkDeviceInfo, NetworkKind, NetworkSnapshot,
    NewAutostartSpec, PinEntry, PinStore, PipeWireSnapshot, PowerProfileSnapshot, PowerSnapshot,
    SYSTEM_FLATPAK_APP_DIR, ServicePaths, ShellConfig, SyncPluginDescriptor, SyncRuntimeInputs,
    SyncService, WifiAccessPoint, create_autostart_entry, create_autostart_entry_in,
    default_xdg_icon_dirs, detect_editor_display_name, kylver_config_dir, list_autostart_entries,
    list_autostart_entries_in, open_in_editor as services_open_in_editor, read_backlight_status,
    remove_autostart_entry, remove_autostart_entry_in, set_autostart_enabled,
    set_autostart_enabled_in, set_backlight_percent, sync_backups_dir_with_env,
    sync_config_path_with_env, sync_ledger_path_with_env,
};
use kylver_tokens::{
    DEFAULT_DECORATION_ID, InputConfig, InputConfigStore, SemanticTokens, ThemeCatalogInfo,
    ThemeOverride, ThemeSnapshot, ThemeStore, ThemeTone, WallpaperFit, XdgEnv, bundled_presets,
    default_sync_dirs, kylver_data_dirs, user_theme_path, user_themes_dir,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Canonical base text size stops exposed on the Appearance page.
pub const BASE_FONT_SIZE_STOPS: &[f32] = &[9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 20.0];

/// Metadata and resolved tokens for a single Theme Library entry.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeCatalogEntry {
    /// Canonical theme slug (e.g. `"kylver-dark"`, `"tokyo-night"`, `"everforest"`).
    pub slug: String,
    /// Human-readable display title (e.g. `"Kylver Dark"`, `"Tokyo Night"`).
    pub name: String,
    /// `true` when authored for light surfaces.
    pub is_light: bool,
    /// `true` when backed by a custom `.toml` file on disk.
    pub is_custom: bool,
    /// Backing `.toml` path for custom themes, or `None` for pure built-in presets.
    pub path: Option<PathBuf>,
    /// Resolved semantic tokens for swatch rendering.
    pub tokens: SemanticTokens,
}

impl From<ThemeCatalogInfo> for ThemeCatalogEntry {
    fn from(info: ThemeCatalogInfo) -> Self {
        let name = format_theme_display_name(&info.slug);
        let is_light = info.tokens.is_light;
        Self {
            slug: info.slug,
            name,
            is_light,
            is_custom: info.is_custom,
            path: info.path,
            tokens: info.tokens,
        }
    }
}

/// Formats a theme slug (`"tokyo-night"`) into a clean display name (`"Tokyo Night"`).
#[must_use]
pub fn format_theme_display_name(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Summary of a single pinned launcher item from `pins.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItemSummary {
    /// Stable launcher item identifier (e.g. `"apps.foot"`).
    pub id: String,
    /// Human-readable label shown in Settings.
    pub label: String,
}

/// Summary of a discovered `.luau` window decoration pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecorationPackSummary {
    /// Stable pack identifier (e.g. `"kylver.default"`, `"kylver.neon"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// `true` when overridden or authored under `~/.config/kylver/decorations/`.
    pub is_custom: bool,
    /// Editor handoff target for opening this pack's `decoration.luau`.
    pub editor_target: EditorTarget,
}

/// Runtime health status of a Luau shell extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message", rename_all = "kebab-case")]
pub enum ExtensionHealth {
    /// Extension loaded and running cleanly.
    #[default]
    Active,
    /// Extension explicitly disabled by configuration.
    Disabled,
    /// Extension encountered a load or runtime Luau error.
    Error(String),
}

/// Descriptor for a discovered shell extension and its current settings values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSettingsDescriptor {
    /// Stable extension identifier (e.g. `"kylver.clock"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Semver version string.
    #[serde(default)]
    pub version: String,
    /// Short summary of what the extension provides.
    #[serde(default)]
    pub description: String,
    /// Whether the extension is currently enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `true` when this extension renders a bar widget that can be placed in 5-zone bar layout.
    #[serde(default)]
    pub is_bar_widget: bool,
    /// Current runtime health status.
    #[serde(default)]
    pub health: ExtensionHealth,
    /// Manifest-declared settings schema fields.
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
    /// Current merged setting values as a JSON object.
    #[serde(default)]
    pub values: Value,
    /// Immutable bundled source directory when shipped with Kylver.
    #[serde(default)]
    pub bundled_dir: Option<PathBuf>,
    /// Per-user override directory under `~/.config/kylver/extensions/<id>`.
    #[serde(default)]
    pub user_dir: Option<PathBuf>,
    /// Entry script filename (typically `"init.luau"`).
    #[serde(default = "default_ext_entry")]
    pub entry_file: String,
}

const fn default_true() -> bool {
    true
}

fn default_ext_entry() -> String {
    "init.luau".to_owned()
}

/// Live `org.freedesktop.Notifications` daemon status returned by `kylver-shell`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationsRuntimeStatus {
    /// `true` when `kylver-shell` currently owns `org.freedesktop.Notifications` on D-Bus.
    #[serde(default)]
    pub dbus_owned: bool,
    /// External daemon name holding `org.freedesktop.Notifications` when in standby.
    #[serde(default)]
    pub owner_name: Option<String>,
    /// Whether Do Not Disturb mode is currently active.
    #[serde(default)]
    pub dnd: bool,
    /// Count of currently visible toast cards.
    #[serde(default)]
    pub active_count: usize,
    /// Count of retained Notification Center history records.
    #[serde(default)]
    pub history_count: usize,
}

/// Resolved declarative keybind row combining built-in catalog metadata with `keybinds.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindEntry {
    /// Stable action identifier matching `kylver.chord(id, default)`.
    pub id: String,
    /// Settings UI grouping category.
    pub category: KeybindCategory,
    /// Short human-readable title.
    pub label: String,
    /// Secondary action description.
    pub description: String,
    /// Default chord from `workflows/keybinds/keybinds.luau`.
    pub default_chord: String,
    /// Currently active chord (override if present, else default).
    pub current_chord: String,
    /// `true` when overridden from `default_chord` in `keybinds.toml`.
    pub overridden: bool,
    /// Other action IDs sharing the exact same active chord.
    pub conflict_with: Vec<String>,
}

/// Programmatic `.luau` configuration artifact exposed for 1-click editor handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuauConfigEntry {
    /// Stable identifier (e.g. `"kylver.keybinds"`, `"kylver.master"`).
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Category label (`"workflow"`, `"layout"`, `"decoration"`, `"extension"`).
    pub kind: String,
    /// `true` when a user override already exists under `~/.config/kylver/`.
    pub is_user_override: bool,
    /// Editor handoff target (performs copy-on-edit for bundled plugins).
    pub target: EditorTarget,
}

/// Aggregate runtime and configuration path diagnostics displayed across System & About pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsDiagnostics {
    /// `true` when `kylver` compositor IPC responded cleanly.
    pub compositor_connected: bool,
    /// Active compositor control socket path.
    pub socket_path: String,
    /// Active workspace layout plugin ID.
    pub active_layout: String,
    /// Registered layout plugin IDs.
    pub available_layouts: Vec<String>,
    /// Active window decoration pack ID.
    pub active_decoration: String,
    /// `true` when the status bar is currently hidden.
    pub bar_hidden: bool,
    /// `true` when `IdleService` stay-awake inhibition is active.
    pub stay_awake: bool,
    /// Active XDG Desktop Portal polarity (`true` = light, `false` = dark).
    pub portal_is_light: bool,
    /// Active accent color hex mirrored to XDG Desktop Portal.
    pub portal_accent_hex: String,
    /// Display name of the resolved native text editor (e.g. `"nvim (foot)"`, `"zed"`).
    pub detected_editor: String,
    /// Live notification daemon status.
    pub notifications_status: NotificationsRuntimeStatus,
    /// Root user configuration directory (`~/.config/kylver`).
    pub config_dir: PathBuf,
    /// Path to `theme.toml`.
    pub theme_path: PathBuf,
    /// Path to `themes/`.
    pub themes_dir: PathBuf,
    /// Path to `shell.toml`.
    pub shell_config_path: PathBuf,
    /// Path to `keybinds.toml`.
    pub keybinds_path: PathBuf,
    /// Path to `layouts.toml` (persisted per-workspace layout selections).
    pub layouts_config_path: PathBuf,
    /// Path to `pins.toml`.
    pub pins_path: PathBuf,
    /// Path to `workflows/`.
    pub workflows_dir: PathBuf,
    /// Path to `layouts/`.
    pub layouts_dir: PathBuf,
    /// Path to `decorations/`.
    pub decorations_dir: PathBuf,
    /// Path to `extensions/`.
    pub extensions_dir: PathBuf,
    /// Path to `sync.toml`.
    pub sync_config_path: PathBuf,
    /// Path to `sync/`.
    pub sync_dir: PathBuf,
}

const fn default_night_light_day_k() -> u32 {
    6500
}

const fn default_night_light_target_k() -> u32 {
    4000
}

const fn default_night_light_start_min() -> u16 {
    21 * 60
}

const fn default_night_light_end_min() -> u16 {
    7 * 60
}

const fn default_night_light_transition_mins() -> u16 {
    30
}

fn default_night_light_mode() -> String {
    "off".to_owned()
}

const fn default_charge_limit_pct() -> u8 {
    DEFAULT_CHARGE_LIMIT_PERCENT
}

/// Complete input configuration and discovered cursor themes exposed to the Input settings page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InputConfigSnapshot {
    /// Resolved `input.toml` configuration (keyboard, touchpad, pointer, cursor, gestures,
    /// per-device overrides).
    pub config: InputConfig,
    /// Installed XCursor theme names discovered from XDG icon directories containing a
    /// `cursors/` subdirectory.
    #[serde(default)]
    pub available_cursor_themes: Vec<String>,
    /// Active zero-based XKB keyboard layout index reported by the compositor, if connected.
    #[serde(default)]
    pub active_layout_index: u32,
    /// Connected `libinput` devices reported by the compositor, if connected.
    #[serde(default)]
    pub connected_devices: Vec<InputDeviceSummary>,
}

/// Configurable Night Light settings and live status exposed to the Displays & Color page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NightLightSettings {
    /// Whether Night Light is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// Whether Night Light is currently actively warming the display.
    #[serde(default)]
    pub active: bool,
    /// Scheduling mode (`"off"`, `"manual"`, `"schedule"`, `"auto-solar"`).
    #[serde(default = "default_night_light_mode")]
    pub mode: String,
    /// Effective color temperature currently applied in Kelvin (`1700..=6500`).
    #[serde(default = "default_night_light_day_k")]
    pub effective_kelvin: u32,
    /// Configured nighttime target color temperature in Kelvin (`1700..=6500`).
    #[serde(default = "default_night_light_target_k")]
    pub target_night_kelvin: u32,
    /// Fixed schedule start time in minutes since local midnight (`0..1440`).
    #[serde(default = "default_night_light_start_min")]
    pub start_minute: u16,
    /// Fixed schedule end time in minutes since local midnight (`0..1440`).
    #[serde(default = "default_night_light_end_min")]
    pub end_minute: u16,
    /// Observer latitude in degrees (`-90.0..=90.0`) for `"auto-solar"` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude_deg: Option<f64>,
    /// Observer longitude in degrees (`-180.0..=180.0`) for `"auto-solar"` mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude_deg: Option<f64>,
    /// Smooth twilight transition duration in minutes.
    #[serde(default = "default_night_light_transition_mins")]
    pub transition_mins: u16,
    /// Whether hardware CRTC CTM offload is active on at least one output.
    #[serde(default)]
    pub hardware_ctm_active: bool,
    /// Connector names currently yielded to an external `zwlr_gamma_control_v1` client.
    #[serde(default)]
    pub yielded_outputs: Vec<String>,
}

impl Default for NightLightSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            active: false,
            mode: default_night_light_mode(),
            effective_kelvin: default_night_light_day_k(),
            target_night_kelvin: default_night_light_target_k(),
            start_minute: default_night_light_start_min(),
            end_minute: default_night_light_end_min(),
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: default_night_light_transition_mins(),
            hardware_ctm_active: false,
            yielded_outputs: Vec::new(),
        }
    }
}

impl From<NightLightSnapshot> for NightLightSettings {
    fn from(snap: NightLightSnapshot) -> Self {
        Self {
            enabled: snap.enabled,
            active: snap.active,
            mode: if snap.mode.is_empty() {
                default_night_light_mode()
            } else {
                snap.mode
            },
            effective_kelvin: snap.effective_kelvin,
            target_night_kelvin: snap.target_night_kelvin,
            hardware_ctm_active: snap.hardware_ctm_active,
            yielded_outputs: snap.yielded_outputs,
            ..Self::default()
        }
    }
}

/// Display outputs, Night Light configuration, and backlight/DDC brightness state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplaysSnapshot {
    /// Connected display outputs with geometry, scale, transform, and supported modes.
    #[serde(default)]
    pub outputs: Vec<OutputSummary>,
    /// Active Night Light color-temperature settings and runtime status.
    #[serde(default)]
    pub night_light: NightLightSettings,
    /// Primary internal panel sysfs backlight status.
    #[serde(default)]
    pub backlight: BacklightStatus,
    /// External DDC/CI monitor brightness percentages keyed by connector name (e.g. `"DP-1"`).
    #[serde(default)]
    pub ddc_brightness: BTreeMap<String, u32>,
}

/// Summary of a saved NetworkManager connection profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNetworkProfile {
    /// NetworkManager connection UUID.
    pub uuid: String,
    /// Human-readable profile name (`connection.id`).
    pub name: String,
    /// NetworkManager connection type (`"802-11-wireless"`, `"802-3-ethernet"`, `"wireguard"`,
    /// `"vpn"`, etc.).
    pub kind: String,
    /// Whether NetworkManager automatically connects this profile when in range.
    pub autoconnect: bool,
}

/// Complete network state exposed to the Network settings page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkSettingsSnapshot {
    /// Live NetworkManager connectivity, devices, Wi-Fi APs, VPNs, and throughput snapshot.
    #[serde(default)]
    pub snapshot: NetworkSnapshot,
    /// Saved NetworkManager connection profiles with auto-connect flags.
    #[serde(default)]
    pub saved_profiles: Vec<SavedNetworkProfile>,
    /// Active DNS nameserver addresses (e.g. `["1.1.1.1", "9.9.9.9"]`).
    #[serde(default)]
    pub dns_servers: Vec<String>,
    /// Hardware MAC address of the active primary interface, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
}

/// Combined UPower, PowerProfilesDaemon, charge-limit, and idle inhibitor state exposed to the
/// Power & Lock settings page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerLockSnapshot {
    /// Live UPower battery, 24h usage history, and PowerProfilesDaemon snapshot.
    #[serde(default)]
    pub power: PowerSnapshot,
    /// Whether a supported sysfs battery charge-threshold file is present.
    #[serde(default)]
    pub charge_limit_supported: bool,
    /// Whether battery charge limiting is currently enabled.
    #[serde(default)]
    pub charge_limit_enabled: bool,
    /// Configured battery charge-threshold percentage (`50..=95`).
    #[serde(default = "default_charge_limit_pct")]
    pub charge_limit_pct: u8,
    /// Whether persistent stay-awake idle inhibition is active.
    #[serde(default)]
    pub stay_awake: bool,
    /// Active `org.freedesktop.ScreenSaver` application inhibit leases.
    #[serde(default)]
    pub active_inhibitors: Vec<AppInhibitor>,
    /// Optional detailed idle monitor state machine snapshot from `kylver-shell`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_monitor: Option<IdleMonitorStatus>,
}

/// Decoupled host interface backing all Kylver Settings pages.
pub trait KylverSettingsHost: Send + Sync {
    // ── Theme & Appearance ────────────────────────────────────────────────────

    /// Returns the current merged [`ThemeSnapshot`].
    fn theme_snapshot(&self) -> ThemeSnapshot;

    /// Returns all available built-in and custom themes for the Theme Library.
    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry>;

    /// Switches the active theme preset to `slug`, persisting to `theme.toml` and notifying `kylver`.
    ///
    /// # Errors
    /// Returns a human-readable error string if switching or persisting fails.
    fn set_theme_preset(&self, slug: &str) -> Result<(), String>;

    /// Atomically merges sparse overrides from `patch` into `theme.toml` and reloads live tokens.
    ///
    /// # Errors
    /// Returns a human-readable error string on persistence failure.
    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String>;

    /// Clears all sparse overrides in `theme.toml` while preserving the active preset.
    ///
    /// # Errors
    /// Returns a human-readable error string on persistence failure.
    fn reset_theme_overrides(&self) -> Result<(), String>;

    /// Updates wallpaper scaling/alignment fit mode for the active theme.
    ///
    /// # Errors
    /// Returns a human-readable error string if persisting or notifying the compositor fails.
    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String>;

    /// Clears the active theme's wallpaper back to the solid `surface.base` backdrop.
    ///
    /// # Errors
    /// Returns a human-readable error string if clearing fails.
    fn clear_wallpaper(&self) -> Result<(), String>;

    /// Opens the interactive `kylver-shell` wallpaper picker modal.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC dispatch fails.
    fn open_wallpaper_picker(&self) -> Result<(), String>;

    // ── ShellConfig, Bar & Launcher ───────────────────────────────────────────

    /// Returns the current [`ShellConfig`] snapshot.
    fn shell_config(&self) -> ShellConfig;

    /// Atomically persists `cfg` to `shell.toml` and requests shell reload where needed.
    ///
    /// # Errors
    /// Returns a human-readable error string if saving fails.
    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String>;

    /// Returns live pinned launcher items from `pins.toml`.
    fn pinned_items(&self) -> Vec<PinnedItemSummary>;

    /// Removes `id` from `pins.toml` and refreshes launcher providers.
    ///
    /// # Errors
    /// Returns a human-readable error string if updating `pins.toml` fails.
    fn unpin_item(&self, id: &str) -> Result<(), String>;

    /// Requests `kylver-shell` to refresh launcher `.desktop` apps, pins, and recent files.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn reload_launcher(&self) -> Result<(), String>;

    /// Shows or hides the status bar via compositor IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_bar_visible(&self, visible: bool) -> Result<(), String>;

    // ── Decorations & Layouts ─────────────────────────────────────────────────

    /// Lists discovered `.luau` window decoration packs.
    fn list_decorations(&self) -> Vec<DecorationPackSummary>;

    /// Activates window decoration pack `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if switching fails.
    fn set_decoration(&self, id: &str) -> Result<(), String>;

    /// Reloads `.luau` window decoration packs on the compositor.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn reload_decorations(&self) -> Result<(), String>;

    /// Activates workspace layout plugin `id` on the compositor.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_layout(&self, id: &str) -> Result<(), String>;

    // ── Keybinds ──────────────────────────────────────────────────────────────

    /// Lists all declarative built-in keybinds resolved against `keybinds.toml` with conflicts.
    fn keybinds(&self) -> Vec<KeybindEntry>;

    /// Returns the active window resize step in logical pixels (`16..=160`).
    fn resize_step_px(&self) -> i32;

    /// Returns the active lock-screen hardware keybind allowlist policy (`[lockscreen]`).
    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy;

    /// Validates and persists a chord override for `id` in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `chord` is invalid or persistence fails.
    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String>;

    /// Restores `id` back to its built-in default chord in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn reset_keybind(&self, id: &str) -> Result<(), String>;

    /// Persists `resize_step_px` in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn set_resize_step_px(&self, px: i32) -> Result<(), String>;

    /// Persists the `[lockscreen]` hardware keybind allowlist policy in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String>;

    /// Clears all overrides in `keybinds.toml`.
    ///
    /// # Errors
    /// Returns a human-readable error string if persistence fails.
    fn reset_all_keybinds(&self) -> Result<(), String>;

    /// Triggers compositor workflow reload after `keybinds.toml` or `keybinds.luau` edits.
    ///
    /// # Errors
    /// Returns a human-readable error string if reload signaling fails.
    fn reload_workflows(&self) -> Result<(), String>;

    // ── Shell Extensions ──────────────────────────────────────────────────────

    /// Lists discovered `.luau` shell extensions and their runtime health & setting values.
    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor>;

    /// Enables or disables extension `id` both in `shell.toml` and live via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

    /// Hot-reloads extension `id` via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn reload_extension(&self, id: &str) -> Result<(), String>;

    /// Updates setting `key` for extension `id` in `shell.toml` and pushes live via shell IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string on failure.
    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;

    // ── Notifications & Idle ──────────────────────────────────────────────────

    /// Queries live `org.freedesktop.Notifications` daemon status.
    fn notifications_status(&self) -> NotificationsRuntimeStatus;

    /// Toggles Do Not Disturb mode on the live notification daemon.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_dnd(&self, enabled: bool) -> Result<(), String>;

    /// Sends a sample test toast notification through `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn send_test_notification(&self) -> Result<(), String>;

    /// Toggles stay-awake idle inhibition.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn set_stay_awake(&self, enabled: bool) -> Result<(), String>;

    // ── Luau Editor Handoff & Maintenance ─────────────────────────────────────

    /// Lists discovered programmatic `.luau` artifacts (workflows, layouts, decorations).
    fn luau_configs(&self) -> Vec<LuauConfigEntry>;

    /// Opens `target` in the resolved native text editor (performing safe copy-on-edit for
    /// bundled plugins), returning a short status banner message on success.
    ///
    /// # Errors
    /// Returns a human-readable error string if opening the editor fails.
    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String>;

    /// Opens a theme `.toml` file in the resolved native text editor, performing non-destructive
    /// copy-on-edit into the user's `themes/` directory whenever `source_path` resides outside it
    /// (for example under `/usr/share/kylver/themes/`).
    ///
    /// # Errors
    /// Returns a human-readable error string if copy-on-edit or opening the editor fails.
    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String>;

    /// Returns aggregate runtime & filesystem path diagnostics.
    fn diagnostics(&self) -> SettingsDiagnostics;

    /// Reloads theme, shell config, extensions, decorations, and workflows across the desktop.
    ///
    /// # Errors
    /// Returns a human-readable error string if reloading fails.
    fn reload_all(&self) -> Result<(), String>;

    /// Resets defaults for `scope` (`Some("appearance" | "bar" | "launcher" | "notifications" |
    /// "keybinds")` or `None` for all settings).
    ///
    /// # Errors
    /// Returns a human-readable error string if resetting fails.
    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String>;

    /// Requests compositor focus for the running `org.kylver.Settings` window.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn focus_settings_window(&self) -> Result<(), String>;

    /// Resolves `(sans, mono)` CSS font family stacks preserving any registered Nerd Font
    /// fallback.
    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)>;

    // ── Input (Keyboard, Mouse, Touchpad, Cursor) ─────────────────────────────

    /// Loads the resolved `input.toml` configuration along with discovered XCursor themes and
    /// live compositor input device metadata.
    fn load_input_config(&self) -> InputConfigSnapshot;

    /// Persists `config` atomically to `input.toml` and notifies the compositor to reload input
    /// settings live.
    ///
    /// # Errors
    /// Returns a human-readable error string if saving `input.toml` fails.
    fn save_input_config(&self, config: &InputConfig) -> Result<(), String>;

    // ── Displays, Backlight, DDC/CI & Night Light ─────────────────────────────

    /// Loads connected display outputs, Night Light settings, sysfs backlight status, and
    /// external DDC/CI monitor brightness values.
    fn load_displays(&self) -> DisplaysSnapshot;

    /// Dispatches a single [`MonitorCommand`] to the compositor, returning the resulting
    /// [`OutputSummary`].
    ///
    /// # Errors
    /// Returns a human-readable error string if the compositor rejects or fails the update.
    fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String>;

    /// Applies and persists the full multi-monitor layout (`outputs`) via compositor IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string if any output update fails.
    fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String>;

    /// Sets the internal display panel backlight brightness percentage (`1..=100`).
    ///
    /// # Errors
    /// Returns a human-readable error string if no backlight device is available or writing fails.
    fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String>;

    /// Sets external monitor brightness (`0..=100`) for `connector` via DDC/CI.
    ///
    /// # Errors
    /// Returns a human-readable error string if the connector is unsupported or IPC fails.
    fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String>;

    /// Applies and persists Night Light settings via compositor IPC.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails or the compositor rejects the settings.
    fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String>;

    // ── Network ───────────────────────────────────────────────────────────────

    /// Loads live NetworkManager connectivity, devices, Wi-Fi APs, saved profiles, VPNs, DNS
    /// servers, and primary MAC address.
    fn load_network(&self) -> NetworkSettingsSnapshot;

    /// Enables or disables the Wi-Fi radio.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or NetworkManager fails.
    fn network_set_wifi(&self, enabled: bool) -> Result<(), String>;

    /// Requests a fresh Wi-Fi access point scan.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or NetworkManager fails.
    fn network_scan(&self) -> Result<(), String>;

    /// Connects to Wi-Fi network `ssid` with an optional WPA/WPA2/WPA3 `passphrase`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or NetworkManager fails.
    fn network_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<(), String>;

    /// Disconnects the specified network interface `iface` (or the active primary interface when
    /// `None`).
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or NetworkManager fails.
    fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String>;

    /// Forgets a saved Wi-Fi connection profile matching `ssid`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or NetworkManager fails.
    fn network_forget(&self, ssid: &str) -> Result<(), String>;

    /// Updates `connection.autoconnect` for the saved NetworkManager profile `uuid`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or NetworkManager fails.
    fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String>;

    /// Connects (`active == true`) or disconnects (`active == false`) VPN profile `uuid`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or NetworkManager fails.
    fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String>;

    // ── Bluetooth ─────────────────────────────────────────────────────────────

    /// Loads the live BlueZ adapter and device snapshot.
    fn load_bluetooth(&self) -> BluetoothSnapshot;

    /// Powers the default Bluetooth adapter on or off.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or BlueZ fails.
    fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String>;

    /// Sets whether the default Bluetooth adapter is discoverable by nearby peers.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or BlueZ fails.
    fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String>;

    /// Starts or stops active Bluetooth device discovery.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or BlueZ fails.
    fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String>;

    /// Connects to a Bluetooth device by MAC `address`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
    fn bluetooth_connect(&self, address: &str) -> Result<(), String>;

    /// Disconnects a Bluetooth device by MAC `address`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
    fn bluetooth_disconnect(&self, address: &str) -> Result<(), String>;

    /// Pairs a Bluetooth device by MAC `address`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
    fn bluetooth_pair(&self, address: &str) -> Result<(), String>;

    /// Marks a Bluetooth device by MAC `address` as trusted or untrusted.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
    fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String>;

    /// Removes (forgets) a Bluetooth device by MAC `address`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
    fn bluetooth_remove(&self, address: &str) -> Result<(), String>;

    // ── Audio (PipeWire / WirePlumber) ────────────────────────────────────────

    /// Loads the live PipeWire sinks, sources, application streams, and microphone peak snapshot.
    fn load_audio(&self) -> PipeWireSnapshot;

    /// Sets the default audio output sink to PipeWire node `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or WirePlumber fails.
    fn audio_set_default_sink(&self, id: u32) -> Result<(), String>;

    /// Sets the default audio input source to PipeWire node `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or WirePlumber fails.
    fn audio_set_default_source(&self, id: u32) -> Result<(), String>;

    /// Sets linear volume (`0.0..=1.5`) for audio sink or source `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `volume` is invalid or IPC fails.
    fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String>;

    /// Sets mute state for audio sink or source `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String>;

    /// Sets linear volume (`0.0..=1.5`) for application playback/record stream `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `volume` is invalid or IPC fails.
    fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String>;

    /// Sets mute state for application playback/record stream `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String>;

    /// Plays a brief test chime on the default audio output sink.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn audio_test_sound(&self) -> Result<(), String>;

    // ── Power & Idle ──────────────────────────────────────────────────────────

    /// Loads live battery telemetry, power profiles, charge-limit status, stay-awake state, and
    /// active application inhibitors.
    fn load_power_lock(&self) -> PowerLockSnapshot;

    /// Switches the active `power-profiles-daemon` profile (`"power-saver"`, `"balanced"`,
    /// `"performance"`).
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC or `power-profiles-daemon` fails.
    fn power_set_profile(&self, profile: &str) -> Result<(), String>;

    /// Enables or disables the sysfs battery charge-threshold limit (`pct` clamped to `50..=95`).
    ///
    /// # Errors
    /// Returns a human-readable error string if unsupported, permission denied, or IPC fails.
    fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String>;

    /// Enables or disables persistent stay-awake idle inhibition.
    ///
    /// # Errors
    /// Returns a human-readable error string if IPC fails.
    fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String>;

    // ── XDG Autostart Applications ────────────────────────────────────────────

    /// Lists all XDG autostart `.desktop` entries applicable to Kylver.
    fn list_autostart(&self) -> Vec<AutostartEntry>;

    /// Enables or disables XDG autostart entry `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is invalid, missing, or writing fails.
    fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String>;

    /// Creates a new user-owned XDG autostart `.desktop` entry from `spec`.
    ///
    /// # Errors
    /// Returns a human-readable error string if validation or atomic persistence fails.
    fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String>;

    /// Deletes a user-owned XDG autostart `.desktop` entry by `id` (rejecting pure system
    /// entries).
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is invalid, system-only, or removal fails.
    fn remove_autostart(&self, id: &str) -> Result<(), String>;

    // ── Launcher Command Runner ───────────────────────────────────────────────

    /// Clears all persisted `>` command runner history entries.
    ///
    /// # Errors
    /// Returns a human-readable error string if clearing fails.
    fn clear_command_history(&self) -> Result<(), String>;

    // ── External App Sync ─────────────────────────────────────────────────────

    /// Returns the current global external sync status snapshot (`enabled`, `auto_sync_on_change`,
    /// `global_tone`, and per-target summaries).
    fn sync_status(&self) -> SyncStatusSnapshot;

    /// Returns rich [`SyncPluginDescriptor`] entries for all discovered external sync plugins.
    fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor>;

    /// Updates the master `enabled` toggle for external app sync.
    ///
    /// # Errors
    /// Returns a human-readable error string if persisting `sync.toml` fails.
    fn sync_set_enabled(&self, enabled: bool) -> Result<(), String>;

    /// Updates the `auto_sync_on_change` toggle for external app sync.
    ///
    /// # Errors
    /// Returns a human-readable error string if persisting `sync.toml` fails.
    fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String>;

    /// Updates the global Strata-style [`ThemeTone`] applied to external sync targets.
    ///
    /// # Errors
    /// Returns a human-readable error string if persisting `sync.toml` fails.
    fn sync_set_global_tone(&self, tone: ThemeTone) -> Result<(), String>;

    /// Updates a sync target's activation mode (`auto`, `enabled`, or `disabled`).
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is unknown or persistence fails.
    fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String>;

    /// Updates or clears (`SyncToneOverride::Inherit`) a sync target's tone override.
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is unknown or persistence fails.
    fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String>;

    /// Updates a single RuneShell-style setting key for sync target `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is unknown, validation fails, or persistence
    /// fails.
    fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;

    /// Resets all user setting overrides for sync target `id` back to manifest `[defaults]`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is unknown or persistence fails.
    fn sync_reset_target_settings(&self, id: &str) -> Result<(), String>;

    /// Executes sync immediately for all active targets (`target = None`) or a specific target
    /// (`target = Some(id)`), optionally force-overwriting conflicting Kylver-owned files.
    ///
    /// # Errors
    /// Returns a human-readable error string if `target` is unknown or execution fails.
    fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String>;

    /// Evaluates dry-run unified diffs, GSettings mutations, and reload hooks without modifying
    /// disk.
    ///
    /// # Errors
    /// Returns a human-readable error string if `target` is unknown or evaluation fails.
    fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String>;

    /// Cleanly reverts all Kylver-managed files and blocks for sync target `id`.
    ///
    /// # Errors
    /// Returns a human-readable error string if `id` is unknown or revert fails.
    fn sync_revert(&self, id: &str) -> Result<SyncTargetRunOutcome, String>;

    /// Re-discovers sync plugins and reloads `sync.toml` from disk.
    ///
    /// # Errors
    /// Returns a human-readable error string if reloading fails.
    fn sync_reload_plugins(&self) -> Result<(), String>;
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers shared between LiveSettingsHost and InMemorySettingsHost
// ─────────────────────────────────────────────────────────────────────────────

/// Discovers installed XCursor theme names across explicit `icon_dirs` by checking for
/// `<dir>/<theme>/cursors/` subdirectories, deduplicating and sorting alphabetically.
#[must_use]
pub fn discover_cursor_themes_in(icon_dirs: &[PathBuf]) -> Vec<String> {
    let mut themes = BTreeSet::new();
    for dir in icon_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || !path.join("cursors").is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && !name.is_empty()
                && !name.starts_with('.')
                && name != "default"
            {
                themes.insert(name.to_owned());
            }
        }
    }
    themes.into_iter().collect()
}

/// Discovers installed XCursor theme names from standard XDG icon directories.
#[must_use]
pub fn discover_cursor_themes() -> Vec<String> {
    let mut dirs = default_xdg_icon_dirs();
    for fallback in ["/usr/local/share/icons", "/usr/share/icons"] {
        let path = PathBuf::from(fallback);
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    discover_cursor_themes_in(&dirs)
}

/// Performs non-destructive copy-on-edit for a theme `.toml` file.
///
/// - If `source_path` is already located inside `user_themes_dir`, returns `(source_path, false)`
///   without touching disk.
/// - Otherwise (for example a system theme under `/usr/share/kylver/themes/<name>.toml`), ensures
///   `user_themes_dir` exists and copies `source_path` to `user_themes_dir/<filename>` **only** if
///   the user copy does not already exist, returning `(dest, true)` when a new copy was created or
///   `(dest, false)` when an existing user file was preserved untouched.
///
/// # Errors
/// Returns a human-readable error if `source_path` is not a regular `.toml` file, `user_themes_dir`
/// is invalid or a symlink, or filesystem I/O fails.
pub fn copy_theme_file_on_edit(
    source_path: &Path,
    user_themes_dir: &Path,
) -> Result<(PathBuf, bool), String> {
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(0);

    if user_themes_dir.as_os_str().is_empty() {
        return Err("User themes directory path is empty".to_owned());
    }

    let file_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            !name.is_empty()
                && *name != "."
                && *name != ".."
                && !name.contains('/')
                && !name.contains('\\')
                && name.to_ascii_lowercase().ends_with(".toml")
        })
        .ok_or_else(|| {
            format!(
                "Theme path must refer to a `.toml` file: {}",
                source_path.display()
            )
        })?;

    match fs::symlink_metadata(user_themes_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "User themes path is not a regular directory: {}",
                    user_themes_dir.display()
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Could not inspect user themes directory {}: {err}",
                user_themes_dir.display()
            ));
        }
    }

    let already_in_user_dir = source_path.parent().is_some_and(|parent| {
        parent == user_themes_dir
            || matches!(
                (fs::canonicalize(parent), fs::canonicalize(user_themes_dir)),
                (Ok(a), Ok(b)) if a == b
            )
    });
    if already_in_user_dir {
        return Ok((source_path.to_path_buf(), false));
    }

    let src_meta = fs::symlink_metadata(source_path).map_err(|err| {
        format!(
            "Could not inspect source theme {}: {err}",
            source_path.display()
        )
    })?;
    if !src_meta.file_type().is_file() {
        return Err(format!(
            "Source theme is not a regular file: {}",
            source_path.display()
        ));
    }

    fs::create_dir_all(user_themes_dir).map_err(|err| {
        format!(
            "Could not create user themes directory {}: {err}",
            user_themes_dir.display()
        )
    })?;

    let dest = user_themes_dir.join(file_name);
    match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.file_type().is_file() => return Ok((dest, false)),
        Ok(_) => {
            return Err(format!(
                "Refusing to overwrite non-regular path at {}",
                dest.display()
            ));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "Could not inspect destination theme {}: {err}",
                dest.display()
            ));
        }
    }

    let bytes = fs::read(source_path).map_err(|err| {
        format!(
            "Could not read source theme {}: {err}",
            source_path.display()
        )
    })?;

    let seq = COPY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = user_themes_dir.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let write_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not write temporary theme copy {}: {err}",
            tmp.display()
        ));
    }

    match fs::hard_link(&tmp, &dest) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok((dest, true))
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            match fs::symlink_metadata(&dest) {
                Ok(meta) if meta.file_type().is_file() => Ok((dest, false)),
                _ => Err(format!(
                    "Refusing to use non-regular path at {}",
                    dest.display()
                )),
            }
        }
        Err(_) => match fs::rename(&tmp, &dest) {
            Ok(()) => Ok((dest, true)),
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                Err(format!(
                    "Could not install user theme copy {}: {err}",
                    dest.display()
                ))
            }
        },
    }
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Could not create config directory {}: {err}",
            parent.display()
        )
    })?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let seq = WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not write temporary file {}: {err}",
            tmp.display()
        ));
    }

    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Could not atomically replace {}: {err}",
            path.display()
        ));
    }
    Ok(())
}

/// Maximum accepted night-light transition ramp duration in minutes, matching
/// `kylver-compositor`'s `MAX_TRANSITION_MINS`.
const MAX_NIGHT_LIGHT_TRANSITION_MINS: u16 = 720;

/// Builds the exact sequence of [`NightLightCommand`] IPC messages for `settings` in compliance
/// with `kylver-compositor`'s validation rules:
/// - Populates `start_minute`/`end_minute` **only** when `mode == "schedule"`.
/// - Populates `latitude_deg`/`longitude_deg` **only** when `mode` is `"auto-solar"` or `"solar"`.
/// - Clamps `temperature_k` to `1700..=6500` and `transition_mins` to `<= 720`.
/// - Avoids redundant `NightLightCommand::On` (active `Set` modes already enable night light) and
///   avoids redundant `NightLightCommand::Off` after `Set { mode: Some("off"), .. }`.
#[must_use]
pub(crate) fn build_night_light_commands(settings: &NightLightSettings) -> Vec<NightLightCommand> {
    let raw_mode = settings.mode.trim().to_ascii_lowercase();
    let mode = if raw_mode.is_empty() {
        if settings.enabled {
            "manual".to_owned()
        } else {
            "off".to_owned()
        }
    } else {
        raw_mode
    };
    let temp_k = settings.target_night_kelvin.clamp(1700, 6500);
    let transition_mins = settings
        .transition_mins
        .min(MAX_NIGHT_LIGHT_TRANSITION_MINS);

    let (start_minute, end_minute) = if mode == "schedule" {
        (
            Some(settings.start_minute % 1440),
            Some(settings.end_minute % 1440),
        )
    } else {
        (None, None)
    };

    let (latitude_deg, longitude_deg) = if matches!(mode.as_str(), "auto-solar" | "solar") {
        (
            settings
                .latitude_deg
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-90.0, 90.0)),
            settings
                .longitude_deg
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-180.0, 180.0)),
        )
    } else {
        (None, None)
    };

    let mut commands = vec![NightLightCommand::Set {
        temperature_k: Some(temp_k),
        mode: Some(mode.clone()),
        start_minute,
        end_minute,
        latitude_deg,
        longitude_deg,
        transition_mins: Some(transition_mins),
    }];

    if !settings.enabled && mode != "off" {
        commands.push(NightLightCommand::Off);
    }

    commands
}

fn is_independent_output(output: &OutputSummary) -> bool {
    output.enabled
        && output
            .mirror_of
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
}

/// Validates a full display layout and orders [`MonitorCommand::Set`] operations so that no
/// intermediate compositor call ever disables or mirrors the last independent active monitor:
/// 1. Enabled independent outputs (`enabled && mirror_of` empty/None)
/// 2. Enabled mirrored outputs (`enabled && mirror_of` non-empty)
/// 3. Disabled outputs (`!enabled`)
///
/// # Errors
/// Returns an error if `outputs` is empty, contains an unnamed output, or leaves zero enabled
/// non-mirrored displays.
pub(crate) fn order_display_layout_commands(
    outputs: &[OutputSummary],
) -> Result<Vec<MonitorCommand>, String> {
    if outputs.is_empty() {
        return Err("Display layout must contain at least one monitor".to_owned());
    }
    if outputs.iter().any(|o| o.name.trim().is_empty()) {
        return Err("Display connector name must not be empty".to_owned());
    }
    if !outputs.iter().any(is_independent_output) {
        return Err("At least one enabled, non-mirrored display must remain active".to_owned());
    }

    let mut ordered: Vec<&OutputSummary> = Vec::with_capacity(outputs.len());
    ordered.extend(outputs.iter().filter(|o| is_independent_output(o)));
    ordered.extend(
        outputs
            .iter()
            .filter(|o| o.enabled && !is_independent_output(o)),
    );
    ordered.extend(outputs.iter().filter(|o| !o.enabled));

    Ok(ordered
        .into_iter()
        .map(|output| {
            let mirror = output
                .mirror_of
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .to_owned();
            MonitorCommand::Set {
                name: output.name.trim().to_owned(),
                width: (output.width > 0).then_some(output.width),
                height: (output.height > 0).then_some(output.height),
                refresh_mhz: (output.refresh_mhz > 0).then_some(output.refresh_mhz),
                scale_120: (output.scale_120 > 0).then_some(output.scale_120),
                transform: Some(output.transform % 4),
                x: Some(output.x),
                y: Some(output.y),
                mirror_of: Some(mirror),
                enabled: Some(output.enabled),
                vrr: Some(output.vrr),
                tearing: Some(output.tearing),
            }
        })
        .collect())
}

/// Builds resolved [`KeybindEntry`] rows with active conflict annotations from `overrides`.
#[must_use]
pub fn resolve_keybind_entries(overrides: &KeybindOverrides) -> Vec<KeybindEntry> {
    let conflicts_by_chord = detect_conflicts(BUILTIN_KEYBINDS, overrides);
    BUILTIN_KEYBINDS
        .iter()
        .map(|spec| {
            let effective = overrides
                .effective_chord(spec.id, spec.default_chord)
                .to_owned();
            let overridden = overrides
                .bindings
                .get(spec.id)
                .is_some_and(|raw| !raw.trim().is_empty() && effective != spec.default_chord);
            let canonical_chord = validate_chord(&effective)
                .map(|c| format_key_chord(&c))
                .unwrap_or_else(|_| effective.clone());
            let conflict_with = conflicts_by_chord
                .get(&canonical_chord)
                .map(|ids| {
                    ids.iter()
                        .filter(|other| other.as_str() != spec.id)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            KeybindEntry {
                id: spec.id.to_owned(),
                category: spec.category,
                label: spec.label.to_owned(),
                description: spec.description.to_owned(),
                default_chord: spec.default_chord.to_owned(),
                current_chord: effective,
                overridden,
                conflict_with,
            }
        })
        .collect()
}

/// Default 5-zone bar layout mirroring Kylver's bundled bar extensions.
#[must_use]
pub fn default_bar_layout() -> BarLayoutConfig {
    BarLayoutConfig::default_bundled()
}

// ─────────────────────────────────────────────────────────────────────────────
// LiveSettingsHost
// ─────────────────────────────────────────────────────────────────────────────

enum SyncIpcOutcome {
    Ok(Option<Value>),
    ShellError(String),
    Unavailable,
}

/// Production [`KylverSettingsHost`] wired to `~/.config/kylver/` atomic TOML stores,
/// `kylver_services::editor::open_in_editor`, `kylver_services::SyncService`, and `kylver`
/// compositor + `kylver-shell` IPC.
pub struct LiveSettingsHost {
    theme_store: ThemeStore,
    service_paths: ServicePaths,
    keybinds_path: Option<PathBuf>,
    layouts_config_path: Option<PathBuf>,
    socket_path: PathBuf,
    shell_fonts: Option<&'static ShellFonts>,
    isolated_paths: bool,
    sync_service: SyncService,
    sync_config_path: Option<PathBuf>,
    cached_bar_hidden: Mutex<bool>,
    cached_stay_awake: Mutex<bool>,
}

impl LiveSettingsHost {
    /// Creates a new [`LiveSettingsHost`] using default XDG paths ([`ServicePaths::live`]) and
    /// compositor control socket.
    #[must_use]
    pub fn new(shell_fonts: Option<&'static ShellFonts>) -> Self {
        let service_paths = ServicePaths::live();
        let xdg = service_paths
            .xdg_env
            .clone()
            .unwrap_or_else(XdgEnv::from_env);
        let sync_dirs = if service_paths.sync_dirs.is_empty() {
            default_sync_dirs()
        } else {
            service_paths.sync_dirs.clone()
        };
        let sync_config_path = service_paths
            .sync_config
            .clone()
            .or_else(|| sync_config_path_with_env(&xdg));
        let sync_service = SyncService::new(xdg, sync_dirs);
        Self {
            theme_store: ThemeStore::load_default(),
            service_paths,
            keybinds_path: default_keybinds_path(),
            layouts_config_path: default_layouts_config_path(),
            socket_path: compositor_socket_path(),
            shell_fonts,
            isolated_paths: false,
            sync_service,
            sync_config_path,
            cached_bar_hidden: Mutex::new(false),
            cached_stay_awake: Mutex::new(false),
        }
    }

    /// Creates a [`LiveSettingsHost`] pinned to explicit [`ServicePaths`] and `socket_path`
    /// (ideal for isolated `TempDir` integration tests).
    #[must_use]
    pub fn with_service_paths(
        service_paths: ServicePaths,
        keybinds_path: Option<PathBuf>,
        socket_path: PathBuf,
        shell_fonts: Option<&'static ShellFonts>,
    ) -> Self {
        let system_themes = if service_paths.system_themes.is_empty() {
            service_paths.system_theme.clone().into_iter().collect()
        } else {
            service_paths.system_themes.clone()
        };
        let themes_dirs = if service_paths.themes_dirs.is_empty() {
            kylver_tokens::loader::themes_dirs_for_layers(
                &system_themes,
                service_paths.user_theme.as_deref(),
            )
        } else {
            service_paths.themes_dirs.clone()
        };
        let wallpaper_state_path = service_paths
            .state_dir
            .as_ref()
            .map(|dir| dir.join("wallpapers.toml"));
        let theme_store = ThemeStore::load_from_layers_full(
            system_themes,
            service_paths.user_theme.clone(),
            themes_dirs,
            wallpaper_state_path,
            service_paths.wallpaper_dirs.clone(),
        );
        let sync_config_path = service_paths.sync_config.clone().or_else(|| {
            service_paths
                .shell_config
                .as_deref()
                .and_then(Path::parent)
                .map(|dir| dir.join("sync.toml"))
        });
        let sync_service = if service_paths.xdg_env.is_some()
            || !service_paths.sync_dirs.is_empty()
            || service_paths.sync_config.is_some()
        {
            let xdg = service_paths.xdg_env.clone().unwrap_or_default();
            let ledger_path = service_paths
                .state_dir
                .as_ref()
                .map(|dir| dir.join("sync-state.json"))
                .or_else(|| sync_ledger_path_with_env(&xdg));
            let backups_dir = service_paths
                .state_dir
                .as_ref()
                .map(|dir| dir.join("sync-backups"))
                .or_else(|| sync_backups_dir_with_env(&xdg));
            let detector = Arc::new(HostDetectEnv::new(
                service_paths.path_dirs.clone(),
                xdg.data_home()
                    .map(|d| d.join("flatpak").join("app"))
                    .into_iter()
                    .chain(std::iter::once(PathBuf::from(SYSTEM_FLATPAK_APP_DIR)))
                    .collect(),
            ));
            let reloader = Arc::new(HostReloadRunner::new());
            let tagged_dirs: Vec<(PathBuf, ManifestSource)> = service_paths
                .sync_dirs
                .iter()
                .map(|dir| (dir.clone(), classify_sync_dir_source(dir, &xdg)))
                .collect();
            SyncService::with_env_and_runners(
                xdg,
                tagged_dirs,
                sync_config_path.clone(),
                ledger_path,
                backups_dir,
                detector,
                reloader,
            )
        } else {
            SyncService::offline()
        };
        Self {
            theme_store,
            service_paths,
            keybinds_path,
            layouts_config_path: None,
            socket_path,
            shell_fonts,
            isolated_paths: true,
            sync_service,
            sync_config_path,
            cached_bar_hidden: Mutex::new(false),
            cached_stay_awake: Mutex::new(false),
        }
    }

    fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        let theme = self.theme_snapshot();
        let input = self.input_config_store().snapshot().config;
        SyncRuntimeInputs::from_theme_and_input(&theme, input)
    }

    fn try_sync_ipc(&self, command: SyncCommand) -> SyncIpcOutcome {
        match self.send_ipc(&ControlRequest::Sync { command }) {
            Ok(ControlResponse::Ok { data, .. }) => SyncIpcOutcome::Ok(data),
            Ok(ControlResponse::Err { message }) => {
                if message.contains("kylver-shell is not connected") {
                    SyncIpcOutcome::Unavailable
                } else {
                    SyncIpcOutcome::ShellError(message)
                }
            }
            Err(_) => SyncIpcOutcome::Unavailable,
        }
    }

    fn run_local_sync_if_active(&self, target: Option<&str>) -> Result<(), String> {
        let cfg = self.sync_service.config();
        if !cfg.enabled || !cfg.auto_sync_on_change {
            return Ok(());
        }
        if let Some(id) = target {
            let active = self
                .sync_service
                .status_snapshot()
                .targets
                .iter()
                .any(|t| t.id == id && t.active);
            if !active {
                return Ok(());
            }
        }
        let inputs = self.sync_runtime_inputs();
        self.sync_service
            .run(target, false, &inputs)
            .map(|_| ())
            .map_err(|err| format!("Sync failed: {err}"))
    }

    fn notify_shell_sync_reload(&self) {
        let _ = self.send_ipc(&ControlRequest::Sync {
            command: SyncCommand::Reload,
        });
    }

    fn input_config_store(&self) -> InputConfigStore {
        if !self.isolated_paths {
            return InputConfigStore::load_default();
        }
        let system_paths: Vec<PathBuf> = self
            .service_paths
            .system_shell_configs
            .iter()
            .filter_map(|p| p.parent().map(|dir| dir.join("input.toml")))
            .collect();
        let user_path = self
            .service_paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .map(|dir| dir.join("input.toml"));
        InputConfigStore::load_from_layers(system_paths, user_path)
    }

    fn autostart_dirs_isolated(&self) -> (PathBuf, Vec<PathBuf>) {
        let user_dir = self.config_root().join("autostart");
        let system_dirs: Vec<PathBuf> = self
            .service_paths
            .system_shell_configs
            .iter()
            .filter_map(|p| p.parent().map(|dir| dir.join("autostart")))
            .collect();
        (user_dir, system_dirs)
    }

    fn read_persisted_night_light_schedule(&self, target: &mut NightLightSettings) {
        let path = self.config_root().join("night_light.toml");
        let Ok(raw) = fs::read_to_string(&path) else {
            return;
        };
        let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
            return;
        };
        if let Some(enabled) = doc.get("enabled").and_then(toml::Value::as_bool) {
            target.enabled = enabled;
        }
        if let Some(temp) = doc
            .get("night_temp_k")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u32::try_from(v).ok())
        {
            target.target_night_kelvin = temp.clamp(1700, 6500);
        }
        if let Some(mins) = doc
            .get("transition_mins")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u16::try_from(v).ok())
        {
            target.transition_mins = mins.min(MAX_NIGHT_LIGHT_TRANSITION_MINS);
        }
        if let Some(mode_tbl) = doc.get("mode").and_then(toml::Value::as_table) {
            if let Some(kind) = mode_tbl.get("kind").and_then(toml::Value::as_str) {
                target.mode = kind.to_owned();
            }
            if let Some(start) = mode_tbl
                .get("start_minute")
                .and_then(toml::Value::as_integer)
                .and_then(|v| u16::try_from(v).ok())
            {
                target.start_minute = start % 1440;
            }
            if let Some(end) = mode_tbl
                .get("end_minute")
                .and_then(toml::Value::as_integer)
                .and_then(|v| u16::try_from(v).ok())
            {
                target.end_minute = end % 1440;
            }
            if let Some(lat) = mode_tbl
                .get("latitude_deg")
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64)))
                && lat.is_finite()
            {
                target.latitude_deg = Some(lat.clamp(-90.0, 90.0));
            }
            if let Some(lon) = mode_tbl
                .get("longitude_deg")
                .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64)))
                && lon.is_finite()
            {
                target.longitude_deg = Some(lon.clamp(-180.0, 180.0));
            }
        }
    }

    fn send_ipc(&self, req: &ControlRequest) -> Result<ControlResponse, String> {
        send_request(&self.socket_path, req).map_err(|err| err.to_string())
    }

    fn dispatch_shell_settings(
        &self,
        action: &str,
        args: Vec<String>,
    ) -> Result<Option<Value>, String> {
        let resp = self.send_ipc(&ControlRequest::ShellDispatch {
            target: "settings".to_owned(),
            action: action.to_owned(),
            args,
        })?;
        match resp {
            ControlResponse::Ok { data, .. } => Ok(data),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn load_keybind_overrides(&self) -> KeybindOverrides {
        self.keybinds_path
            .as_deref()
            .and_then(|p| KeybindOverrides::load_from_path(p).ok())
            .unwrap_or_default()
    }

    fn save_keybind_overrides(&self, overrides: &KeybindOverrides) -> Result<(), String> {
        let Some(path) = self.keybinds_path.as_deref() else {
            return Err("Could not determine keybinds.toml path".to_owned());
        };
        overrides
            .save_atomic(path)
            .map_err(|err| format!("Failed to save keybinds.toml: {err}"))
    }

    fn query_compositor_status(&self) -> Option<CompositorSnapshot> {
        let Ok(ControlResponse::Ok {
            data: Some(value), ..
        }) = self.send_ipc(&ControlRequest::Status)
        else {
            return None;
        };
        serde_json::from_value(value).ok()
    }

    fn config_root(&self) -> PathBuf {
        self.service_paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(kylver_config_dir)
            .unwrap_or_else(|| PathBuf::from(".config/kylver"))
    }

    fn find_bundled_subdir(sub: &str, name: &str) -> PathBuf {
        let env = XdgEnv::from_env();
        let env_var = match sub {
            "extensions" => Some("KYLVER_EXTENSIONS_DIR"),
            "layouts" => Some("KYLVER_LAYOUTS_DIR"),
            "decorations" => Some("KYLVER_DECORATIONS_DIR"),
            "workflows" => Some("KYLVER_WORKFLOWS_DIR"),
            _ => None,
        };
        let env_override = env_var
            .and_then(std::env::var_os)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::find_bundled_subdir_with(&env, env_override.as_deref(), sub, name)
    }

    /// Resolves a bundled plugin/asset subdirectory `<sub_root>/<name>` across `env_override`,
    /// [`kylver_data_dirs`] (highest data priority first: `$XDG_DATA_HOME`, prefix share,
    /// `$XDG_DATA_DIRS`), and development checkout fallbacks (`<cwd>/<sub>`, `<exe_dir>/../../<sub>`).
    #[must_use]
    pub fn find_bundled_subdir_with(
        env: &XdgEnv,
        env_override: Option<&Path>,
        sub: &str,
        name: &str,
    ) -> PathBuf {
        let mut candidates = Vec::new();
        if let Some(dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
            candidates.push(dir.join(name));
        }
        let data_dirs = kylver_data_dirs(env, sub);
        for root in data_dirs.iter().rev() {
            let candidate = root.join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(cwd) = env.cwd.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let candidate = cwd.join(sub).join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(exe_dir) = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty()) {
            let candidate = exe_dir.join("../..").join(sub).join(name);
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        if let Some(existing) = candidates.into_iter().find(|path| path.is_dir()) {
            return existing;
        }
        data_dirs
            .into_iter()
            .next()
            .unwrap_or_else(|| PathBuf::from("/usr/share/kylver").join(sub))
            .join(name)
    }
}

impl KylverSettingsHost for LiveSettingsHost {
    fn theme_snapshot(&self) -> ThemeSnapshot {
        (*self.theme_store.reload()).clone()
    }

    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry> {
        self.theme_store
            .available_theme_catalog()
            .into_iter()
            .map(ThemeCatalogEntry::from)
            .collect()
    }

    fn set_theme_preset(&self, slug: &str) -> Result<(), String> {
        self.theme_store
            .persist_user_preset(slug)
            .map_err(|err| format!("Failed to persist theme preset `{slug}`: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: slug.to_owned(),
            },
        });
        Ok(())
    }

    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String> {
        self.theme_store
            .persist_user_override(patch)
            .map_err(|err| format!("Failed to save theme override: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        Ok(())
    }

    fn reset_theme_overrides(&self) -> Result<(), String> {
        self.theme_store
            .reset_user_overrides()
            .map_err(|err| format!("Failed to reset theme overrides: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        Ok(())
    }

    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String> {
        let snap = self.theme_snapshot();
        if let Some(path) = snap.tokens.wallpaper.as_deref() {
            self.theme_store
                .persist_user_wallpaper(&snap.active_preset, Some(path), Some(fit))
                .map_err(|err| format!("Failed to save wallpaper fit: {err}"))?;
            let _ = self.send_ipc(&ControlRequest::Wallpaper {
                command: WallpaperCommand::Set {
                    path: path.to_owned(),
                    fit: Some(fit.as_str().to_owned()),
                },
            });
        } else {
            self.patch_theme(&ThemeOverride {
                wallpaper_fit: Some(fit),
                ..ThemeOverride::default()
            })?;
        }
        let _ = self.theme_store.reload();
        Ok(())
    }

    fn clear_wallpaper(&self) -> Result<(), String> {
        let snap = self.theme_snapshot();
        self.theme_store
            .persist_user_wallpaper(&snap.active_preset, None, None)
            .map_err(|err| format!("Failed to clear wallpaper: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Clear,
        });
        Ok(())
    }

    fn open_wallpaper_picker(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Wallpaper {
            command: WallpaperCommand::Picker,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn shell_config(&self) -> ShellConfig {
        let layers = self.service_paths.shell_config_layers();
        if layers.is_empty() {
            ShellConfig::default()
        } else {
            ShellConfig::load_layered(&layers).unwrap_or_default()
        }
    }

    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String> {
        let Some(path) = self.service_paths.shell_config.as_deref() else {
            return Err("Could not determine shell.toml path".to_owned());
        };
        cfg.save_atomic(path)
            .map_err(|err| format!("Failed to save shell.toml: {err}"))?;
        let _ = self.send_ipc(&ControlRequest::ShellReload);
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        let store = self
            .service_paths
            .pins
            .as_deref()
            .map(PinStore::load_or_default)
            .unwrap_or_default();
        let mut out = Vec::new();
        for entry in store.entries() {
            match entry {
                PinEntry::Item { id, label } => {
                    let display = label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format_pin_label(id));
                    out.push(PinnedItemSummary {
                        id: id.clone(),
                        label: display,
                    });
                }
                PinEntry::Folder { name, items, .. } => {
                    for child in items {
                        let display = child
                            .label
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| {
                                format!("{} / {}", name, format_pin_label(&child.id))
                            });
                        out.push(PinnedItemSummary {
                            id: child.id.clone(),
                            label: display,
                        });
                    }
                }
            }
        }
        out
    }

    fn unpin_item(&self, id: &str) -> Result<(), String> {
        let Some(path) = self.service_paths.pins.as_deref() else {
            return Err("Could not determine pins.toml path".to_owned());
        };
        let mut store = PinStore::load_or_default(path);
        if store.unpin(id) {
            store
                .save(path)
                .map_err(|err| format!("Failed to save pins.toml: {err}"))?;
            let _ = self.send_ipc(&ControlRequest::Launcher {
                action: LauncherAction::Refresh,
                route: None,
                item_id: None,
            });
        }
        Ok(())
    }

    fn reload_launcher(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Launcher {
            action: LauncherAction::Refresh,
            route: None,
            item_id: None,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn set_bar_visible(&self, visible: bool) -> Result<(), String> {
        let action = if visible {
            BarAction::Show
        } else {
            BarAction::Hide
        };
        match self.send_ipc(&ControlRequest::Bar { action })? {
            ControlResponse::Ok { .. } => {
                if let Ok(mut guard) = self.cached_bar_hidden.lock() {
                    *guard = !visible;
                }
                Ok(())
            }
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn list_decorations(&self) -> Vec<DecorationPackSummary> {
        let cfg_root = self.config_root();
        let user_deco_root = cfg_root.join("decorations");

        let mut ids: Vec<String> = Vec::new();
        if let Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::List,
        }) && let Some(arr) = val
            .as_array()
            .or_else(|| val.get("packs").and_then(Value::as_array))
            .or_else(|| val.get("decorations").and_then(Value::as_array))
        {
            for item in arr {
                if let Some(id) = item
                    .as_str()
                    .or_else(|| item.get("id").and_then(Value::as_str))
                    && !ids.iter().any(|existing| existing == id)
                {
                    ids.push(id.to_owned());
                }
            }
        }

        for builtin in [DEFAULT_DECORATION_ID, "kylver.neon", "kylver.minimal"] {
            if !ids.iter().any(|existing| existing == builtin) {
                ids.push(builtin.to_owned());
            }
        }

        for data_deco_root in kylver_data_dirs(&XdgEnv::from_env(), "decorations") {
            if let Ok(entries) = fs::read_dir(&data_deco_root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir()
                        && (path.join("manifest.toml").is_file()
                            || path.join("decoration.luau").is_file())
                        && let Some(dir_name) = entry.file_name().to_str()
                        && !ids.iter().any(|existing| {
                            existing == dir_name
                                || existing.strip_prefix("kylver.") == Some(dir_name)
                        })
                    {
                        ids.push(dir_name.to_owned());
                    }
                }
            }
        }

        if let Ok(entries) = fs::read_dir(&user_deco_root) {
            for entry in entries.flatten() {
                if entry.path().is_dir()
                    && let Some(dir_name) = entry.file_name().to_str()
                    && !ids.iter().any(|existing| existing == dir_name)
                {
                    ids.push(dir_name.to_owned());
                }
            }
        }

        ids.into_iter()
            .map(|id| {
                let dir_slug = id.strip_prefix("kylver.").unwrap_or(&id);
                let user_dir = user_deco_root.join(dir_slug);
                let is_custom = user_dir.join("decoration.luau").is_file();
                let bundled_dir = Self::find_bundled_subdir("decorations", dir_slug);
                let target = if is_custom || !bundled_dir.is_dir() {
                    EditorTarget::File(user_dir.join("decoration.luau"))
                } else {
                    EditorTarget::BundledPlugin {
                        bundled_dir,
                        user_dir,
                        entry_file: "decoration.luau".to_owned(),
                    }
                };
                DecorationPackSummary {
                    name: format_theme_display_name(dir_slug),
                    id,
                    is_custom,
                    editor_target: target,
                }
            })
            .collect()
    }

    fn set_decoration(&self, id: &str) -> Result<(), String> {
        self.theme_store
            .persist_user_decoration(id)
            .map_err(|err| format!("Failed to persist decoration pack `{id}`: {err}"))?;
        let _ = self.theme_store.reload();
        let _ = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Set { id: id.to_owned() },
        });
        Ok(())
    }

    fn reload_decorations(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn set_layout(&self, id: &str) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::LayoutSet { id: id.to_owned() })? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn keybinds(&self) -> Vec<KeybindEntry> {
        resolve_keybind_entries(&self.load_keybind_overrides())
    }

    fn resize_step_px(&self) -> i32 {
        self.load_keybind_overrides()
            .resize_step_px
            .unwrap_or(DEFAULT_RESIZE_STEP_PX)
    }

    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy {
        self.load_keybind_overrides().lockscreen
    }

    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String> {
        let parsed = validate_chord(chord).map_err(|err| err.to_string())?;
        let canonical = format_key_chord(&parsed);
        let mut overrides = self.load_keybind_overrides();
        overrides.bindings.insert(id.to_owned(), canonical);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reset_keybind(&self, id: &str) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.bindings.remove(id);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn set_resize_step_px(&self, px: i32) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.resize_step_px = Some(px);
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String> {
        let mut overrides = self.load_keybind_overrides();
        overrides.lockscreen = policy;
        self.save_keybind_overrides(&overrides)?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reset_all_keybinds(&self) -> Result<(), String> {
        self.save_keybind_overrides(&KeybindOverrides::default())?;
        let _ = self.reload_workflows();
        Ok(())
    }

    fn reload_workflows(&self) -> Result<(), String> {
        match self.send_ipc(&ControlRequest::WorkflowReload)? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        if let Ok(Some(data)) = self.dispatch_shell_settings("list-extensions", Vec::new())
            && let Some(parsed) = parse_shell_extensions_payload(&data, &self.config_root())
        {
            return parsed;
        }
        // Fallback: synthesize lightweight descriptors from shell.toml so the Bar zone builder
        // stays useful even if `kylver-shell` IPC is offline.
        let cfg = self.shell_config();
        let layout = cfg.bar.layout.unwrap_or_else(default_bar_layout);
        let mut ids = Vec::new();
        for zone in kylver_services::BarZone::ALL {
            for id in layout.zone(zone) {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        ids.into_iter()
            .map(|id| {
                let enabled = !cfg.extensions.is_disabled(&id);
                let short = id.strip_prefix("kylver.").unwrap_or(&id);
                ExtensionSettingsDescriptor {
                    name: format_theme_display_name(short),
                    version: "0.1.0".to_owned(),
                    description: "Kylver shell extension".to_owned(),
                    enabled,
                    is_bar_widget: true,
                    health: if enabled {
                        ExtensionHealth::Active
                    } else {
                        ExtensionHealth::Disabled
                    },
                    settings_schema: Vec::new(),
                    values: cfg.extensions.extension_settings_json(&id),
                    bundled_dir: Some(Self::find_bundled_subdir("extensions", &id)),
                    user_dir: Some(self.config_root().join("extensions").join(&id)),
                    entry_file: "init.luau".to_owned(),
                    id,
                }
            })
            .collect()
    }

    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut cfg = self.shell_config();
        cfg.extensions.set_disabled(id, !enabled);
        self.save_shell_config(&cfg)?;
        let _ = self.dispatch_shell_settings(
            "set-extension-enabled",
            vec![id.to_owned(), enabled.to_string()],
        );
        Ok(())
    }

    fn reload_extension(&self, id: &str) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("reload-extension", vec![id.to_owned()])?;
        Ok(())
    }

    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        let mut cfg = self.shell_config();
        let _ = cfg.extensions.set_extension_setting(id, key, value.clone());
        self.save_shell_config(&cfg)?;
        let encoded = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
        let _ = self.dispatch_shell_settings(
            "update-extension-setting",
            vec![id.to_owned(), key.to_owned(), encoded],
        );
        Ok(())
    }

    fn notifications_status(&self) -> NotificationsRuntimeStatus {
        if let Ok(Some(data)) = self.dispatch_shell_settings("notifications-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<NotificationsRuntimeStatus>(data)
        {
            return parsed;
        }
        NotificationsRuntimeStatus::default()
    }

    fn set_dnd(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("set-dnd", vec![enabled.to_string()])?;
        Ok(())
    }

    fn send_test_notification(&self) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("send-test-notification", Vec::new())?;
        Ok(())
    }

    fn set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("set-stay-awake", vec![enabled.to_string()])?;
        if let Ok(mut guard) = self.cached_stay_awake.lock() {
            *guard = enabled;
        }
        Ok(())
    }

    fn luau_configs(&self) -> Vec<LuauConfigEntry> {
        let cfg_root = self.config_root();
        let mut entries = Vec::new();

        // Keybinds workflow
        let user_wf = cfg_root.join("workflows/keybinds");
        let wf_custom = user_wf.join("keybinds.luau").is_file();
        entries.push(LuauConfigEntry {
            id: "kylver.keybinds".to_owned(),
            name: "Keybinds Workflow".to_owned(),
            kind: "workflow".to_owned(),
            is_user_override: wf_custom,
            target: EditorTarget::BundledPlugin {
                bundled_dir: Self::find_bundled_subdir("workflows", "keybinds"),
                user_dir: user_wf,
                entry_file: "keybinds.luau".to_owned(),
            },
        });

        // Bundled layouts
        for slug in ["master", "dwindle", "scroll", "floating"] {
            let user_dir = cfg_root.join("layouts").join(slug);
            let is_override = user_dir.join("layout.luau").is_file();
            entries.push(LuauConfigEntry {
                id: format!("kylver.{slug}"),
                name: format_theme_display_name(slug),
                kind: "layout".to_owned(),
                is_user_override: is_override,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: Self::find_bundled_subdir("layouts", slug),
                    user_dir,
                    entry_file: "layout.luau".to_owned(),
                },
            });
        }

        // Decorations
        for deco in self.list_decorations() {
            entries.push(LuauConfigEntry {
                id: deco.id,
                name: deco.name,
                kind: "decoration".to_owned(),
                is_user_override: deco.is_custom,
                target: deco.editor_target,
            });
        }

        entries
    }

    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String> {
        let configured = self.shell_config().general.editor;
        let outcome = services_open_in_editor(target, configured.as_deref())
            .map_err(|err| format!("Could not open editor: {err}"))?;
        if outcome.created_user_copy {
            Ok(format!(
                "Created user override at {} (opened in {})",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        } else {
            Ok(format!(
                "Opened {} in {}",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        }
    }

    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String> {
        let user_dir = user_themes_dir().unwrap_or_else(|| self.config_root().join("themes"));
        let (dest, created) = copy_theme_file_on_edit(source_path, &user_dir)?;
        let configured = self.shell_config().general.editor;
        let outcome = services_open_in_editor(&EditorTarget::File(dest), configured.as_deref())
            .map_err(|err| format!("Could not open editor: {err}"))?;
        if created {
            Ok(format!(
                "Created user theme override at {} (opened in {})",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        } else {
            Ok(format!(
                "Opened {} in {}",
                outcome.path.display(),
                outcome.editor.display_name
            ))
        }
    }

    fn diagnostics(&self) -> SettingsDiagnostics {
        let snap = self.theme_snapshot();
        let cfg = self.shell_config();
        let comp = self.query_compositor_status();
        let notifications_status = self.notifications_status();

        let bar_hidden = self
            .dispatch_shell_settings("bar-state", Vec::new())
            .ok()
            .flatten()
            .and_then(|v| v.get("hidden").and_then(Value::as_bool))
            .unwrap_or_else(|| self.cached_bar_hidden.lock().map(|g| *g).unwrap_or(false));

        let stay_awake = self
            .dispatch_shell_settings("idle-status", Vec::new())
            .ok()
            .flatten()
            .and_then(|v| {
                v.get("stay_awake")
                    .or_else(|| v.get("stayAwake"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or_else(|| self.cached_stay_awake.lock().map(|g| *g).unwrap_or(false));

        let config_dir = self.config_root();
        let theme_path = self
            .service_paths
            .user_theme
            .clone()
            .or_else(user_theme_path)
            .unwrap_or_else(|| config_dir.join("theme.toml"));
        let themes_dir = user_themes_dir().unwrap_or_else(|| config_dir.join("themes"));
        let shell_config_path = self
            .service_paths
            .shell_config
            .clone()
            .unwrap_or_else(|| config_dir.join("shell.toml"));
        let keybinds_path = self
            .keybinds_path
            .clone()
            .unwrap_or_else(|| config_dir.join("keybinds.toml"));
        let layouts_config_path = self
            .layouts_config_path
            .clone()
            .unwrap_or_else(|| config_dir.join("layouts.toml"));
        let pins_path = self
            .service_paths
            .pins
            .clone()
            .unwrap_or_else(|| config_dir.join("pins.toml"));

        let (compositor_connected, active_layout, available_layouts) = match comp {
            Some(status) => (true, status.active_layout, status.available_layouts),
            None => (
                false,
                "kylver.master".to_owned(),
                vec![
                    "kylver.master".to_owned(),
                    "kylver.dwindle".to_owned(),
                    "kylver.scroll".to_owned(),
                    "kylver.floating".to_owned(),
                ],
            ),
        };

        let sync_config_path = self
            .sync_config_path
            .clone()
            .unwrap_or_else(|| config_dir.join("sync.toml"));
        let sync_dir = config_dir.join("sync");

        SettingsDiagnostics {
            compositor_connected,
            socket_path: self.socket_path.display().to_string(),
            active_layout,
            available_layouts,
            active_decoration: snap.tokens.decoration.clone(),
            bar_hidden,
            stay_awake,
            portal_is_light: snap.tokens.is_light,
            portal_accent_hex: snap.tokens.surface.accent.to_hex_rgb(),
            detected_editor: detect_editor_display_name(cfg.general.editor.as_deref()),
            notifications_status,
            workflows_dir: config_dir.join("workflows"),
            layouts_dir: config_dir.join("layouts"),
            decorations_dir: config_dir.join("decorations"),
            extensions_dir: config_dir.join("extensions"),
            sync_config_path,
            sync_dir,
            config_dir,
            theme_path,
            themes_dir,
            shell_config_path,
            keybinds_path,
            layouts_config_path,
            pins_path,
        }
    }

    fn reload_all(&self) -> Result<(), String> {
        let _ = self.theme_store.reload();
        let _ = self.sync_reload_plugins();
        let _ = self.send_ipc(&ControlRequest::Theme {
            command: ThemeCommand::Reload,
        });
        let _ = self.send_ipc(&ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        });
        let _ = self.send_ipc(&ControlRequest::WorkflowReload);
        let _ = self.send_ipc(&ControlRequest::ShellReload);
        Ok(())
    }

    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String> {
        match scope {
            Some("appearance") => self.reset_theme_overrides(),
            Some("bar") => {
                let mut cfg = self.shell_config();
                cfg.bar = kylver_services::BarConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("launcher") => {
                let mut cfg = self.shell_config();
                cfg.launcher = kylver_services::LauncherConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("notifications") => {
                let mut cfg = self.shell_config();
                cfg.notifications = kylver_services::NotificationsConfig::default();
                self.save_shell_config(&cfg)
            }
            Some("keybinds") => self.reset_all_keybinds(),
            None => {
                self.reset_theme_overrides()?;
                self.save_shell_config(&ShellConfig::default())?;
                self.reset_all_keybinds()?;
                if let Some(path) = self.layouts_config_path.as_deref() {
                    WorkspaceLayoutConfig::default()
                        .save_atomic(path)
                        .map_err(|err| format!("Failed to reset layouts.toml: {err}"))?;
                }
                Ok(())
            }
            Some(other) => Err(format!("Unknown reset scope `{other}`")),
        }
    }

    fn focus_settings_window(&self) -> Result<(), String> {
        if let Some(status) = self.query_compositor_status()
            && let Some(win) = status
                .windows
                .iter()
                .find(|w| !w.stashed && w.app_id == crate::APP_ID)
        {
            let _ = self.send_ipc(&ControlRequest::WindowFocus { id: win.id });
        }
        Ok(())
    }

    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)> {
        let fonts = self.shell_fonts?;
        let families = kylver_kit::Families::new(
            sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY),
            mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY),
        );
        Some(fonts.families_for_look(&families))
    }

    // ── Input ─────────────────────────────────────────────────────────────────

    fn load_input_config(&self) -> InputConfigSnapshot {
        let store = self.input_config_store();
        let config = store.snapshot().config;
        let available_cursor_themes = if self.isolated_paths {
            discover_cursor_themes_in(&self.service_paths.icon_dirs)
        } else {
            discover_cursor_themes()
        };

        let mut active_layout_index = 0;
        let mut connected_devices = Vec::new();
        if let Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) = self.send_ipc(&ControlRequest::Input {
            command: InputCommand::Status,
        }) && let Ok(input_snap) = serde_json::from_value::<InputSnapshot>(val)
        {
            active_layout_index = input_snap.keyboard.active_index;
            connected_devices = input_snap.devices;
        } else if let Some(status) = self.query_compositor_status() {
            active_layout_index = status.input.keyboard.active_index;
            connected_devices = status.input.devices;
        }

        InputConfigSnapshot {
            config,
            available_cursor_themes,
            active_layout_index,
            connected_devices,
        }
    }

    fn save_input_config(&self, config: &InputConfig) -> Result<(), String> {
        let normalized = config.clone().normalized();
        let store = self.input_config_store();
        let Some(user_path) = store.user_path().map(Path::to_path_buf) else {
            return Err("Could not determine input.toml path".to_owned());
        };
        let toml_body = normalized
            .to_toml_string_pretty()
            .map_err(|err| format!("Failed to serialize input.toml: {err}"))?;
        write_file_atomic(&user_path, toml_body.as_bytes())
            .map_err(|err| format!("Failed to save input.toml: {err}"))?;
        let _ = self.send_ipc(&ControlRequest::Input {
            command: InputCommand::Reload,
        });
        Ok(())
    }

    // ── Displays, Backlight, DDC/CI & Night Light ─────────────────────────────

    fn load_displays(&self) -> DisplaysSnapshot {
        let outputs = if let Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) = self.send_ipc(&ControlRequest::Monitor {
            command: MonitorCommand::List,
        }) && let Ok(list) = serde_json::from_value::<Vec<OutputSummary>>(val)
        {
            list
        } else {
            self.query_compositor_status()
                .map(|status| status.outputs)
                .unwrap_or_default()
        };

        let mut night_light = NightLightSettings::default();
        self.read_persisted_night_light_schedule(&mut night_light);
        if let Ok(ControlResponse::Ok {
            data: Some(val), ..
        }) = self.send_ipc(&ControlRequest::NightLight {
            command: NightLightCommand::Get,
        }) && let Ok(live) = serde_json::from_value::<NightLightSnapshot>(val)
        {
            night_light.enabled = live.enabled;
            night_light.active = live.active;
            if !live.mode.is_empty() {
                night_light.mode = live.mode;
            }
            night_light.effective_kelvin = live.effective_kelvin;
            night_light.target_night_kelvin = live.target_night_kelvin;
            night_light.hardware_ctm_active = live.hardware_ctm_active;
            night_light.yielded_outputs = live.yielded_outputs;
        }

        let mut backlight = if self.isolated_paths {
            BacklightStatus::default()
        } else {
            read_backlight_status()
        };
        let mut ddc_brightness = BTreeMap::new();
        if let Ok(Some(val)) = self.dispatch_shell_settings("monitors-brightness", Vec::new())
            && let Ok(map) = serde_json::from_value::<BTreeMap<String, DisplayBrightnessInfo>>(val)
        {
            for (connector, info) in map {
                if !info.available {
                    continue;
                }
                match info.backend {
                    BrightnessBackend::DdcCi { .. } => {
                        ddc_brightness.insert(connector, info.percent);
                    }
                    BrightnessBackend::Sysfs { device } if !backlight.available => {
                        backlight = BacklightStatus {
                            available: true,
                            percent: info.percent,
                            device: Some(device),
                        };
                    }
                    BrightnessBackend::Sysfs { .. } | BrightnessBackend::Unavailable => {}
                }
            }
        }

        DisplaysSnapshot {
            outputs,
            night_light,
            backlight,
            ddc_brightness,
        }
    }

    fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String> {
        match self.send_ipc(&ControlRequest::Monitor { command })? {
            ControlResponse::Ok {
                data: Some(val), ..
            } => serde_json::from_value::<OutputSummary>(val)
                .map_err(|err| format!("Invalid monitor summary payload: {err}")),
            ControlResponse::Ok { data: None, .. } => {
                Err("Compositor returned no monitor summary payload".to_owned())
            }
            ControlResponse::Err { message } => Err(message),
        }
    }

    fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String> {
        let commands = order_display_layout_commands(outputs)?;
        for cmd in commands {
            let _ = self.apply_monitor_command(cmd)?;
        }
        Ok(())
    }

    fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
        let clamped = percent.clamp(1, 100);
        if self.isolated_paths {
            return Err("Backlight control is unavailable in isolated test paths".to_owned());
        }
        set_backlight_percent(clamped)
    }

    fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String> {
        let trimmed = connector.trim();
        if trimmed.is_empty() {
            return Err("Display connector name must not be empty".to_owned());
        }
        let clamped = percent.min(100);
        let data = self.dispatch_shell_settings(
            "monitor-set-brightness",
            vec![trimmed.to_owned(), clamped.to_string()],
        )?;
        if let Some(val) = data
            && let Ok(info) = serde_json::from_value::<DisplayBrightnessInfo>(val)
        {
            return Ok(info.percent);
        }
        Ok(clamped)
    }

    fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String> {
        let start_minute = settings.start_minute % 1440;
        let end_minute = settings.end_minute % 1440;
        let latitude_deg = settings
            .latitude_deg
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-90.0, 90.0));
        let longitude_deg = settings
            .longitude_deg
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-180.0, 180.0));
        let transition_mins = settings
            .transition_mins
            .min(MAX_NIGHT_LIGHT_TRANSITION_MINS);

        let commands = build_night_light_commands(settings);
        let mut out = settings.clone();
        for command in commands {
            match self.send_ipc(&ControlRequest::NightLight { command })? {
                ControlResponse::Ok {
                    data: Some(val), ..
                } => {
                    if let Ok(snap) = serde_json::from_value::<NightLightSnapshot>(val) {
                        out = NightLightSettings::from(snap);
                    }
                }
                ControlResponse::Ok { data: None, .. } => {}
                ControlResponse::Err { message } => return Err(message),
            }
        }
        out.start_minute = start_minute;
        out.end_minute = end_minute;
        out.latitude_deg = latitude_deg;
        out.longitude_deg = longitude_deg;
        out.transition_mins = transition_mins;
        Ok(out)
    }

    // ── Network ───────────────────────────────────────────────────────────────

    fn load_network(&self) -> NetworkSettingsSnapshot {
        if let Ok(Some(data)) = self.dispatch_shell_settings("network-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<NetworkSettingsSnapshot>(data)
        {
            return parsed;
        }
        NetworkSettingsSnapshot::default()
    }

    fn network_set_wifi(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("network-set-wifi", vec![enabled.to_string()])?;
        Ok(())
    }

    fn network_scan(&self) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("network-scan", Vec::new())?;
        Ok(())
    }

    fn network_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<(), String> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err("Wi-Fi SSID must not be empty".to_owned());
        }
        let mut args = vec![trimmed.to_owned()];
        if let Some(secret) = passphrase.filter(|s| !s.is_empty()) {
            args.push(secret.to_owned());
        }
        let _ = self.dispatch_shell_settings("network-connect", args)?;
        Ok(())
    }

    fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String> {
        let args = iface
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();
        let _ = self.dispatch_shell_settings("network-disconnect", args)?;
        Ok(())
    }

    fn network_forget(&self, ssid: &str) -> Result<(), String> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err("Wi-Fi SSID must not be empty".to_owned());
        }
        let _ = self.dispatch_shell_settings("network-forget", vec![trimmed.to_owned()])?;
        Ok(())
    }

    fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String> {
        let trimmed = uuid.trim();
        if trimmed.is_empty() {
            return Err("Network profile UUID must not be empty".to_owned());
        }
        let _ = self.dispatch_shell_settings(
            "network-set-autoconnect",
            vec![trimmed.to_owned(), autoconnect.to_string()],
        )?;
        Ok(())
    }

    fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String> {
        let trimmed = uuid.trim();
        if trimmed.is_empty() {
            return Err("VPN profile UUID must not be empty".to_owned());
        }
        let _ = self.dispatch_shell_settings(
            "network-vpn-toggle",
            vec![trimmed.to_owned(), active.to_string()],
        )?;
        Ok(())
    }

    // ── Bluetooth ─────────────────────────────────────────────────────────────

    fn load_bluetooth(&self) -> BluetoothSnapshot {
        if let Ok(Some(data)) = self.dispatch_shell_settings("bluetooth-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<BluetoothSnapshot>(data)
        {
            return parsed;
        }
        BluetoothSnapshot::default()
    }

    fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("bluetooth-set-powered", vec![powered.to_string()])?;
        Ok(())
    }

    fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings(
            "bluetooth-set-discoverable",
            vec![discoverable.to_string()],
        )?;
        Ok(())
    }

    fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String> {
        let _ =
            self.dispatch_shell_settings("bluetooth-set-discovery", vec![discovering.to_string()])?;
        Ok(())
    }

    fn bluetooth_connect(&self, address: &str) -> Result<(), String> {
        let addr = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let _ = self.dispatch_shell_settings("bluetooth-connect", vec![addr])?;
        Ok(())
    }

    fn bluetooth_disconnect(&self, address: &str) -> Result<(), String> {
        let addr = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let _ = self.dispatch_shell_settings("bluetooth-disconnect", vec![addr])?;
        Ok(())
    }

    fn bluetooth_pair(&self, address: &str) -> Result<(), String> {
        let addr = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let _ = self.dispatch_shell_settings("bluetooth-pair", vec![addr])?;
        Ok(())
    }

    fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String> {
        let addr = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let _ = self.dispatch_shell_settings("bluetooth-trust", vec![addr, trusted.to_string()])?;
        Ok(())
    }

    fn bluetooth_remove(&self, address: &str) -> Result<(), String> {
        let addr = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let _ = self.dispatch_shell_settings("bluetooth-remove", vec![addr])?;
        Ok(())
    }

    // ── Audio ─────────────────────────────────────────────────────────────────

    fn load_audio(&self) -> PipeWireSnapshot {
        if let Ok(Some(data)) = self.dispatch_shell_settings("audio-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<PipeWireSnapshot>(data)
        {
            return parsed;
        }
        PipeWireSnapshot::default()
    }

    fn audio_set_default_sink(&self, id: u32) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("audio-set-default-sink", vec![id.to_string()])?;
        Ok(())
    }

    fn audio_set_default_source(&self, id: u32) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("audio-set-default-source", vec![id.to_string()])?;
        Ok(())
    }

    fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("Audio volume must be finite".to_owned());
        }
        let clamped = clamp_volume(volume);
        let _ = self.dispatch_shell_settings(
            "audio-set-volume",
            vec![id.to_string(), format!("{clamped:.4}")],
        )?;
        Ok(())
    }

    fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        let _ = self
            .dispatch_shell_settings("audio-set-muted", vec![id.to_string(), muted.to_string()])?;
        Ok(())
    }

    fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("Audio stream volume must be finite".to_owned());
        }
        let clamped = clamp_volume(volume);
        let _ = self.dispatch_shell_settings(
            "audio-set-stream-volume",
            vec![id.to_string(), format!("{clamped:.4}")],
        )?;
        Ok(())
    }

    fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings(
            "audio-set-stream-muted",
            vec![id.to_string(), muted.to_string()],
        )?;
        Ok(())
    }

    fn audio_test_sound(&self) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("audio-test-sound", Vec::new())?;
        Ok(())
    }

    // ── Power & Idle ──────────────────────────────────────────────────────────

    fn load_power_lock(&self) -> PowerLockSnapshot {
        if let Ok(Some(data)) = self.dispatch_shell_settings("power-status", Vec::new())
            && let Ok(parsed) = serde_json::from_value::<PowerLockSnapshot>(data)
        {
            return parsed;
        }
        PowerLockSnapshot {
            stay_awake: self.cached_stay_awake.lock().map(|g| *g).unwrap_or(false),
            ..PowerLockSnapshot::default()
        }
    }

    fn power_set_profile(&self, profile: &str) -> Result<(), String> {
        let trimmed = profile.trim();
        if trimmed.is_empty() {
            return Err("Power profile must not be empty".to_owned());
        }
        let _ = self.dispatch_shell_settings("power-set-profile", vec![trimmed.to_owned()])?;
        Ok(())
    }

    fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String> {
        let clamped = pct.clamp(MIN_CHARGE_LIMIT_PERCENT, MAX_CHARGE_LIMIT_PERCENT);
        let _ = self.dispatch_shell_settings(
            "power-set-charge-limit",
            vec![enabled.to_string(), clamped.to_string()],
        )?;
        Ok(())
    }

    fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        let _ = self.dispatch_shell_settings("power-set-stay-awake", vec![enabled.to_string()])?;
        if let Ok(mut guard) = self.cached_stay_awake.lock() {
            *guard = enabled;
        }
        Ok(())
    }

    // ── XDG Autostart Applications ────────────────────────────────────────────

    fn list_autostart(&self) -> Vec<AutostartEntry> {
        if self.isolated_paths {
            let (user_dir, system_dirs) = self.autostart_dirs_isolated();
            list_autostart_entries_in(&user_dir, &system_dirs)
        } else {
            list_autostart_entries()
        }
    }

    fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String> {
        let res = if self.isolated_paths {
            let (user_dir, system_dirs) = self.autostart_dirs_isolated();
            set_autostart_enabled_in(&user_dir, &system_dirs, id, enabled)
        } else {
            set_autostart_enabled(id, enabled)
        };
        res.map_err(|err| err.to_string())
    }

    fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String> {
        let res = if self.isolated_paths {
            let (user_dir, _) = self.autostart_dirs_isolated();
            create_autostart_entry_in(&user_dir, spec)
        } else {
            create_autostart_entry(spec)
        };
        res.map_err(|err| err.to_string())
    }

    fn remove_autostart(&self, id: &str) -> Result<(), String> {
        let res = if self.isolated_paths {
            let (user_dir, system_dirs) = self.autostart_dirs_isolated();
            remove_autostart_entry_in(&user_dir, &system_dirs, id)
        } else {
            remove_autostart_entry(id)
        };
        res.map_err(|err| err.to_string())
    }

    // ── Launcher Command Runner ───────────────────────────────────────────────

    fn clear_command_history(&self) -> Result<(), String> {
        match self.dispatch_shell_settings("clear-command-history", Vec::new()) {
            Ok(_) => Ok(()),
            Err(ipc_err) => {
                if let Some(path) = self.service_paths.command_history.as_deref() {
                    let mut store = CommandHistoryStore::default();
                    store
                        .clear_and_save_to_path(path)
                        .map_err(|err| format!("Failed to clear command history: {err}"))?;
                    Ok(())
                } else {
                    Err(ipc_err)
                }
            }
        }
    }

    // ── External App Sync ─────────────────────────────────────────────────────

    fn sync_status(&self) -> SyncStatusSnapshot {
        if let SyncIpcOutcome::Ok(Some(data)) = self.try_sync_ipc(SyncCommand::Status)
            && let Ok(snapshot) = serde_json::from_value::<SyncStatusSnapshot>(data)
        {
            return snapshot;
        }
        let _ = self.sync_service.reload_config();
        self.sync_service.status_snapshot()
    }

    fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        let _ = self.sync_service.reload_config();
        let mut descriptors = self.sync_service.plugin_descriptors();
        if let SyncIpcOutcome::Ok(Some(data)) = self.try_sync_ipc(SyncCommand::Status)
            && let Ok(snapshot) = serde_json::from_value::<SyncStatusSnapshot>(data)
        {
            for desc in &mut descriptors {
                if let Some(live) = snapshot.targets.iter().find(|t| t.id == desc.id) {
                    desc.mode = live.mode;
                    desc.tone_override = live.tone_override;
                    desc.effective_tone = live.effective_tone;
                    desc.detected = live.detected;
                    desc.active = live.active;
                    desc.status = live.status;
                    desc.last_run_unix = live.last_run_unix;
                    desc.last_error.clone_from(&live.last_error);
                    desc.conflict_paths.clone_from(&live.conflict_paths);
                    desc.owned_file_count = live.owned_file_count;
                }
            }
        }
        descriptors
    }

    fn sync_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.sync_service
            .set_enabled(enabled)
            .map_err(|err| format!("Failed to update sync enabled state: {err}"))?;
        self.notify_shell_sync_reload();
        Ok(())
    }

    fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String> {
        self.sync_service
            .set_auto_sync(auto_sync)
            .map_err(|err| format!("Failed to update auto-sync setting: {err}"))?;
        self.notify_shell_sync_reload();
        Ok(())
    }

    fn sync_set_global_tone(&self, tone: ThemeTone) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::SetTone {
            target: None,
            tone: SyncToneOverride::from(tone),
        }) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                self.sync_service
                    .set_global_tone(tone)
                    .map_err(|err| format!("Failed to update global theme tone: {err}"))?;
                self.run_local_sync_if_active(None)
            }
        }
    }

    fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::SetMode {
            target: id.to_owned(),
            mode,
        }) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                self.sync_service
                    .set_target_mode(id, mode)
                    .map_err(|err| format!("Failed to update target mode for `{id}`: {err}"))?;
                self.run_local_sync_if_active(Some(id))
            }
        }
    }

    fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::SetTone {
            target: Some(id.to_owned()),
            tone,
        }) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                self.sync_service
                    .set_target_tone(id, tone)
                    .map_err(|err| format!("Failed to update target tone for `{id}`: {err}"))?;
                self.run_local_sync_if_active(Some(id))
            }
        }
    }

    fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::SetSetting {
            target: id.to_owned(),
            key: key.to_owned(),
            value: value.clone(),
        }) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                self.sync_service
                    .set_target_setting(id, key, value)
                    .map_err(|err| format!("Failed to update `{key}` for `{id}`: {err}"))?;
                self.run_local_sync_if_active(Some(id))
            }
        }
    }

    fn sync_reset_target_settings(&self, id: &str) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::ResetSettings {
            target: id.to_owned(),
        }) {
            SyncIpcOutcome::Ok(_) => Ok(()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                self.sync_service
                    .reset_target_settings(id)
                    .map_err(|err| format!("Failed to reset settings for `{id}`: {err}"))?;
                self.run_local_sync_if_active(Some(id))
            }
        }
    }

    fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String> {
        match self.try_sync_ipc(SyncCommand::Run {
            target: target.map(str::to_owned),
            force,
        }) {
            SyncIpcOutcome::Ok(Some(data)) => serde_json::from_value(data)
                .map_err(|err| format!("Invalid sync run response from kylver-shell: {err}")),
            SyncIpcOutcome::Ok(None) => Ok(SyncRunReport::default()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                let _ = self.sync_service.reload_config();
                let inputs = self.sync_runtime_inputs();
                self.sync_service
                    .run(target, force, &inputs)
                    .map_err(|err| format!("Sync failed: {err}"))
            }
        }
    }

    fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String> {
        match self.try_sync_ipc(SyncCommand::Preview {
            target: target.map(str::to_owned),
        }) {
            SyncIpcOutcome::Ok(Some(data)) => serde_json::from_value(data)
                .map_err(|err| format!("Invalid sync preview response from kylver-shell: {err}")),
            SyncIpcOutcome::Ok(None) => Ok(SyncPreviewReport::default()),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                let _ = self.sync_service.reload_config();
                let inputs = self.sync_runtime_inputs();
                self.sync_service
                    .preview(target, &inputs)
                    .map_err(|err| format!("Preview failed: {err}"))
            }
        }
    }

    fn sync_revert(&self, id: &str) -> Result<SyncTargetRunOutcome, String> {
        match self.try_sync_ipc(SyncCommand::Revert {
            target: id.to_owned(),
        }) {
            SyncIpcOutcome::Ok(Some(data)) => serde_json::from_value(data)
                .map_err(|err| format!("Invalid sync revert response from kylver-shell: {err}")),
            SyncIpcOutcome::Ok(None) => Ok(SyncTargetRunOutcome {
                target_id: id.to_owned(),
                status: SyncTargetState::Ok,
                ..SyncTargetRunOutcome::default()
            }),
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Unavailable => {
                let _ = self.sync_service.reload_config();
                self.sync_service
                    .revert(id)
                    .map_err(|err| format!("Revert failed for `{id}`: {err}"))
            }
        }
    }

    fn sync_reload_plugins(&self) -> Result<(), String> {
        match self.try_sync_ipc(SyncCommand::Reload) {
            SyncIpcOutcome::ShellError(msg) => Err(msg),
            SyncIpcOutcome::Ok(_) | SyncIpcOutcome::Unavailable => {
                let _ = self.sync_service.reload_config();
                self.sync_service.reload_plugins();
                Ok(())
            }
        }
    }
}

fn format_pin_label(id: &str) -> String {
    let tail = id.rsplit('.').next().unwrap_or(id);
    format_theme_display_name(tail)
}

/// Wire payload emitted by `kylver-shell-core`'s `"settings"` `"list-extensions"` command.
#[derive(Debug, Deserialize)]
struct ShellExtensionWire {
    id: String,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    is_bar_widget: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    error_traceback: Option<String>,
    #[serde(default)]
    health: Option<ExtensionHealth>,
    #[serde(default, alias = "settings_schema")]
    schema: Vec<SettingFieldSchema>,
    #[serde(default)]
    values: Value,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    dir_path: Option<PathBuf>,
    #[serde(default)]
    bundled_dir: Option<PathBuf>,
    #[serde(default)]
    user_dir: Option<PathBuf>,
    #[serde(default = "default_ext_entry")]
    entry_file: String,
}

/// Parses the JSON payload returned by `kylver-shell-core`'s `"settings"` `"list-extensions"`
/// command into typed [`ExtensionSettingsDescriptor`] entries.
#[must_use]
pub fn parse_shell_extensions_payload(
    data: &Value,
    config_root: &Path,
) -> Option<Vec<ExtensionSettingsDescriptor>> {
    let array = data
        .as_array()
        .or_else(|| data.get("extensions").and_then(Value::as_array))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let wire: ShellExtensionWire = serde_json::from_value(item.clone()).ok()?;
        let health = if let Some(explicit) = wire.health {
            explicit
        } else {
            match wire.status.as_deref() {
                Some("error") => {
                    let msg = match (wire.error_message, wire.error_traceback) {
                        (Some(m), Some(tb)) if !tb.trim().is_empty() => format!("{m}\n\n{tb}"),
                        (Some(m), _) => m,
                        (None, Some(tb)) if !tb.trim().is_empty() => tb,
                        _ => "Extension failed to load".to_owned(),
                    };
                    ExtensionHealth::Error(msg)
                }
                Some("disabled") => ExtensionHealth::Disabled,
                Some("active") => ExtensionHealth::Active,
                _ if !wire.enabled => ExtensionHealth::Disabled,
                _ => ExtensionHealth::Active,
            }
        };

        let (bundled_dir, user_dir) = match wire.source.as_deref() {
            Some("user") => (
                wire.bundled_dir,
                wire.user_dir
                    .or(wire.dir_path)
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
            Some("bundled") => (
                wire.bundled_dir.or(wire.dir_path),
                wire.user_dir
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
            _ => (
                wire.bundled_dir,
                wire.user_dir
                    .or(wire.dir_path)
                    .or_else(|| Some(config_root.join("extensions").join(&wire.id))),
            ),
        };

        let values = if wire.values.is_object() {
            wire.values
        } else {
            Value::Object(serde_json::Map::new())
        };

        out.push(ExtensionSettingsDescriptor {
            id: wire.id,
            name: wire.name,
            version: wire.version,
            description: wire.description,
            enabled: wire.enabled,
            is_bar_widget: wire.is_bar_widget,
            health,
            settings_schema: wire.schema,
            values,
            bundled_dir,
            user_dir,
            entry_file: wire.entry_file,
        });
    }
    Some(out)
}

// ─────────────────────────────────────────────────────────────────────────────
// InMemorySettingsHost (Deterministic Headless Test Host)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct InMemoryInner {
    theme_snapshot: ThemeSnapshot,
    catalog: Vec<ThemeCatalogEntry>,
    shell_config: ShellConfig,
    pinned_items: Vec<PinnedItemSummary>,
    keybinds: KeybindOverrides,
    extensions: Vec<ExtensionSettingsDescriptor>,
    decorations: Vec<DecorationPackSummary>,
    active_layout: String,
    bar_hidden: bool,
    stay_awake: bool,
    notifications_status: NotificationsRuntimeStatus,
    input_config: InputConfigSnapshot,
    displays: DisplaysSnapshot,
    network: NetworkSettingsSnapshot,
    bluetooth: BluetoothSnapshot,
    audio: PipeWireSnapshot,
    power_lock: PowerLockSnapshot,
    autostart: Vec<AutostartEntry>,
    sync_enabled: bool,
    sync_auto: bool,
    sync_global_tone: ThemeTone,
    sync_targets: Vec<SyncPluginDescriptor>,
    test_notifications_sent: u32,
    wallpaper_picker_opened: u32,
    launcher_reloads: u32,
    workflow_reloads: u32,
    decoration_reloads: u32,
    reload_all_calls: u32,
    network_scans: u32,
    audio_test_sounds: u32,
    command_history_clears: u32,
    sync_reload_calls: u32,
    extension_reloads: Vec<String>,
    reset_defaults_calls: Vec<Option<String>>,
    editor_opens: Vec<EditorTarget>,
    sync_run_calls: Vec<(Option<String>, bool)>,
    sync_revert_calls: Vec<String>,
    sync_preview_calls: Vec<Option<String>>,
}

/// Deterministic in-memory [`KylverSettingsHost`] pre-populated with realistic fixtures for
/// isolated headless UI tests (never touches disk, Wayland, D-Bus, or host `$HOME`).
pub struct InMemorySettingsHost {
    inner: Mutex<InMemoryInner>,
}

impl Default for InMemorySettingsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySettingsHost {
    /// Creates a pre-populated [`InMemorySettingsHost`] with all 7 bundled presets, a sample
    /// custom theme, realistic bar widgets, pinned items, muted apps, and keybinds.
    #[must_use]
    pub fn new() -> Self {
        let mut catalog: Vec<ThemeCatalogEntry> = bundled_presets()
            .into_iter()
            .map(|tokens| {
                let slug = tokens.name.clone();
                let name = format_theme_display_name(&slug);
                let is_light = tokens.is_light;
                ThemeCatalogEntry {
                    slug,
                    name,
                    is_light,
                    is_custom: false,
                    path: None,
                    tokens,
                }
            })
            .collect();

        // Add one custom theme entry to exercise "Custom" badge & edit icon in Appearance.
        let mut custom_tokens = SemanticTokens::dark_default();
        custom_tokens.name = "everforest".to_owned();
        custom_tokens.surface.base = kylver_tokens::Rgba::from_rgb8(45, 53, 59);
        custom_tokens.surface.accent = kylver_tokens::Rgba::from_rgb8(127, 187, 179);
        catalog.push(ThemeCatalogEntry {
            slug: "everforest".to_owned(),
            name: "Everforest".to_owned(),
            is_light: false,
            is_custom: true,
            path: Some(PathBuf::from(
                "/virtual/config/kylver/themes/everforest.toml",
            )),
            tokens: custom_tokens,
        });

        let mut shell_config = ShellConfig::default();
        shell_config.bar.layout = Some(default_bar_layout());
        shell_config.notifications.muted_apps = vec!["Discord".to_owned(), "Slack".to_owned()];

        let mut clock_ext = make_fixture_ext("kylver.clock", "Clock", true, true);
        clock_ext.settings_schema = vec![
            SettingFieldSchema {
                key: "show_seconds".to_owned(),
                label: "Show seconds".to_owned(),
                description: Some("Display seconds in the bar clock.".to_owned()),
                section: None,
                kind: SettingFieldKind::Bool,
            },
            SettingFieldSchema {
                key: "refresh_interval".to_owned(),
                label: "Refresh interval".to_owned(),
                description: Some("Polling interval in seconds.".to_owned()),
                section: None,
                kind: SettingFieldKind::Int {
                    min: Some(1),
                    max: Some(60),
                    step: Some(1),
                    unit: Some("s".to_owned()),
                },
            },
            SettingFieldSchema {
                key: "scale".to_owned(),
                label: "Clock scale".to_owned(),
                description: Some("Relative text scale multiplier.".to_owned()),
                section: None,
                kind: SettingFieldKind::Float {
                    min: Some(0.5),
                    max: Some(2.0),
                    step: Some(0.1),
                    unit: Some("x".to_owned()),
                },
            },
            SettingFieldSchema {
                key: "format".to_owned(),
                label: "Time format".to_owned(),
                description: Some("Choose 12-hour or 24-hour clock format.".to_owned()),
                section: None,
                kind: SettingFieldKind::Enum {
                    options: vec![
                        EnumOption {
                            value: "24h".to_owned(),
                            label: "24-hour".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "12h".to_owned(),
                            label: "12-hour".to_owned(),
                            description: None,
                        },
                    ],
                },
            },
            SettingFieldSchema {
                key: "timezone".to_owned(),
                label: "Timezone".to_owned(),
                description: Some("Select primary display timezone.".to_owned()),
                section: None,
                kind: SettingFieldKind::Enum {
                    options: vec![
                        EnumOption {
                            value: "local".to_owned(),
                            label: "System Local".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "UTC".to_owned(),
                            label: "UTC".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "America/New_York".to_owned(),
                            label: "New York".to_owned(),
                            description: None,
                        },
                        EnumOption {
                            value: "Asia/Tokyo".to_owned(),
                            label: "Tokyo".to_owned(),
                            description: None,
                        },
                    ],
                },
            },
            SettingFieldSchema {
                key: "custom_prefix".to_owned(),
                label: "Custom prefix".to_owned(),
                description: Some("Optional prefix rendered before the clock.".to_owned()),
                section: None,
                kind: SettingFieldKind::String {
                    placeholder: Some("e.g. UTC".to_owned()),
                    secret: false,
                },
            },
            SettingFieldSchema {
                key: "world_clocks".to_owned(),
                label: "World clocks".to_owned(),
                description: Some("Additional timezones shown in the calendar popup.".to_owned()),
                section: None,
                kind: SettingFieldKind::StringList,
            },
            SettingFieldSchema {
                key: "custom_rules".to_owned(),
                label: "Custom formatting rules".to_owned(),
                description: Some("Structured formatting rules edited in Luau.".to_owned()),
                section: None,
                kind: SettingFieldKind::ObjectList {
                    item_fields: vec![SettingFieldSchema {
                        key: "pattern".to_owned(),
                        label: "Pattern".to_owned(),
                        description: None,
                        section: None,
                        kind: SettingFieldKind::String {
                            placeholder: None,
                            secret: false,
                        },
                    }],
                },
            },
        ];
        clock_ext.values = serde_json::json!({
            "show_seconds": false,
            "refresh_interval": 1,
            "scale": 1.0,
            "format": "24h",
            "timezone": "local",
            "custom_prefix": "",
            "world_clocks": ["UTC", "Tokyo"],
            "custom_rules": [{ "pattern": "%H:%M" }],
        });

        let mut broken_ext = make_fixture_ext("kylver.broken", "Broken Script", true, false);
        broken_ext.health = ExtensionHealth::Error(
            "runtime error: attempt to index nil with 'render'\nstack traceback:\n  init.luau:42: in function 'render'".to_owned(),
        );

        let extensions = vec![
            make_fixture_ext("kylver.workspaces", "Workspaces", true, true),
            make_fixture_ext("kylver.media", "Media Player", true, true),
            clock_ext,
            make_fixture_ext("kylver.indicators", "Status Indicators", true, true),
            make_fixture_ext("kylver.tray", "System Tray", true, true),
            make_fixture_ext("kylver.keyboard-layout", "Keyboard Layout", true, true),
            make_fixture_ext("kylver.bluetooth", "Bluetooth", true, true),
            make_fixture_ext("kylver.audio", "Audio", true, true),
            make_fixture_ext("kylver.network", "Network", true, true),
            make_fixture_ext("kylver.notifications", "Notifications", true, true),
            make_fixture_ext("kylver.power", "Power", true, true),
            make_fixture_ext("kylver.perf", "Performance", true, true),
            make_fixture_ext("kylver.osd", "On-Screen Display", true, false),
            broken_ext,
        ];

        let pinned_items = vec![
            PinnedItemSummary {
                id: "apps.foot".to_owned(),
                label: "Foot Terminal".to_owned(),
            },
            PinnedItemSummary {
                id: "apps.firefox".to_owned(),
                label: "Firefox".to_owned(),
            },
        ];

        let decorations = vec![
            DecorationPackSummary {
                id: DEFAULT_DECORATION_ID.to_owned(),
                name: "Default".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/default/decoration.luau",
                )),
            },
            DecorationPackSummary {
                id: "kylver.neon".to_owned(),
                name: "Neon".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/neon/decoration.luau",
                )),
            },
            DecorationPackSummary {
                id: "kylver.minimal".to_owned(),
                name: "Minimal".to_owned(),
                is_custom: false,
                editor_target: EditorTarget::File(PathBuf::from(
                    "/virtual/config/kylver/decorations/minimal/decoration.luau",
                )),
            },
        ];

        let initial_tokens = SemanticTokens::default();
        Self {
            inner: Mutex::new(InMemoryInner {
                theme_snapshot: ThemeSnapshot {
                    tokens: initial_tokens,
                    revision: 1,
                    active_preset: kylver_services::DEFAULT_PRESET_NAME.to_owned(),
                },
                catalog,
                shell_config,
                pinned_items,
                keybinds: KeybindOverrides::default(),
                extensions,
                decorations,
                active_layout: "kylver.master".to_owned(),
                bar_hidden: false,
                stay_awake: false,
                notifications_status: NotificationsRuntimeStatus {
                    dbus_owned: true,
                    owner_name: None,
                    dnd: false,
                    active_count: 0,
                    history_count: 3,
                },
                input_config: default_fixture_input_config(),
                displays: default_fixture_displays(),
                network: default_fixture_network(),
                bluetooth: default_fixture_bluetooth(),
                audio: default_fixture_audio(),
                power_lock: default_fixture_power_lock(),
                autostart: default_fixture_autostart(),
                sync_enabled: true,
                sync_auto: true,
                sync_global_tone: ThemeTone::Default,
                sync_targets: default_fixture_sync_targets(),
                test_notifications_sent: 0,
                wallpaper_picker_opened: 0,
                launcher_reloads: 0,
                workflow_reloads: 0,
                decoration_reloads: 0,
                reload_all_calls: 0,
                network_scans: 0,
                audio_test_sounds: 0,
                command_history_clears: 0,
                sync_reload_calls: 0,
                extension_reloads: Vec::new(),
                reset_defaults_calls: Vec::new(),
                editor_opens: Vec::new(),
                sync_run_calls: Vec::new(),
                sync_revert_calls: Vec::new(),
                sync_preview_calls: Vec::new(),
            }),
        }
    }

    /// Returns how many times `send_test_notification` was called in tests.
    #[must_use]
    pub fn test_notifications_sent(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .test_notifications_sent
    }

    /// Returns how many times `open_wallpaper_picker` was called in tests.
    #[must_use]
    pub fn wallpaper_picker_opened(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wallpaper_picker_opened
    }

    /// Returns how many times `reload_launcher` was called in tests.
    #[must_use]
    pub fn launcher_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .launcher_reloads
    }

    /// Returns how many times `reload_workflows` was called in tests.
    #[must_use]
    pub fn workflow_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .workflow_reloads
    }

    /// Returns how many times `reload_decorations` was called in tests.
    #[must_use]
    pub fn decoration_reloads(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .decoration_reloads
    }

    /// Returns how many times `reload_all` was called in tests.
    #[must_use]
    pub fn reload_all_calls(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reload_all_calls
    }

    /// Returns how many times `network_scan` was called in tests.
    #[must_use]
    pub fn network_scans(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .network_scans
    }

    /// Returns how many times `audio_test_sound` was called in tests.
    #[must_use]
    pub fn audio_test_sounds(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .audio_test_sounds
    }

    /// Returns how many times `clear_command_history` was called in tests.
    #[must_use]
    pub fn command_history_clears(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .command_history_clears
    }

    /// Returns extension IDs passed to `reload_extension` in tests.
    #[must_use]
    pub fn reloaded_extensions(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extension_reloads
            .clone()
    }

    /// Returns reset scopes passed to `reset_defaults` in tests.
    #[must_use]
    pub fn reset_defaults_calls(&self) -> Vec<Option<String>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reset_defaults_calls
            .clone()
    }

    /// Returns recorded [`EditorTarget`]s opened via `open_in_editor`.
    #[must_use]
    pub fn recorded_editor_opens(&self) -> Vec<EditorTarget> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .editor_opens
            .clone()
    }

    /// Returns recorded `(target, force)` calls passed to `sync_run` in tests.
    #[must_use]
    pub fn sync_run_calls(&self) -> Vec<(Option<String>, bool)> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_run_calls
            .clone()
    }

    /// Returns recorded target IDs passed to `sync_revert` in tests.
    #[must_use]
    pub fn sync_revert_calls(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_revert_calls
            .clone()
    }

    /// Returns recorded target filters passed to `sync_preview` in tests.
    #[must_use]
    pub fn sync_preview_calls(&self) -> Vec<Option<String>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_preview_calls
            .clone()
    }

    /// Returns how many times `sync_reload_plugins` was called in tests.
    #[must_use]
    pub fn sync_reload_calls(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_reload_calls
    }
}

fn default_fixture_input_config() -> InputConfigSnapshot {
    let mut cfg = InputConfig::default();
    cfg.keyboard.layout = "us,de".to_owned();
    cfg.keyboard.variant = ",".to_owned();
    cfg.keyboard.options = "grp:win_space_toggle".to_owned();
    cfg.cursor.theme = Some("Adwaita".to_owned());
    cfg.cursor.size = Some(24);
    InputConfigSnapshot {
        config: cfg,
        available_cursor_themes: vec![
            "Adwaita".to_owned(),
            "Bibata-Modern-Classic".to_owned(),
            "Breeze_Snow".to_owned(),
        ],
        active_layout_index: 0,
        connected_devices: vec![
            InputDeviceSummary {
                sysname: "event0".to_owned(),
                name: "AT Translated Set 2 keyboard".to_owned(),
                kind: "keyboard".to_owned(),
                vendor_id: 0x0001,
                product_id: 0x0001,
                tap_supported: false,
                natural_scroll_supported: false,
                mapped_output: None,
            },
            InputDeviceSummary {
                sysname: "event4".to_owned(),
                name: "PNP0C50:00 06CB:CE78 Touchpad".to_owned(),
                kind: "touchpad".to_owned(),
                vendor_id: 0x06cb,
                product_id: 0xce78,
                tap_supported: true,
                natural_scroll_supported: true,
                mapped_output: None,
            },
            InputDeviceSummary {
                sysname: "event7".to_owned(),
                name: "Logitech MX Master 3S".to_owned(),
                kind: "pointer".to_owned(),
                vendor_id: 0x046d,
                product_id: 0xb034,
                tap_supported: false,
                natural_scroll_supported: true,
                mapped_output: None,
            },
        ],
    }
}

fn default_fixture_displays() -> DisplaysSnapshot {
    let edp = OutputSummary {
        name: "eDP-1".to_owned(),
        width: 2560,
        height: 1600,
        refresh_mhz: 120_000,
        scale_120: 180,
        focused: true,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 302,
        physical_height_mm: 189,
        internal: true,
        make: "BOE".to_owned(),
        model: "NE140QDM-NX1".to_owned(),
        serial: "EDP-0001".to_owned(),
        description: "BOE Built-in 14\" Display".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 2560,
                height: 1600,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1600,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1200,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 1,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: false,
        vrr_active: false,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: false,
    };
    let dp = OutputSummary {
        name: "DP-1".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 240_000,
        scale_120: 180,
        focused: false,
        x: 1707,
        y: 0,
        transform: 0,
        physical_width_mm: 597,
        physical_height_mm: 336,
        internal: false,
        make: "LG Electronics".to_owned(),
        model: "27GN950".to_owned(),
        serial: "LG-950-0042".to_owned(),
        description: "LG UltraGear 27GN950".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 240_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 2,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: true,
        vrr_active: false,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: true,
    };
    let mut ddc_brightness = BTreeMap::new();
    ddc_brightness.insert("DP-1".to_owned(), 80);

    DisplaysSnapshot {
        outputs: vec![edp, dp],
        night_light: NightLightSettings {
            enabled: true,
            active: true,
            mode: "schedule".to_owned(),
            effective_kelvin: 4200,
            target_night_kelvin: 4000,
            start_minute: 21 * 60,
            end_minute: 7 * 60,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: 30,
            hardware_ctm_active: true,
            yielded_outputs: Vec::new(),
        },
        backlight: BacklightStatus {
            available: true,
            percent: 72,
            device: Some("amdgpu_bl0".to_owned()),
        },
        ddc_brightness,
    }
}

fn default_fixture_network() -> NetworkSettingsSnapshot {
    NetworkSettingsSnapshot {
        snapshot: NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            connectivity: ConnectivityState::Full,
            active_kind: NetworkKind::Ethernet,
            active_iface: Some("enp4s0".to_owned()),
            active_ssid: Some("Kylver-5G".to_owned()),
            signal_strength: 86,
            ethernet_speed_mbps: Some(1000),
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            devices: vec![
                NetworkDeviceInfo {
                    object_path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
                    iface: "enp4s0".to_owned(),
                    kind: NetworkKind::Ethernet,
                    state: 100,
                    connected: true,
                    ipv4_address: Some("192.168.1.42".to_owned()),
                    gateway: Some("192.168.1.1".to_owned()),
                    speed_mbps: Some(1000),
                },
                NetworkDeviceInfo {
                    object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                    iface: "wlan0".to_owned(),
                    kind: NetworkKind::Wifi,
                    state: 100,
                    connected: true,
                    ipv4_address: Some("192.168.1.43".to_owned()),
                    gateway: Some("192.168.1.1".to_owned()),
                    speed_mbps: None,
                },
            ],
            access_points: vec![
                WifiAccessPoint {
                    ssid: "Kylver-5G".to_owned(),
                    bssid: "AA:BB:CC:11:22:33".to_owned(),
                    strength: 86,
                    frequency_mhz: 5180,
                    band: "5ghz".to_owned(),
                    secured: true,
                    active: true,
                },
                WifiAccessPoint {
                    ssid: "Studio-Guest".to_owned(),
                    bssid: "AA:BB:CC:11:22:44".to_owned(),
                    strength: 64,
                    frequency_mhz: 2437,
                    band: "2.4ghz".to_owned(),
                    secured: true,
                    active: false,
                },
                WifiAccessPoint {
                    ssid: "Cafe-Open".to_owned(),
                    bssid: "AA:BB:CC:11:22:55".to_owned(),
                    strength: 42,
                    frequency_mhz: 2412,
                    band: "2.4ghz".to_owned(),
                    secured: false,
                    active: false,
                },
            ],
            vpns: vec![VpnConnection {
                uuid: "wg-work-0001".to_owned(),
                name: "Work WireGuard".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: 0,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/10".to_owned()),
                active_path: None,
            }],
            active_vpn: None,
            stats: None,
        },
        saved_profiles: vec![
            SavedNetworkProfile {
                uuid: "wifi-kylver-0001".to_owned(),
                name: "Kylver-5G".to_owned(),
                kind: "802-11-wireless".to_owned(),
                autoconnect: true,
            },
            SavedNetworkProfile {
                uuid: "eth-wired-0001".to_owned(),
                name: "Wired connection 1".to_owned(),
                kind: "802-3-ethernet".to_owned(),
                autoconnect: true,
            },
        ],
        dns_servers: vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()],
        mac_address: Some("DC:A6:32:10:22:33".to_owned()),
    }
}

fn default_fixture_bluetooth() -> BluetoothSnapshot {
    BluetoothSnapshot {
        available: true,
        adapters: vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-laptop".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }],
        devices: vec![
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_01".to_owned(),
                address: "11:22:33:44:55:01".to_owned(),
                name: "WH-1000XM5".to_owned(),
                alias: "Sony WH-1000XM5".to_owned(),
                icon: Some("audio-headphones".to_owned()),
                paired: true,
                trusted: true,
                connected: true,
                blocked: false,
                rssi: Some(-48),
                battery_pct: Some(85),
            },
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_02".to_owned(),
                address: "11:22:33:44:55:02".to_owned(),
                name: "MX Master 3S".to_owned(),
                alias: "MX Master 3S".to_owned(),
                icon: Some("input-mouse".to_owned()),
                paired: true,
                trusted: true,
                connected: false,
                blocked: false,
                rssi: Some(-55),
                battery_pct: Some(70),
            },
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_03".to_owned(),
                address: "11:22:33:44:55:03".to_owned(),
                name: "Keychron Q1 Pro".to_owned(),
                alias: "Keychron Q1 Pro".to_owned(),
                icon: Some("input-keyboard".to_owned()),
                paired: false,
                trusted: false,
                connected: false,
                blocked: false,
                rssi: Some(-62),
                battery_pct: None,
            },
        ],
    }
}

fn default_fixture_audio() -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        nodes: Vec::new(),
        active_playback_apps: vec!["Firefox".to_owned(), "Spotify".to_owned()],
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.7,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        },
        sinks: vec![
            AudioDevice {
                id: 42,
                name: "alsa_output.pci-0000_00_1f.3.analog-stereo".to_owned(),
                description: "Built-in Speakers".to_owned(),
                volume: 0.65,
                volume_pct: 65,
                muted: false,
                is_default: true,
                active_port: Some("Speakers".to_owned()),
                profile: Some("Analog Stereo Duplex".to_owned()),
                state: "running".to_owned(),
            },
            AudioDevice {
                id: 43,
                name: "bluez_output.11_22_33_44_55_01.1".to_owned(),
                description: "Sony WH-1000XM5".to_owned(),
                volume: 0.80,
                volume_pct: 80,
                muted: false,
                is_default: false,
                active_port: Some("Headphones".to_owned()),
                profile: Some("High Fidelity Playback (A2DP Sink)".to_owned()),
                state: "idle".to_owned(),
            },
        ],
        sources: vec![
            AudioDevice {
                id: 52,
                name: "alsa_input.pci-0000_00_1f.3.analog-stereo".to_owned(),
                description: "Built-in Microphone".to_owned(),
                volume: 0.75,
                volume_pct: 75,
                muted: false,
                is_default: true,
                active_port: Some("Internal Microphone".to_owned()),
                profile: Some("Analog Stereo Duplex".to_owned()),
                state: "running".to_owned(),
            },
            AudioDevice {
                id: 53,
                name: "alsa_input.usb-shure-mv7.mono-fallback".to_owned(),
                description: "USB Condenser Mic".to_owned(),
                volume: 0.90,
                volume_pct: 90,
                muted: true,
                is_default: false,
                active_port: Some("USB Input".to_owned()),
                profile: Some("Mono Input".to_owned()),
                state: "idle".to_owned(),
            },
        ],
        streams: vec![
            AudioStream {
                id: 61,
                name: "firefox-playback".to_owned(),
                description: "YouTube — Kylver Demo".to_owned(),
                app_name: Some("Firefox".to_owned()),
                sec_pid: None,
                direction: AudioStreamDirection::Playback,
                volume: 1.0,
                volume_pct: 100,
                muted: false,
                state: "running".to_owned(),
            },
            AudioStream {
                id: 62,
                name: "spotify-playback".to_owned(),
                description: "Spotify".to_owned(),
                app_name: Some("Spotify".to_owned()),
                sec_pid: None,
                direction: AudioStreamDirection::Playback,
                volume: 0.70,
                volume_pct: 70,
                muted: false,
                state: "running".to_owned(),
            },
            AudioStream {
                id: 71,
                name: "obs-mic-capture".to_owned(),
                description: "OBS Studio — Mic/Aux".to_owned(),
                app_name: Some("OBS Studio".to_owned()),
                sec_pid: None,
                direction: AudioStreamDirection::Record,
                volume: 1.0,
                volume_pct: 100,
                muted: false,
                state: "running".to_owned(),
            },
        ],
        default_sink_id: Some(42),
        default_source_id: Some(52),
    }
}

fn default_fixture_power_lock() -> PowerLockSnapshot {
    let charge_limit = ChargeLimitSnapshot {
        supported: true,
        writable: true,
        enabled: true,
        percent: 80,
        min_percent: MIN_CHARGE_LIMIT_PERCENT,
        max_percent: MAX_CHARGE_LIMIT_PERCENT,
        top_up_active: false,
        device: Some("BAT0".to_owned()),
    };
    let mut power = PowerSnapshot {
        available: true,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 78.0,
            state: BatteryState::Discharging,
            time_to_empty: 14_400,
            time_to_full: 0,
            energy: 46.8,
            energy_rate: 11.7,
            energy_full: 60.0,
            energy_full_design: 65.2,
            capacity: 92.0,
        },
        power_profiles: PowerProfileSnapshot {
            available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
        },
        usage_24h: Vec::new(),
        ..PowerSnapshot::default()
    };
    power.set_charge_limit_snapshot(charge_limit);

    PowerLockSnapshot {
        power,
        charge_limit_supported: true,
        charge_limit_enabled: true,
        charge_limit_pct: 80,
        stay_awake: false,
        active_inhibitors: vec![AppInhibitor {
            app: "Firefox".to_owned(),
            reason: "Playing video".to_owned(),
        }],
        idle_monitor: Some(IdleMonitorStatus {
            enabled: false,
            stay_awake: false,
            stay_awake_state_loaded: true,
            stay_awake_state_path: "/virtual/state/kylver/indicators/stay-awake".to_owned(),
            app_inhibitors: vec![AppInhibitor {
                app: "Firefox".to_owned(),
                reason: "Playing video".to_owned(),
            }],
            screensaver: 150,
            dpms_secs: 300,
            lock: 300,
            suspend_secs: 900,
            dim_percent: 25,
            suspend_on_battery_only: true,
            on_battery: true,
            ..IdleMonitorStatus::default()
        }),
    }
}

fn default_fixture_autostart() -> Vec<AutostartEntry> {
    vec![
        AutostartEntry {
            id: "polkit-agent".to_owned(),
            name: "Authentication Agent".to_owned(),
            comment: "PolicyKit authentication helper".to_owned(),
            exec: "/usr/lib/polkit-agent".to_owned(),
            icon: "dialog-password".to_owned(),
            enabled: true,
            terminal: false,
            source: AutostartSource::System,
            desktop_path: PathBuf::from("/etc/xdg/autostart/polkit-agent.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
        AutostartEntry {
            id: "nm-applet".to_owned(),
            name: "NetworkManager Applet".to_owned(),
            comment: "Manage network connections".to_owned(),
            exec: "nm-applet --indicator".to_owned(),
            icon: "nm-device-wireless".to_owned(),
            enabled: false,
            terminal: false,
            source: AutostartSource::SystemOverridden,
            desktop_path: PathBuf::from("/virtual/config/autostart/nm-applet.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
        AutostartEntry {
            id: "syncthing".to_owned(),
            name: "Syncthing".to_owned(),
            comment: "Continuous file synchronization".to_owned(),
            exec: "syncthing serve --no-browser".to_owned(),
            icon: "syncthing".to_owned(),
            enabled: true,
            terminal: false,
            source: AutostartSource::User,
            desktop_path: PathBuf::from("/virtual/config/autostart/syncthing.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
    ]
}

fn default_fixture_sync_targets() -> Vec<SyncPluginDescriptor> {
    let mut kitty_defaults = serde_json::Map::new();
    kitty_defaults.insert("sync_font".to_owned(), Value::Bool(true));
    kitty_defaults.insert("sync_opacity".to_owned(), Value::Bool(true));
    kitty_defaults.insert("opacity_override".to_owned(), serde_json::json!(0.0));
    kitty_defaults.insert("font_size_delta".to_owned(), serde_json::json!(0));
    kitty_defaults.insert(
        "palette_style".to_owned(),
        Value::String("semantic".to_owned()),
    );
    kitty_defaults.insert("extra_includes".to_owned(), serde_json::json!([]));

    let kitty_schema = vec![
        SettingFieldSchema {
            key: "sync_font".to_owned(),
            label: "Sync Monospace Font".to_owned(),
            description: Some(
                "Write Kylver's monospace typography token into Kitty's theme include.".to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "sync_opacity".to_owned(),
            label: "Sync Background Opacity".to_owned(),
            description: Some(
                "Mirror Kylver's surface opacity token to Kitty's background_opacity.".to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "opacity_override".to_owned(),
            label: "Custom Opacity Override".to_owned(),
            description: Some(
                "Leave at 0 to follow Kylver's surface opacity token, or set an explicit opacity."
                    .to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Float {
                min: Some(0.0),
                max: Some(1.0),
                step: Some(0.05),
                unit: None,
            },
        },
        SettingFieldSchema {
            key: "font_size_delta".to_owned(),
            label: "Font Size Offset".to_owned(),
            description: Some("Relative font size adjustment for Kitty terminal.".to_owned()),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Int {
                min: Some(-4),
                max: Some(8),
                step: Some(1),
                unit: Some("pt".to_owned()),
            },
        },
        SettingFieldSchema {
            key: "palette_style".to_owned(),
            label: "Palette Style".to_owned(),
            description: Some(
                "Choose between full semantic colors or desaturated muted accents.".to_owned(),
            ),
            section: Some("Colors".to_owned()),
            kind: SettingFieldKind::Enum {
                options: vec![
                    EnumOption {
                        value: "semantic".to_owned(),
                        label: "Semantic".to_owned(),
                        description: Some("Match Kylver theme colors directly".to_owned()),
                    },
                    EnumOption {
                        value: "muted".to_owned(),
                        label: "Muted".to_owned(),
                        description: Some("Soften ANSI saturation for long sessions".to_owned()),
                    },
                ],
            },
        },
        SettingFieldSchema {
            key: "extra_includes".to_owned(),
            label: "Extra Include Files".to_owned(),
            description: Some("Additional Kitty include snippets appended after theme.".to_owned()),
            section: Some("Advanced".to_owned()),
            kind: SettingFieldKind::StringList,
        },
    ];

    let mut gtk_defaults = serde_json::Map::new();
    gtk_defaults.insert("sync_font".to_owned(), Value::Bool(true));
    gtk_defaults.insert("sync_cursor".to_owned(), Value::Bool(true));
    gtk_defaults.insert("custom_css_note".to_owned(), Value::String(String::new()));
    let gtk_schema = vec![
        SettingFieldSchema {
            key: "sync_font".to_owned(),
            label: "Sync Interface Font".to_owned(),
            description: Some("Apply Kylver's sans-serif font to GTK3/GTK4 settings.".to_owned()),
            section: Some("Typography".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "sync_cursor".to_owned(),
            label: "Sync Cursor Theme".to_owned(),
            description: Some(
                "Mirror cursor theme and size into GSettings and GTK INI.".to_owned(),
            ),
            section: Some("Pointer".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "custom_css_note".to_owned(),
            label: "Custom CSS Comment".to_owned(),
            description: Some("Optional header comment written into kylver-colors.css.".to_owned()),
            section: Some("Advanced".to_owned()),
            kind: SettingFieldKind::String {
                placeholder: Some("Managed by Kylver".to_owned()),
                secret: false,
            },
        },
    ];

    vec![
        SyncPluginDescriptor {
            id: "kylver.gtk".to_owned(),
            name: "GTK 3 / 4 & GSettings".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Toolkit,
            description:
                "Syncs Kylver theme colors, font, cursor, and color-scheme to GTK and GSettings."
                    .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/usr/share/kylver/sync/kylver.gtk"),
            entry_path: PathBuf::from("/usr/share/kylver/sync/kylver.gtk/sync.luau"),
            mode: SyncTargetMode::Auto,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: true,
            active: true,
            status: SyncTargetState::Ok,
            last_run_unix: Some(1_797_200_000),
            last_error: None,
            conflict_paths: Vec::new(),
            owned_file_count: 3,
            defaults: gtk_defaults.clone(),
            settings_schema: gtk_schema,
            user_settings: serde_json::Map::new(),
            resolved_settings: gtk_defaults,
            uses_commands: false,
            trusted_for_commands: true,
        },
        SyncPluginDescriptor {
            id: "kylver.kitty".to_owned(),
            name: "Kitty Terminal".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Terminal,
            description: "Syncs Kylver theme colors, ANSI 16 palette, font, and opacity to Kitty."
                .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/usr/share/kylver/sync/kylver.kitty"),
            entry_path: PathBuf::from("/usr/share/kylver/sync/kylver.kitty/sync.luau"),
            mode: SyncTargetMode::Auto,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: true,
            active: true,
            status: SyncTargetState::Ok,
            last_run_unix: Some(1_797_200_000),
            last_error: None,
            conflict_paths: Vec::new(),
            owned_file_count: 2,
            defaults: kitty_defaults.clone(),
            settings_schema: kitty_schema,
            user_settings: serde_json::Map::new(),
            resolved_settings: kitty_defaults,
            uses_commands: false,
            trusted_for_commands: true,
        },
        SyncPluginDescriptor {
            id: "kylver.ghostty".to_owned(),
            name: "Ghostty Terminal".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Terminal,
            description:
                "Syncs Kylver palette and ANSI 16 colors to Ghostty with live SIGUSR2 reload."
                    .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/usr/share/kylver/sync/kylver.ghostty"),
            entry_path: PathBuf::from("/usr/share/kylver/sync/kylver.ghostty/sync.luau"),
            mode: SyncTargetMode::Auto,
            tone_override: Some(ThemeTone::Darker),
            effective_tone: ThemeTone::Darker,
            detected: true,
            active: true,
            status: SyncTargetState::Conflict,
            last_run_unix: Some(1_797_199_900),
            last_error: None,
            conflict_paths: vec!["/virtual/config/ghostty/kylver-theme".to_owned()],
            owned_file_count: 2,
            defaults: serde_json::Map::new(),
            settings_schema: Vec::new(),
            user_settings: serde_json::Map::new(),
            resolved_settings: serde_json::Map::new(),
            uses_commands: false,
            trusted_for_commands: true,
        },
        SyncPluginDescriptor {
            id: "kylver.zed".to_owned(),
            name: "Zed Editor".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Editor,
            description: "Merges Kylver theme hints and typography into Zed settings.json."
                .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/usr/share/kylver/sync/kylver.zed"),
            entry_path: PathBuf::from("/usr/share/kylver/sync/kylver.zed/sync.luau"),
            mode: SyncTargetMode::Auto,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: false,
            active: false,
            status: SyncTargetState::NotDetected,
            last_run_unix: None,
            last_error: None,
            conflict_paths: Vec::new(),
            owned_file_count: 0,
            defaults: serde_json::Map::new(),
            settings_schema: Vec::new(),
            user_settings: serde_json::Map::new(),
            resolved_settings: serde_json::Map::new(),
            uses_commands: false,
            trusted_for_commands: true,
        },
        SyncPluginDescriptor {
            id: "kylver.neovim".to_owned(),
            name: "Neovim".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Editor,
            description:
                "Writes lua/kylver_theme.lua palette module and optional colorscheme hint."
                    .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::Bundled,
            plugin_dir: PathBuf::from("/usr/share/kylver/sync/kylver.neovim"),
            entry_path: PathBuf::from("/usr/share/kylver/sync/kylver.neovim/sync.luau"),
            mode: SyncTargetMode::Disabled,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: true,
            active: false,
            status: SyncTargetState::Disabled,
            last_run_unix: None,
            last_error: None,
            conflict_paths: Vec::new(),
            owned_file_count: 0,
            defaults: serde_json::Map::new(),
            settings_schema: Vec::new(),
            user_settings: serde_json::Map::new(),
            resolved_settings: serde_json::Map::new(),
            uses_commands: false,
            trusted_for_commands: true,
        },
        SyncPluginDescriptor {
            id: "kylver.btop".to_owned(),
            name: "btop System Monitor".to_owned(),
            version: "0.1.0".to_owned(),
            category: SyncCategory::Cli,
            description: "Generates btop theme file and sends SIGUSR2 to running btop sessions."
                .to_owned(),
            default_mode: SyncDefaultMode::Auto,
            source: ManifestSource::User,
            plugin_dir: PathBuf::from("/virtual/config/kylver/sync/kylver.btop"),
            entry_path: PathBuf::from("/virtual/config/kylver/sync/kylver.btop/sync.luau"),
            mode: SyncTargetMode::Enabled,
            tone_override: None,
            effective_tone: ThemeTone::Default,
            detected: true,
            active: true,
            status: SyncTargetState::Error,
            last_run_unix: Some(1_797_199_800),
            last_error: Some("sync.luau:14: attempt to index nil with 'accent'".to_owned()),
            conflict_paths: Vec::new(),
            owned_file_count: 1,
            defaults: serde_json::Map::new(),
            settings_schema: Vec::new(),
            user_settings: serde_json::Map::new(),
            resolved_settings: serde_json::Map::new(),
            uses_commands: false,
            trusted_for_commands: false,
        },
    ]
}

fn make_fixture_ext(
    id: &str,
    name: &str,
    enabled: bool,
    is_bar_widget: bool,
) -> ExtensionSettingsDescriptor {
    ExtensionSettingsDescriptor {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        description: format!("{name} built-in Kylver extension"),
        enabled,
        is_bar_widget,
        health: if enabled {
            ExtensionHealth::Active
        } else {
            ExtensionHealth::Disabled
        },
        settings_schema: Vec::new(),
        values: Value::Object(serde_json::Map::new()),
        bundled_dir: Some(PathBuf::from(format!("/usr/share/kylver/extensions/{id}"))),
        user_dir: Some(PathBuf::from(format!(
            "/virtual/config/kylver/extensions/{id}"
        ))),
        entry_file: "init.luau".to_owned(),
    }
}

impl KylverSettingsHost for InMemorySettingsHost {
    fn theme_snapshot(&self) -> ThemeSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .theme_snapshot
            .clone()
    }

    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .catalog
            .clone()
    }

    fn set_theme_preset(&self, slug: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = g.catalog.iter().find(|e| e.slug == slug).cloned() else {
            return Err(format!("Unknown theme `{slug}`"));
        };
        g.theme_snapshot.tokens = entry.tokens;
        g.theme_snapshot.active_preset = entry.slug;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut tokens = g.theme_snapshot.tokens.clone();
        if let Some(preset) = patch.apply_to(&mut tokens) {
            g.theme_snapshot.active_preset = preset;
        }
        g.theme_snapshot.tokens = tokens.normalized();
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn reset_theme_overrides(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = g.theme_snapshot.active_preset.clone();
        if let Some(entry) = g.catalog.iter().find(|e| e.slug == active).cloned() {
            g.theme_snapshot.tokens = entry.tokens;
        } else {
            g.theme_snapshot.tokens = SemanticTokens::default();
        }
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn set_wallpaper_fit(&self, fit: WallpaperFit) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.wallpaper_fit = fit;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn clear_wallpaper(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.wallpaper = None;
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn open_wallpaper_picker(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.wallpaper_picker_opened = g.wallpaper_picker_opened.saturating_add(1);
        Ok(())
    }

    fn shell_config(&self) -> ShellConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shell_config
            .clone()
    }

    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.shell_config = cfg.clone().normalized();
        Ok(())
    }

    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pinned_items
            .clone()
    }

    fn unpin_item(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.pinned_items.retain(|item| item.id != id);
        Ok(())
    }

    fn reload_launcher(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.launcher_reloads = g.launcher_reloads.saturating_add(1);
        Ok(())
    }

    fn set_bar_visible(&self, visible: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.bar_hidden = !visible;
        Ok(())
    }

    fn list_decorations(&self) -> Vec<DecorationPackSummary> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .decorations
            .clone()
    }

    fn set_decoration(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.theme_snapshot.tokens.decoration = id.to_owned();
        g.theme_snapshot.revision = g.theme_snapshot.revision.saturating_add(1);
        Ok(())
    }

    fn reload_decorations(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.decoration_reloads = g.decoration_reloads.saturating_add(1);
        Ok(())
    }

    fn set_layout(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.active_layout = id.to_owned();
        Ok(())
    }

    fn keybinds(&self) -> Vec<KeybindEntry> {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        resolve_keybind_entries(&g.keybinds)
    }

    fn resize_step_px(&self) -> i32 {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.resize_step_px.unwrap_or(DEFAULT_RESIZE_STEP_PX)
    }

    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.lockscreen
    }

    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String> {
        let parsed = validate_chord(chord).map_err(|err| err.to_string())?;
        let canonical = format_key_chord(&parsed);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.bindings.insert(id.to_owned(), canonical);
        Ok(())
    }

    fn reset_keybind(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.bindings.remove(id);
        Ok(())
    }

    fn set_resize_step_px(&self, px: i32) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.resize_step_px = Some(px);
        Ok(())
    }

    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds.lockscreen = policy;
        Ok(())
    }

    fn reset_all_keybinds(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.keybinds = KeybindOverrides {
            resize_step_px: Some(DEFAULT_RESIZE_STEP_PX),
            bindings: BTreeMap::new(),
            ..KeybindOverrides::default()
        };
        Ok(())
    }

    fn reload_workflows(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.workflow_reloads = g.workflow_reloads.saturating_add(1);
        Ok(())
    }

    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extensions
            .clone()
    }

    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.shell_config.extensions.set_disabled(id, !enabled);
        if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
            ext.enabled = enabled;
            ext.health = if enabled {
                ExtensionHealth::Active
            } else {
                ExtensionHealth::Disabled
            };
        }
        Ok(())
    }

    fn reload_extension(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.extension_reloads.push(id.to_owned());
        Ok(())
    }

    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = g
            .shell_config
            .extensions
            .set_extension_setting(id, key, value.clone());
        if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
            if !ext.values.is_object() {
                ext.values = Value::Object(serde_json::Map::new());
            }
            if let Some(map) = ext.values.as_object_mut() {
                map.insert(key.to_owned(), value);
            }
        }
        Ok(())
    }

    fn notifications_status(&self) -> NotificationsRuntimeStatus {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .notifications_status
            .clone()
    }

    fn set_dnd(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.notifications_status.dnd = enabled;
        Ok(())
    }

    fn send_test_notification(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.test_notifications_sent = g.test_notifications_sent.saturating_add(1);
        Ok(())
    }

    fn set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        self.power_set_stay_awake(enabled)
    }

    fn luau_configs(&self) -> Vec<LuauConfigEntry> {
        vec![
            LuauConfigEntry {
                id: "kylver.keybinds".to_owned(),
                name: "Keybinds Workflow".to_owned(),
                kind: "workflow".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/workflows/keybinds"),
                    user_dir: PathBuf::from("/virtual/config/kylver/workflows/keybinds"),
                    entry_file: "keybinds.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.master".to_owned(),
                name: "Master".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/master"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/master"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.dwindle".to_owned(),
                name: "Dwindle".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/dwindle"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/dwindle"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.scroll".to_owned(),
                name: "Scroll".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/scroll"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/scroll"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
            LuauConfigEntry {
                id: "kylver.floating".to_owned(),
                name: "Floating".to_owned(),
                kind: "layout".to_owned(),
                is_user_override: false,
                target: EditorTarget::BundledPlugin {
                    bundled_dir: PathBuf::from("/usr/share/kylver/layouts/floating"),
                    user_dir: PathBuf::from("/virtual/config/kylver/layouts/floating"),
                    entry_file: "layout.luau".to_owned(),
                },
            },
        ]
    }

    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.editor_opens.push(target.clone());
        Ok("Opened in test editor".to_owned())
    }

    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String> {
        let virtual_user_dir = PathBuf::from("/virtual/config/kylver/themes");
        let file_name = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.to_ascii_lowercase().ends_with(".toml"))
            .ok_or_else(|| format!("Invalid theme path: {}", source_path.display()))?;
        let already_in_user = source_path
            .parent()
            .is_some_and(|parent| parent == virtual_user_dir);
        let (dest, created) = if already_in_user {
            (source_path.to_path_buf(), false)
        } else {
            (virtual_user_dir.join(file_name), true)
        };
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.editor_opens.push(EditorTarget::File(dest.clone()));
        if created {
            Ok(format!(
                "Created user theme override at {} (opened in test editor)",
                dest.display()
            ))
        } else {
            Ok(format!("Opened {} in test editor", dest.display()))
        }
    }

    fn diagnostics(&self) -> SettingsDiagnostics {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = PathBuf::from("/virtual/config/kylver");
        SettingsDiagnostics {
            compositor_connected: true,
            socket_path: "/virtual/runtime/kylver-wayland-0.sock".to_owned(),
            active_layout: g.active_layout.clone(),
            available_layouts: vec![
                "kylver.master".to_owned(),
                "kylver.dwindle".to_owned(),
                "kylver.scroll".to_owned(),
                "kylver.floating".to_owned(),
            ],
            active_decoration: g.theme_snapshot.tokens.decoration.clone(),
            bar_hidden: g.bar_hidden,
            stay_awake: g.stay_awake,
            portal_is_light: g.theme_snapshot.tokens.is_light,
            portal_accent_hex: g.theme_snapshot.tokens.surface.accent.to_hex_rgb(),
            detected_editor: g
                .shell_config
                .general
                .editor
                .clone()
                .unwrap_or_else(|| "nvim (foot)".to_owned()),
            notifications_status: g.notifications_status.clone(),
            theme_path: root.join("theme.toml"),
            themes_dir: root.join("themes"),
            shell_config_path: root.join("shell.toml"),
            keybinds_path: root.join("keybinds.toml"),
            layouts_config_path: root.join("layouts.toml"),
            pins_path: root.join("pins.toml"),
            workflows_dir: root.join("workflows"),
            layouts_dir: root.join("layouts"),
            decorations_dir: root.join("decorations"),
            extensions_dir: root.join("extensions"),
            sync_config_path: root.join("sync.toml"),
            sync_dir: root.join("sync"),
            config_dir: root,
        }
    }

    fn reload_all(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.reload_all_calls = g.reload_all_calls.saturating_add(1);
        Ok(())
    }

    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String> {
        {
            let mut g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.reset_defaults_calls.push(scope.map(str::to_owned));
        }
        match scope {
            Some("appearance") => self.reset_theme_overrides(),
            Some("bar") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.bar = kylver_services::BarConfig::default();
                g.shell_config.bar.layout = Some(default_bar_layout());
                Ok(())
            }
            Some("launcher") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.launcher = kylver_services::LauncherConfig::default();
                Ok(())
            }
            Some("notifications") => {
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config.notifications = kylver_services::NotificationsConfig::default();
                Ok(())
            }
            Some("keybinds") => self.reset_all_keybinds(),
            None => {
                self.reset_theme_overrides()?;
                let mut g = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                g.shell_config = ShellConfig::default();
                g.shell_config.bar.layout = Some(default_bar_layout());
                g.keybinds = KeybindOverrides::default();
                Ok(())
            }
            Some(other) => Err(format!("Unknown reset scope `{other}`")),
        }
    }

    fn focus_settings_window(&self) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)> {
        Some((
            sans.unwrap_or(kylver_kit::DEFAULT_UI_FONT_FAMILY)
                .to_owned(),
            mono.unwrap_or(kylver_kit::DEFAULT_MONO_FONT_FAMILY)
                .to_owned(),
        ))
    }

    // ── Input ─────────────────────────────────────────────────────────────────

    fn load_input_config(&self) -> InputConfigSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .input_config
            .clone()
    }

    fn save_input_config(&self, config: &InputConfig) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.input_config.config = config.clone().normalized();
        Ok(())
    }

    // ── Displays, Backlight, DDC/CI & Night Light ─────────────────────────────

    fn load_displays(&self) -> DisplaysSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .displays
            .clone()
    }

    fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match command {
            MonitorCommand::List => g
                .displays
                .outputs
                .first()
                .cloned()
                .ok_or_else(|| "No connected displays".to_owned()),
            MonitorCommand::Get { name } => {
                if let Some(target) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    g.displays
                        .outputs
                        .iter()
                        .find(|o| o.name == target)
                        .cloned()
                        .ok_or_else(|| format!("Unknown monitor `{target}`"))
                } else {
                    g.displays
                        .outputs
                        .iter()
                        .find(|o| o.focused)
                        .or_else(|| g.displays.outputs.first())
                        .cloned()
                        .ok_or_else(|| "No connected displays".to_owned())
                }
            }
            MonitorCommand::Set {
                name,
                width,
                height,
                refresh_mhz,
                scale_120,
                transform,
                x,
                y,
                mirror_of,
                enabled,
                vrr,
                tearing,
            } => {
                let target = name.trim();
                let enabled_count = g.displays.outputs.iter().filter(|o| o.enabled).count();
                let Some(out) = g.displays.outputs.iter_mut().find(|o| o.name == target) else {
                    return Err(format!("Unknown monitor `{target}`"));
                };
                if enabled == Some(false) && out.enabled && enabled_count <= 1 {
                    return Err("Cannot disable the last active display".to_owned());
                }
                if let Some(w) = width {
                    out.width = w;
                }
                if let Some(h) = height {
                    out.height = h;
                }
                if let Some(r) = refresh_mhz {
                    out.refresh_mhz = r;
                }
                if let Some(s) = scale_120 {
                    out.scale_120 = s.clamp(60, 480);
                }
                if let Some(t) = transform {
                    out.transform = t % 4;
                }
                if let Some(nx) = x {
                    out.x = nx;
                }
                if let Some(ny) = y {
                    out.y = ny;
                }
                if let Some(mirror) = mirror_of {
                    let trimmed = mirror.trim();
                    out.mirror_of = (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
                if let Some(en) = enabled {
                    out.enabled = en;
                }
                if let Some(v) = vrr {
                    out.vrr = v;
                }
                out.vrr_active = out.enabled && out.vrr_capable && matches!(out.vrr, VrrMode::On);
                if let Some(policy) = tearing {
                    out.tearing = policy;
                }
                Ok(out.clone())
            }
        }
    }

    fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String> {
        let _ = order_display_layout_commands(outputs)?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut normalized = outputs.to_vec();
        for out in &mut normalized {
            out.vrr_active = out.enabled && out.vrr_capable && matches!(out.vrr, VrrMode::On);
        }
        g.displays.outputs = normalized;
        Ok(())
    }

    fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g.displays.backlight.available {
            return Err("No backlight device available".to_owned());
        }
        g.displays.backlight.percent = percent.clamp(1, 100);
        Ok(g.displays.backlight.clone())
    }

    fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String> {
        let trimmed = connector.trim();
        if trimmed.is_empty() {
            return Err("Display connector name must not be empty".to_owned());
        }
        let clamped = percent.min(100);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.displays
            .ddc_brightness
            .insert(trimmed.to_owned(), clamped);
        Ok(clamped)
    }

    fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String> {
        let mut next = settings.clone();
        next.target_night_kelvin = next.target_night_kelvin.clamp(1700, 6500);
        next.transition_mins = next.transition_mins.min(MAX_NIGHT_LIGHT_TRANSITION_MINS);
        next.start_minute %= 1440;
        next.end_minute %= 1440;
        next.latitude_deg = next
            .latitude_deg
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-90.0, 90.0));
        next.longitude_deg = next
            .longitude_deg
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-180.0, 180.0));
        next.active = next.enabled && next.mode != "off";
        next.effective_kelvin = if next.active {
            next.target_night_kelvin
        } else {
            6500
        };
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.displays.night_light = next.clone();
        Ok(next)
    }

    // ── Network ───────────────────────────────────────────────────────────────

    fn load_network(&self) -> NetworkSettingsSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .network
            .clone()
    }

    fn network_set_wifi(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.network.snapshot.wireless_enabled = enabled;
        if !enabled {
            g.network.snapshot.active_ssid = None;
            for ap in &mut g.network.snapshot.access_points {
                ap.active = false;
            }
        }
        Ok(())
    }

    fn network_scan(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.network_scans = g.network_scans.saturating_add(1);
        Ok(())
    }

    fn network_connect(&self, ssid: &str, _passphrase: Option<&str>) -> Result<(), String> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err("Wi-Fi SSID must not be empty".to_owned());
        }
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.network.snapshot.wireless_enabled = true;
        g.network.snapshot.active_ssid = Some(trimmed.to_owned());
        let mut matched_strength = 75u8;
        for ap in &mut g.network.snapshot.access_points {
            ap.active = ap.ssid == trimmed;
            if ap.active {
                matched_strength = ap.strength;
            }
        }
        g.network.snapshot.signal_strength = matched_strength;
        if !g.network.saved_profiles.iter().any(|p| p.name == trimmed) {
            g.network.saved_profiles.push(SavedNetworkProfile {
                uuid: format!("wifi-{trimmed}"),
                name: trimmed.to_owned(),
                kind: "802-11-wireless".to_owned(),
                autoconnect: true,
            });
        }
        Ok(())
    }

    fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = iface
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| g.network.snapshot.active_iface.clone());
        if let Some(target_iface) = target {
            let mut disconnected_wifi = false;
            for dev in &mut g.network.snapshot.devices {
                if dev.iface == target_iface {
                    dev.connected = false;
                    dev.state = 30;
                    if dev.kind == NetworkKind::Wifi {
                        disconnected_wifi = true;
                    }
                }
            }
            if disconnected_wifi {
                g.network.snapshot.active_ssid = None;
                for ap in &mut g.network.snapshot.access_points {
                    ap.active = false;
                }
            }
            if g.network.snapshot.active_iface.as_deref() == Some(target_iface.as_str()) {
                let next_active = g
                    .network
                    .snapshot
                    .devices
                    .iter()
                    .find(|d| d.connected)
                    .cloned();
                match next_active {
                    Some(dev) => {
                        g.network.snapshot.active_kind = dev.kind;
                        g.network.snapshot.active_iface = Some(dev.iface);
                    }
                    None => {
                        g.network.snapshot.active_kind = NetworkKind::Disconnected;
                        g.network.snapshot.active_iface = None;
                        g.network.snapshot.connectivity = ConnectivityState::None;
                    }
                }
            }
        }
        Ok(())
    }

    fn network_forget(&self, ssid: &str) -> Result<(), String> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err("Wi-Fi SSID must not be empty".to_owned());
        }
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.network.saved_profiles.retain(|p| p.name != trimmed);
        if g.network.snapshot.active_ssid.as_deref() == Some(trimmed) {
            g.network.snapshot.active_ssid = None;
            for ap in &mut g.network.snapshot.access_points {
                if ap.ssid == trimmed {
                    ap.active = false;
                }
            }
        }
        Ok(())
    }

    fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String> {
        let trimmed = uuid.trim();
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(profile) = g
            .network
            .saved_profiles
            .iter_mut()
            .find(|p| p.uuid == trimmed)
        else {
            return Err(format!("Unknown saved network profile `{trimmed}`"));
        };
        profile.autoconnect = autoconnect;
        Ok(())
    }

    fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String> {
        let trimmed = uuid.trim();
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(vpn) = g
            .network
            .snapshot
            .vpns
            .iter_mut()
            .find(|v| v.uuid == trimmed || v.name == trimmed)
        else {
            return Err(format!("Unknown VPN profile `{trimmed}`"));
        };
        vpn.active = active;
        vpn.state = if active { 2 } else { 0 };
        vpn.active_path = active.then(|| {
            format!(
                "/org/freedesktop/NetworkManager/ActiveConnection/{}",
                vpn.uuid
            )
        });
        let active_name = g
            .network
            .snapshot
            .vpns
            .iter()
            .find(|v| v.active)
            .map(|v| v.name.clone());
        g.network.snapshot.active_vpn = active_name;
        Ok(())
    }

    // ── Bluetooth ─────────────────────────────────────────────────────────────

    fn load_bluetooth(&self) -> BluetoothSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bluetooth
            .clone()
    }

    fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(adapter) = g.bluetooth.adapters.first_mut() else {
            return Err("No Bluetooth adapter available".to_owned());
        };
        adapter.powered = powered;
        if !powered {
            adapter.discovering = false;
            adapter.discoverable = false;
            for dev in &mut g.bluetooth.devices {
                dev.connected = false;
            }
        }
        Ok(())
    }

    fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(adapter) = g.bluetooth.adapters.first_mut() else {
            return Err("No Bluetooth adapter available".to_owned());
        };
        adapter.discoverable = discoverable;
        Ok(())
    }

    fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(adapter) = g.bluetooth.adapters.first_mut() else {
            return Err("No Bluetooth adapter available".to_owned());
        };
        adapter.discovering = discovering;
        Ok(())
    }

    fn bluetooth_connect(&self, address: &str) -> Result<(), String> {
        let normalized = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(dev) = g
            .bluetooth
            .devices
            .iter_mut()
            .find(|d| d.address.eq_ignore_ascii_case(&normalized))
        else {
            return Err(format!("Unknown Bluetooth device `{normalized}`"));
        };
        dev.connected = true;
        dev.paired = true;
        Ok(())
    }

    fn bluetooth_disconnect(&self, address: &str) -> Result<(), String> {
        let normalized = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(dev) = g
            .bluetooth
            .devices
            .iter_mut()
            .find(|d| d.address.eq_ignore_ascii_case(&normalized))
        else {
            return Err(format!("Unknown Bluetooth device `{normalized}`"));
        };
        dev.connected = false;
        Ok(())
    }

    fn bluetooth_pair(&self, address: &str) -> Result<(), String> {
        let normalized = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(dev) = g
            .bluetooth
            .devices
            .iter_mut()
            .find(|d| d.address.eq_ignore_ascii_case(&normalized))
        else {
            return Err(format!("Unknown Bluetooth device `{normalized}`"));
        };
        dev.paired = true;
        Ok(())
    }

    fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String> {
        let normalized = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(dev) = g
            .bluetooth
            .devices
            .iter_mut()
            .find(|d| d.address.eq_ignore_ascii_case(&normalized))
        else {
            return Err(format!("Unknown Bluetooth device `{normalized}`"));
        };
        dev.trusted = trusted;
        Ok(())
    }

    fn bluetooth_remove(&self, address: &str) -> Result<(), String> {
        let normalized = validate_bluetooth_address(address).map_err(|e| e.to_string())?;
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = g.bluetooth.devices.len();
        g.bluetooth
            .devices
            .retain(|d| !d.address.eq_ignore_ascii_case(&normalized));
        if g.bluetooth.devices.len() == before {
            return Err(format!("Unknown Bluetooth device `{normalized}`"));
        }
        Ok(())
    }

    // ── Audio ─────────────────────────────────────────────────────────────────

    fn load_audio(&self) -> PipeWireSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .audio
            .clone()
    }

    fn audio_set_default_sink(&self, id: u32) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g.audio.sinks.iter().any(|s| s.id == id) {
            return Err(format!("Unknown audio sink `{id}`"));
        }
        g.audio.default_sink_id = Some(id);
        for sink in &mut g.audio.sinks {
            sink.is_default = sink.id == id;
        }
        Ok(())
    }

    fn audio_set_default_source(&self, id: u32) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g.audio.sources.iter().any(|s| s.id == id) {
            return Err(format!("Unknown audio source `{id}`"));
        }
        g.audio.default_source_id = Some(id);
        for src in &mut g.audio.sources {
            src.is_default = src.id == id;
        }
        Ok(())
    }

    fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("Audio volume must be finite".to_owned());
        }
        let clamped = clamp_volume(volume);
        let pct = volume_to_percent(clamped);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found = false;
        for sink in &mut g.audio.sinks {
            if sink.id == id {
                sink.volume = clamped;
                sink.volume_pct = pct;
                found = true;
            }
        }
        for src in &mut g.audio.sources {
            if src.id == id {
                src.volume = clamped;
                src.volume_pct = pct;
                found = true;
            }
        }
        if !found {
            return Err(format!("Unknown audio device `{id}`"));
        }
        Ok(())
    }

    fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut found = false;
        for sink in &mut g.audio.sinks {
            if sink.id == id {
                sink.muted = muted;
                found = true;
            }
        }
        for src in &mut g.audio.sources {
            if src.id == id {
                src.muted = muted;
                found = true;
            }
        }
        if !found {
            return Err(format!("Unknown audio device `{id}`"));
        }
        Ok(())
    }

    fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("Audio stream volume must be finite".to_owned());
        }
        let clamped = clamp_volume(volume);
        let pct = volume_to_percent(clamped);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stream) = g.audio.streams.iter_mut().find(|s| s.id == id) else {
            return Err(format!("Unknown audio stream `{id}`"));
        };
        stream.volume = clamped;
        stream.volume_pct = pct;
        Ok(())
    }

    fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stream) = g.audio.streams.iter_mut().find(|s| s.id == id) else {
            return Err(format!("Unknown audio stream `{id}`"));
        };
        stream.muted = muted;
        Ok(())
    }

    fn audio_test_sound(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.audio_test_sounds = g.audio_test_sounds.saturating_add(1);
        Ok(())
    }

    // ── Power & Idle ──────────────────────────────────────────────────────────

    fn load_power_lock(&self) -> PowerLockSnapshot {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snap = g.power_lock.clone();
        snap.stay_awake = g.stay_awake;
        snap
    }

    fn power_set_profile(&self, profile: &str) -> Result<(), String> {
        let trimmed = profile.trim();
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g
            .power_lock
            .power
            .power_profiles
            .profiles
            .iter()
            .any(|p| p == trimmed)
        {
            return Err(format!("Unknown power profile `{trimmed}`"));
        }
        g.power_lock.power.power_profiles.active_profile = trimmed.to_owned();
        Ok(())
    }

    fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String> {
        let clamped = pct.clamp(MIN_CHARGE_LIMIT_PERCENT, MAX_CHARGE_LIMIT_PERCENT);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g.power_lock.charge_limit_supported {
            return Err("Battery charge limit is not supported".to_owned());
        }
        g.power_lock.charge_limit_enabled = enabled;
        g.power_lock.charge_limit_pct = clamped;
        let mut cl = g.power_lock.power.charge_limit.clone();
        cl.enabled = enabled;
        cl.percent = clamped;
        cl.top_up_active = false;
        g.power_lock.power.set_charge_limit_snapshot(cl);
        Ok(())
    }

    fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.stay_awake = enabled;
        g.power_lock.stay_awake = enabled;
        if let Some(mon) = &mut g.power_lock.idle_monitor {
            mon.stay_awake = enabled;
        }
        Ok(())
    }

    // ── XDG Autostart Applications ────────────────────────────────────────────

    fn list_autostart(&self) -> Vec<AutostartEntry> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .autostart
            .clone()
    }

    fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = g.autostart.iter_mut().find(|e| e.id == id) else {
            return Err(format!("Autostart entry `{id}` not found"));
        };
        entry.enabled = enabled;
        if entry.source == AutostartSource::System && !enabled {
            entry.source = AutostartSource::SystemOverridden;
            entry.desktop_path = PathBuf::from(format!("/virtual/config/autostart/{id}.desktop"));
        } else if entry.source == AutostartSource::SystemOverridden && enabled {
            entry.source = AutostartSource::System;
            entry.desktop_path = PathBuf::from(format!("/etc/xdg/autostart/{id}.desktop"));
        }
        Ok(entry.clone())
    }

    fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String> {
        let name = spec.name.trim();
        let exec = spec.exec.trim();
        if name.is_empty() || exec.is_empty() {
            return Err("Autostart name and exec must not be empty".to_owned());
        }
        let base_slug = kylver_services::launcher::slugify(name);
        let base_id = if base_slug.is_empty() {
            "custom-app".to_owned()
        } else {
            base_slug
        };
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut id = base_id.clone();
        let mut suffix = 2u32;
        while g.autostart.iter().any(|e| e.id == id) {
            id = format!("{base_id}-{suffix}");
            suffix = suffix.saturating_add(1);
        }
        let entry = AutostartEntry {
            desktop_path: PathBuf::from(format!("/virtual/config/autostart/{id}.desktop")),
            id,
            name: name.to_owned(),
            comment: spec.comment.trim().to_owned(),
            exec: exec.to_owned(),
            icon: spec.icon.trim().to_owned(),
            enabled: true,
            terminal: spec.terminal,
            source: AutostartSource::User,
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        };
        g.autostart.push(entry.clone());
        g.autostart.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(entry)
    }

    fn remove_autostart(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = g.autostart.iter().position(|e| e.id == id) else {
            return Err(format!("Autostart entry `{id}` not found"));
        };
        if g.autostart[pos].source == AutostartSource::System {
            return Err(format!(
                "Cannot delete system autostart entry `{id}`; disable it instead"
            ));
        }
        g.autostart.remove(pos);
        Ok(())
    }

    // ── Launcher Command Runner ───────────────────────────────────────────────

    fn clear_command_history(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.command_history_clears = g.command_history_clears.saturating_add(1);
        Ok(())
    }

    // ── External App Sync ─────────────────────────────────────────────────────

    fn sync_status(&self) -> SyncStatusSnapshot {
        let g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let targets = g
            .sync_targets
            .iter()
            .map(|t| SyncTargetSummary {
                id: t.id.clone(),
                name: t.name.clone(),
                category: t.category.as_str().to_owned(),
                source: match t.source {
                    ManifestSource::Bundled => "bundled".to_owned(),
                    ManifestSource::User => "user".to_owned(),
                },
                mode: t.mode,
                tone_override: t.tone_override,
                effective_tone: t.effective_tone,
                detected: t.detected,
                active: t.active,
                status: t.status,
                last_run_unix: t.last_run_unix,
                last_error: t.last_error.clone(),
                conflict_paths: t.conflict_paths.clone(),
                owned_file_count: t.owned_file_count,
            })
            .collect();
        SyncStatusSnapshot {
            enabled: g.sync_enabled,
            auto_sync_on_change: g.sync_auto,
            global_tone: g.sync_global_tone,
            last_context_hash: Some("sha256:fixture".to_owned()),
            targets,
        }
    }

    fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_targets
            .clone()
    }

    fn sync_set_enabled(&self, enabled: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_enabled = enabled;
        Ok(())
    }

    fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_auto = auto_sync;
        Ok(())
    }

    fn sync_set_global_tone(&self, tone: ThemeTone) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_global_tone = tone;
        for target in &mut g.sync_targets {
            if target.tone_override.is_none() {
                target.effective_tone = tone;
            }
        }
        Ok(())
    }

    fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) else {
            return Err(format!("Unknown sync target `{id}`"));
        };
        target.mode = mode;
        target.active = match mode {
            SyncTargetMode::Enabled => true,
            SyncTargetMode::Disabled => false,
            SyncTargetMode::Auto => target.detected,
        };
        target.status = match mode {
            SyncTargetMode::Disabled => SyncTargetState::Disabled,
            SyncTargetMode::Auto if !target.detected => SyncTargetState::NotDetected,
            _ => match target.status {
                SyncTargetState::Disabled | SyncTargetState::NotDetected => {
                    SyncTargetState::NeverRun
                }
                other => other,
            },
        };
        Ok(())
    }

    fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let global = g.sync_global_tone;
        let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) else {
            return Err(format!("Unknown sync target `{id}`"));
        };
        target.tone_override = tone.as_tone();
        target.effective_tone = target.tone_override.unwrap_or(global);
        Ok(())
    }

    fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) else {
            return Err(format!("Unknown sync target `{id}`"));
        };
        target.user_settings.insert(key.to_owned(), value.clone());
        target.resolved_settings.insert(key.to_owned(), value);
        Ok(())
    }

    fn sync_reset_target_settings(&self, id: &str) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) else {
            return Err(format!("Unknown sync target `{id}`"));
        };
        target.user_settings.clear();
        target.resolved_settings = target.defaults.clone();
        Ok(())
    }

    fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_run_calls.push((target.map(str::to_owned), force));
        if let Some(id) = target
            && !g.sync_targets.iter().any(|t| t.id == id)
        {
            return Err(format!("Unknown sync target `{id}`"));
        }
        let enabled = g.sync_enabled;
        let mut outcomes = Vec::new();
        for item in &mut g.sync_targets {
            let selected = match target {
                Some(id) => item.id == id,
                None => enabled && item.active,
            };
            if !selected {
                continue;
            }
            if !force && !item.conflict_paths.is_empty() {
                outcomes.push(SyncTargetRunOutcome {
                    target_id: item.id.clone(),
                    status: SyncTargetState::Conflict,
                    conflicts: item.conflict_paths.clone(),
                    ..SyncTargetRunOutcome::default()
                });
                continue;
            }
            item.conflict_paths.clear();
            item.last_error = None;
            item.status = SyncTargetState::Ok;
            item.last_run_unix = Some(1_797_200_100);
            item.owned_file_count = item.owned_file_count.max(1);
            outcomes.push(SyncTargetRunOutcome {
                target_id: item.id.clone(),
                status: SyncTargetState::Ok,
                files_written: 1,
                files_unchanged: 0,
                gsettings_changed: usize::from(item.id == "kylver.gtk"),
                reloads_fired: usize::from(item.category == SyncCategory::Terminal),
                conflicts: Vec::new(),
                error: None,
            });
        }
        Ok(SyncRunReport { targets: outcomes })
    }

    fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_preview_calls.push(target.map(str::to_owned));
        if let Some(id) = target
            && !g.sync_targets.iter().any(|t| t.id == id)
        {
            return Err(format!("Unknown sync target `{id}`"));
        }
        let global_tone = g.sync_global_tone;
        let base_tokens = g.theme_snapshot.tokens.clone();
        let enabled = g.sync_enabled;
        let mut previews = Vec::new();
        for item in &g.sync_targets {
            let selected = match target {
                Some(id) => item.id == id,
                None => enabled && item.active,
            };
            if !selected {
                continue;
            }
            let toned = base_tokens.with_tone(item.effective_tone);
            let bg_hex = toned.surface.base.to_hex_rgb();
            let fg_hex = toned.text.base.to_hex_rgb();
            let accent_hex = toned.surface.accent.to_hex_rgb();
            let slug = item.id.strip_prefix("kylver.").unwrap_or(&item.id);
            let file_path = format!("/virtual/config/{slug}/kylver-theme.conf");
            let conflict = !item.conflict_paths.is_empty();
            let diff = format!(
                "--- {file_path}\n+++ {file_path}\n@@ -1,3 +1,3 @@\n-background #101218\n+background {bg_hex}\n-foreground #d8dee9\n+foreground {fg_hex}\n-accent #5e9cff\n+accent {accent_hex}\n"
            );
            let gsettings = if item.id == "kylver.gtk" {
                vec![format!(
                    "org.gnome.desktop.interface color-scheme = '{}'",
                    if toned.is_light {
                        "prefer-light"
                    } else {
                        "prefer-dark"
                    }
                )]
            } else {
                Vec::new()
            };
            let reloads = match item.id.as_str() {
                "kylver.kitty" => vec!["signal SIGUSR1 -> kitty".to_owned()],
                "kylver.ghostty" => vec!["signal SIGUSR2 -> ghostty".to_owned()],
                "kylver.btop" => vec!["signal SIGUSR2 -> btop".to_owned()],
                _ => Vec::new(),
            };
            previews.push(SyncTargetPreview {
                target_id: item.id.clone(),
                detected: item.detected,
                active: item.active,
                effective_tone: item.effective_tone,
                files: vec![SyncFileDiff {
                    path: file_path,
                    op_kind: "write".to_owned(),
                    changed: true,
                    conflict,
                    unified_diff: diff,
                }],
                gsettings,
                reloads,
                error: item.last_error.clone(),
            });
        }
        Ok(SyncPreviewReport {
            global_tone,
            targets: previews,
        })
    }

    fn sync_revert(&self, id: &str) -> Result<SyncTargetRunOutcome, String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_revert_calls.push(id.to_owned());
        let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) else {
            return Err(format!("Unknown sync target `{id}`"));
        };
        let reverted_files = target.owned_file_count;
        target.owned_file_count = 0;
        target.conflict_paths.clear();
        target.last_error = None;
        target.status = match target.mode {
            SyncTargetMode::Disabled => SyncTargetState::Disabled,
            SyncTargetMode::Auto if !target.detected => SyncTargetState::NotDetected,
            _ => SyncTargetState::NeverRun,
        };
        Ok(SyncTargetRunOutcome {
            target_id: id.to_owned(),
            status: SyncTargetState::Ok,
            files_written: reverted_files,
            ..SyncTargetRunOutcome::default()
        })
    }

    fn sync_reload_plugins(&self) -> Result<(), String> {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.sync_reload_calls = g.sync_reload_calls.saturating_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_theme_file_on_edit_copies_system_theme_without_clobbering_user_override() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sys_themes = tmp.path().join("usr/share/kylver/themes");
        let user_themes = tmp.path().join("config/kylver/themes");
        fs::create_dir_all(&sys_themes).expect("create sys themes dir");

        let sys_theme = sys_themes.join("everforest.toml");
        let original = "preset = \"kylver-dark\"\n[surface]\naccent = \"#a7c080\"\n";
        fs::write(&sys_theme, original).expect("write system theme");

        // First edit of a system theme creates a user override copy in user_themes.
        let (dest, created) =
            copy_theme_file_on_edit(&sys_theme, &user_themes).expect("copy system theme");
        let expected_dest = user_themes.join("everforest.toml");
        assert_eq!(dest, expected_dest);
        assert!(created, "first edit must report created=true");
        assert_eq!(
            fs::read_to_string(&expected_dest).expect("read copied theme"),
            original
        );
        assert_eq!(
            fs::read_to_string(&sys_theme).expect("system theme remains untouched"),
            original
        );

        // User customizes their override; clicking edit on the system theme again must NEVER
        // overwrite their edits.
        let customized = "preset = \"kylver-dark\"\n[surface]\naccent = \"#83c092\"\n";
        fs::write(&expected_dest, customized).expect("customize user override");

        let (dest_again, created_again) =
            copy_theme_file_on_edit(&sys_theme, &user_themes).expect("re-edit system theme");
        assert_eq!(dest_again, expected_dest);
        assert!(
            !created_again,
            "existing user override must report created=false"
        );
        assert_eq!(
            fs::read_to_string(&expected_dest).expect("read preserved user override"),
            customized
        );
        assert_eq!(
            fs::read_to_string(&sys_theme).expect("system theme still untouched"),
            original
        );

        // Editing a file already inside user_themes returns it directly without copying.
        let (user_dest, user_created) =
            copy_theme_file_on_edit(&expected_dest, &user_themes).expect("edit user theme");
        assert_eq!(user_dest, expected_dest);
        assert!(!user_created);
    }

    #[test]
    fn copy_theme_file_on_edit_rejects_non_toml_paths() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bad_file = tmp.path().join("README.md");
        fs::write(&bad_file, "hello").expect("write bad file");
        let user_themes = tmp.path().join("themes");

        let err = copy_theme_file_on_edit(&bad_file, &user_themes)
            .expect_err("non-.toml paths must be rejected");
        assert!(err.contains(".toml"));
    }

    #[test]
    fn parse_shell_extensions_payload_matches_shell_core_wire_contract() {
        let wire = serde_json::json!([
            {
                "id": "kylver.clock",
                "name": "Clock",
                "version": "1.2.0",
                "description": "Bar clock widget",
                "is_bar_widget": true,
                "source": "bundled",
                "dir_path": "/usr/share/kylver/extensions/kylver.clock",
                "entry_file": "init.luau",
                "enabled": true,
                "status": "active",
                "error_message": null,
                "error_traceback": null,
                "schema": [
                    {
                        "key": "format",
                        "label": "Format",
                        "type": "string",
                        "placeholder": "%H:%M"
                    }
                ],
                "values": {
                    "format": "%H:%M"
                }
            },
            {
                "id": "user.broken",
                "name": "Broken",
                "version": "0.1.0",
                "description": "Fails on load",
                "is_bar_widget": false,
                "source": "user",
                "dir_path": "/home/test/.config/kylver/extensions/user.broken",
                "entry_file": "main.luau",
                "enabled": true,
                "status": "error",
                "error_message": "syntax error",
                "error_traceback": "main.luau:3: expected '='",
                "schema": [],
                "values": {}
            },
            {
                "id": "kylver.perf",
                "name": "Perf",
                "version": "0.1.0",
                "description": "Performance overlay",
                "is_bar_widget": true,
                "source": "bundled",
                "dir_path": "/usr/share/kylver/extensions/kylver.perf",
                "entry_file": "init.luau",
                "enabled": false,
                "status": "disabled",
                "error_message": null,
                "error_traceback": null,
                "schema": [],
                "values": {}
            }
        ]);

        let parsed = parse_shell_extensions_payload(&wire, Path::new("/home/test/.config/kylver"))
            .expect("must parse shell-core list-extensions payload");
        assert_eq!(parsed.len(), 3);

        assert_eq!(parsed[0].id, "kylver.clock");
        assert_eq!(parsed[0].health, ExtensionHealth::Active);
        assert_eq!(parsed[0].settings_schema.len(), 1);
        assert_eq!(parsed[0].settings_schema[0].key, "format");
        assert_eq!(parsed[0].values["format"], "%H:%M");
        assert_eq!(
            parsed[0].bundled_dir.as_deref(),
            Some(Path::new("/usr/share/kylver/extensions/kylver.clock"))
        );
        assert_eq!(
            parsed[0].user_dir.as_deref(),
            Some(Path::new(
                "/home/test/.config/kylver/extensions/kylver.clock"
            ))
        );

        assert_eq!(parsed[1].id, "user.broken");
        assert_eq!(
            parsed[1].health,
            ExtensionHealth::Error("syntax error\n\nmain.luau:3: expected '='".to_owned())
        );
        assert!(parsed[1].bundled_dir.is_none());
        assert_eq!(
            parsed[1].user_dir.as_deref(),
            Some(Path::new(
                "/home/test/.config/kylver/extensions/user.broken"
            ))
        );
        assert_eq!(parsed[1].entry_file, "main.luau");

        assert_eq!(parsed[2].id, "kylver.perf");
        assert!(!parsed[2].enabled);
        assert_eq!(parsed[2].health, ExtensionHealth::Disabled);
    }

    #[test]
    fn live_settings_host_loads_layered_shell_config_and_saves_only_user_path() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let sys_cfg = tmp.path().join("system/shell.toml");
        let user_cfg = tmp.path().join("config/shell.toml");
        fs::create_dir_all(sys_cfg.parent().expect("sys parent")).expect("mkdir sys");
        fs::create_dir_all(user_cfg.parent().expect("user parent")).expect("mkdir user");

        let sys_raw = "[bar]\nfloating = true\n\n[idle]\nlock_secs = 600\n";
        fs::write(&sys_cfg, sys_raw).expect("write sys shell.toml");
        fs::write(&user_cfg, "[bar]\nposition = \"bottom\"\n").expect("write user shell.toml");

        let host = LiveSettingsHost::with_service_paths(
            paths,
            Some(tmp.path().join("config/keybinds.toml")),
            tmp.path().join("missing.sock"),
            None,
        );

        let loaded = host.shell_config();
        assert!(loaded.bar.floating);
        assert_eq!(loaded.idle.lock_secs, 600);
        assert_eq!(loaded.bar.position, kylver_services::BarPosition::Bottom);

        let mut updated = loaded;
        updated.bar.position = kylver_services::BarPosition::Right;
        host.save_shell_config(&updated)
            .expect("save_shell_config must succeed");

        assert_eq!(
            fs::read_to_string(&sys_cfg).expect("read sys shell.toml"),
            sys_raw
        );
        assert!(
            fs::read_to_string(&user_cfg)
                .expect("read user shell.toml")
                .contains("position = \"right\"")
        );
    }

    #[test]
    fn find_bundled_subdir_with_resolves_xdg_data_home_xdg_data_dirs_and_dev_fallbacks() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let home = tmp.path().join("home/alice");
        let data_home_ext = home.join(".local/share/kylver/extensions/kylver.clock");
        let xdg_hi = tmp.path().join("opt/hi/share");
        let xdg_lo = tmp.path().join("opt/lo/share");
        let hi_deco = xdg_hi.join("kylver/decorations/neon");
        let lo_deco = xdg_lo.join("kylver/decorations/neon");
        let cwd_repo = tmp.path().join("repo");
        let cwd_layout = cwd_repo.join("layouts/master");

        fs::create_dir_all(&data_home_ext).expect("mkdir data_home ext");
        fs::create_dir_all(&hi_deco).expect("mkdir hi deco");
        fs::create_dir_all(&lo_deco).expect("mkdir lo deco");
        fs::create_dir_all(&cwd_layout).expect("mkdir cwd layout");

        let env = XdgEnv {
            home: Some(home),
            xdg_data_dirs: Some(format!("{}:{}", xdg_hi.display(), xdg_lo.display())),
            cwd: Some(cwd_repo),
            ..XdgEnv::default()
        };

        // ~/.local/share/kylver/extensions wins over lower data dirs.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "extensions", "kylver.clock"),
            data_home_ext
        );
        // Higher-priority $XDG_DATA_DIRS entry wins over lower entry.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "decorations", "neon"),
            hi_deco
        );
        // Dev checkout fallback resolves when data dirs don't contain the layout.
        assert_eq!(
            LiveSettingsHost::find_bundled_subdir_with(&env, None, "layouts", "master"),
            cwd_layout
        );
    }

    #[test]
    fn default_bar_layout_matches_five_zone_bundled_bar_spec() {
        let layout = default_bar_layout();
        assert_eq!(layout.left, vec!["kylver.workspaces"]);
        assert_eq!(layout.center_begin, vec!["kylver.media"]);
        assert_eq!(layout.center, vec!["kylver.clock"]);
        assert_eq!(layout.center_end, vec!["kylver.indicators"]);
        assert_eq!(
            layout.right,
            vec![
                "kylver.tray",
                "kylver.keyboard-layout",
                "kylver.bluetooth",
                "kylver.audio",
                "kylver.network",
                "kylver.notifications",
                "kylver.power",
            ]
        );
        // Normalized layout must preserve exact membership with zero duplicates.
        assert_eq!(layout.clone().normalized(), layout);
    }

    #[test]
    fn discover_cursor_themes_in_filters_valid_cursor_subdirectories() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir_a = tmp.path().join("icons_a");
        let dir_b = tmp.path().join("icons_b");
        fs::create_dir_all(dir_a.join("Adwaita/cursors")).expect("Adwaita");
        fs::create_dir_all(dir_a.join("hicolor/scalable")).expect("non-cursor icon theme");
        fs::create_dir_all(dir_a.join("default/cursors")).expect("default alias skipped");
        fs::create_dir_all(dir_a.join(".hidden/cursors")).expect("hidden skipped");
        fs::create_dir_all(dir_b.join("Bibata-Modern-Classic/cursors")).expect("Bibata");
        fs::create_dir_all(dir_b.join("Adwaita/cursors")).expect("duplicate");

        assert_eq!(
            discover_cursor_themes_in(&[dir_a, dir_b]),
            vec!["Adwaita".to_owned(), "Bibata-Modern-Classic".to_owned()]
        );
    }

    #[test]
    fn in_memory_settings_host_hardware_and_service_mutations_round_trip() {
        let host = InMemorySettingsHost::new();

        // 1. Input fixtures & mutation round-trip.
        let input = host.load_input_config();
        assert_eq!(input.config.keyboard.layout, "us,de");
        assert!(
            input
                .available_cursor_themes
                .contains(&"Adwaita".to_owned())
        );
        assert_eq!(input.connected_devices.len(), 3);
        let mut updated_input = input.config;
        updated_input.keyboard.layout = "us,de,jp".to_owned();
        updated_input.touchpad.natural_scroll = false;
        updated_input.cursor.size = Some(32);
        host.save_input_config(&updated_input).expect("save input");
        let reloaded_input = host.load_input_config();
        assert_eq!(reloaded_input.config.keyboard.layout, "us,de,jp");
        assert!(!reloaded_input.config.touchpad.natural_scroll);
        assert_eq!(reloaded_input.config.cursor.size, Some(32));

        // 2. Displays fixtures & mutation round-trip.
        let displays = host.load_displays();
        assert_eq!(displays.outputs.len(), 2);
        assert_eq!(displays.outputs[0].name, "eDP-1");
        assert_eq!(displays.outputs[1].name, "DP-1");
        assert_eq!(displays.ddc_brightness.get("DP-1"), Some(&80));
        let updated_dp = host
            .apply_monitor_command(MonitorCommand::Set {
                name: "DP-1".to_owned(),
                width: None,
                height: None,
                refresh_mhz: None,
                scale_120: Some(150),
                transform: Some(1),
                x: Some(1920),
                y: Some(0),
                mirror_of: None,
                enabled: None,
                vrr: Some(VrrMode::FullscreenOnly),
                tearing: Some(kylver_protocol::ipc::TearingPolicy::Fullscreen),
            })
            .expect("apply monitor set");
        assert_eq!(updated_dp.scale_120, 150);
        assert_eq!(updated_dp.transform, 1);
        assert_eq!(updated_dp.vrr, VrrMode::FullscreenOnly);
        assert_eq!(
            updated_dp.tearing,
            kylver_protocol::ipc::TearingPolicy::Fullscreen
        );

        let bl = host.set_backlight_percent(55).expect("set backlight");
        assert_eq!(bl.percent, 55);
        assert_eq!(host.set_ddc_brightness("DP-1", 65).expect("set ddc"), 65);

        let mut nl = displays.night_light;
        nl.target_night_kelvin = 3400;
        nl.mode = "manual".to_owned();
        let applied_nl = host.set_night_light(&nl).expect("set night light");
        assert_eq!(applied_nl.effective_kelvin, 3400);
        assert!(applied_nl.active);

        let mut layout = host.load_displays().outputs;
        layout[1].x = 2000;
        host.save_display_layout(&layout).expect("save layout");
        assert_eq!(host.load_displays().outputs[1].x, 2000);

        // 3. Network fixtures & mutation round-trip.
        let net = host.load_network();
        assert_eq!(net.snapshot.access_points.len(), 3);
        assert_eq!(net.saved_profiles.len(), 2);
        assert_eq!(net.snapshot.vpns.len(), 1);
        host.network_scan().expect("network scan");
        assert_eq!(host.network_scans(), 1);
        host.network_connect("Studio-Guest", Some("passphrase"))
            .expect("wifi connect");
        assert_eq!(
            host.load_network().snapshot.active_ssid.as_deref(),
            Some("Studio-Guest")
        );
        host.network_set_autoconnect("wifi-kylver-0001", false)
            .expect("autoconnect");
        assert!(
            !host
                .load_network()
                .saved_profiles
                .iter()
                .find(|p| p.uuid == "wifi-kylver-0001")
                .expect("profile")
                .autoconnect
        );
        host.network_vpn_toggle("wg-work-0001", true)
            .expect("vpn connect");
        assert_eq!(
            host.load_network().snapshot.active_vpn.as_deref(),
            Some("Work WireGuard")
        );
        host.network_vpn_toggle("wg-work-0001", false)
            .expect("vpn disconnect");
        assert!(host.load_network().snapshot.active_vpn.is_none());
        host.network_forget("Studio-Guest").expect("forget");
        host.network_set_wifi(false).expect("disable wifi");
        assert!(!host.load_network().snapshot.wireless_enabled);
        host.network_disconnect(Some("enp4s0"))
            .expect("disconnect eth");

        // 4. Bluetooth fixtures & mutation round-trip.
        let bt = host.load_bluetooth();
        assert_eq!(bt.adapters.len(), 1);
        assert_eq!(bt.devices.len(), 3);
        host.bluetooth_set_discoverable(true)
            .expect("bt discoverable");
        host.bluetooth_set_discovery(true).expect("bt discovery");
        assert!(host.load_bluetooth().adapters[0].discoverable);
        assert!(host.load_bluetooth().adapters[0].discovering);
        host.bluetooth_pair("11:22:33:44:55:03").expect("bt pair");
        host.bluetooth_set_trusted("11:22:33:44:55:03", true)
            .expect("bt trust");
        host.bluetooth_connect("11:22:33:44:55:03")
            .expect("bt connect");
        let dev3 = host
            .load_bluetooth()
            .devices
            .into_iter()
            .find(|d| d.address == "11:22:33:44:55:03")
            .expect("dev3");
        assert!(dev3.paired && dev3.trusted && dev3.connected);
        host.bluetooth_disconnect("11:22:33:44:55:03")
            .expect("bt disconnect");
        host.bluetooth_remove("11:22:33:44:55:03")
            .expect("bt remove");
        assert_eq!(host.load_bluetooth().devices.len(), 2);
        host.bluetooth_set_powered(false).expect("bt power off");
        assert!(!host.load_bluetooth().adapters[0].powered);

        // 5. Audio fixtures & mutation round-trip.
        let audio = host.load_audio();
        assert_eq!(audio.sinks.len(), 2);
        assert_eq!(audio.sources.len(), 2);
        assert_eq!(audio.playback_streams().len(), 2);
        assert_eq!(audio.record_streams().len(), 1);
        assert!(audio.mic_peak.active);
        host.audio_set_default_sink(43).expect("default sink");
        host.audio_set_default_source(53).expect("default source");
        host.audio_set_volume(43, 0.5).expect("sink volume");
        host.audio_set_muted(43, true).expect("sink mute");
        host.audio_set_stream_volume(61, 0.35)
            .expect("stream volume");
        host.audio_set_stream_muted(61, true).expect("stream mute");
        host.audio_test_sound().expect("test sound");
        assert_eq!(host.audio_test_sounds(), 1);
        let audio_after = host.load_audio();
        assert_eq!(audio_after.default_sink_id, Some(43));
        assert_eq!(audio_after.default_source_id, Some(53));
        assert_eq!(
            audio_after
                .sinks
                .iter()
                .find(|s| s.id == 43)
                .expect("sink 43")
                .volume_pct,
            50
        );
        assert!(
            audio_after
                .streams
                .iter()
                .find(|s| s.id == 61)
                .expect("stream 61")
                .muted
        );

        // 6. Power & Idle fixtures & mutation round-trip.
        let pl = host.load_power_lock();
        assert!((pl.power.battery.percentage - 78.0).abs() < 1e-6);
        assert!((pl.power.battery.capacity - 92.0).abs() < 1e-6);
        assert!(pl.charge_limit_supported);
        assert_eq!(pl.charge_limit_pct, 80);
        host.power_set_profile("performance")
            .expect("power profile");
        host.power_set_charge_limit(true, 85).expect("charge limit");
        host.power_set_stay_awake(true).expect("stay awake");
        let pl_after = host.load_power_lock();
        assert_eq!(pl_after.power.power_profiles.active_profile, "performance");
        assert_eq!(pl_after.charge_limit_pct, 85);
        assert!(pl_after.stay_awake);

        // 7. Autostart fixtures & mutation round-trip.
        let entries = host.list_autostart();
        assert_eq!(entries.len(), 3);
        assert!(entries.iter().any(|e| e.source == AutostartSource::System));
        assert!(
            entries
                .iter()
                .any(|e| e.source == AutostartSource::SystemOverridden)
        );
        assert!(entries.iter().any(|e| e.source == AutostartSource::User));
        let disabled_sys = host
            .set_autostart_enabled("polkit-agent", false)
            .expect("disable system entry");
        assert!(!disabled_sys.enabled);
        assert_eq!(disabled_sys.source, AutostartSource::SystemOverridden);
        let reenabled_sys = host
            .set_autostart_enabled("polkit-agent", true)
            .expect("reenable system entry");
        assert!(reenabled_sys.enabled);
        assert_eq!(reenabled_sys.source, AutostartSource::System);
        assert!(
            host.remove_autostart("polkit-agent").is_err(),
            "removing pure system autostart entry must fail"
        );
        let created = host
            .create_autostart(&NewAutostartSpec {
                name: "My Sync".to_owned(),
                exec: "my-sync --daemon".to_owned(),
                comment: "Sync daemon".to_owned(),
                icon: "folder-sync".to_owned(),
                terminal: false,
            })
            .expect("create autostart");
        assert_eq!(created.source, AutostartSource::User);
        host.remove_autostart(&created.id)
            .expect("remove user autostart");

        // 8. Launcher command history clear.
        host.clear_command_history().expect("clear history");
        assert_eq!(host.command_history_clears(), 1);
    }

    #[test]
    fn live_settings_host_isolated_round_trips_input_autostart_and_command_history() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        fs::create_dir_all(tmp.path().join("data/icons/TestCursor/cursors")).expect("cursor dir");
        fs::create_dir_all(tmp.path().join("system/autostart")).expect("sys autostart dir");
        fs::write(
            tmp.path().join("system/autostart/sys-demo.desktop"),
            "[Desktop Entry]\nType=Application\nName=System Demo\nExec=sys-demo\n",
        )
        .expect("write sys autostart");
        let hist_path = paths.command_history.clone().expect("hist path");
        let mut hist = CommandHistoryStore::default();
        hist.record("foot", false, 100);
        hist.save_to_path(&hist_path).expect("save hist");

        let host = LiveSettingsHost::with_service_paths(
            paths,
            Some(tmp.path().join("config/keybinds.toml")),
            tmp.path().join("missing.sock"),
            None,
        );

        let loaded_input = host.load_input_config();
        assert_eq!(loaded_input.available_cursor_themes, vec!["TestCursor"]);
        let mut cfg = loaded_input.config;
        cfg.keyboard.layout = "us,fr".to_owned();
        cfg.cursor.theme = Some("TestCursor".to_owned());
        host.save_input_config(&cfg).expect("save input.toml");
        assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr");

        let autostart = host.list_autostart();
        assert_eq!(autostart.len(), 1);
        assert_eq!(autostart[0].id, "sys-demo");
        let disabled = host
            .set_autostart_enabled("sys-demo", false)
            .expect("disable sys-demo");
        assert_eq!(disabled.source, AutostartSource::SystemOverridden);
        let created = host
            .create_autostart(&NewAutostartSpec {
                name: "Backup Agent".to_owned(),
                exec: "backup-agent".to_owned(),
                ..NewAutostartSpec::default()
            })
            .expect("create user autostart");
        assert_eq!(created.source, AutostartSource::User);
        host.remove_autostart(&created.id)
            .expect("remove user autostart");

        host.clear_command_history()
            .expect("clear_command_history falls back to file path when IPC offline");
        assert!(CommandHistoryStore::load_from_path(&hist_path).is_empty());
    }

    #[test]
    fn build_night_light_commands_separates_schedule_and_solar_and_clamps_transition() {
        let base = NightLightSettings {
            enabled: true,
            active: true,
            effective_kelvin: 3800,
            target_night_kelvin: 3800,
            mode: "manual".to_owned(),
            start_minute: 1320,
            end_minute: 420,
            latitude_deg: Some(48.1351),
            longitude_deg: Some(11.5820),
            transition_mins: 900,
            ..NightLightSettings::default()
        };

        // Manual mode: omits both schedule and solar args, clamps transition_mins to 720, no On.
        let manual = build_night_light_commands(&base);
        assert_eq!(manual.len(), 1);
        assert_eq!(
            manual[0],
            NightLightCommand::Set {
                temperature_k: Some(3800),
                mode: Some("manual".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: Some(720),
            }
        );

        // Schedule mode: populates start/end only (strips lat/lon even when populated), no On.
        let sched = build_night_light_commands(&NightLightSettings {
            mode: "schedule".to_owned(),
            transition_mins: 45,
            ..base.clone()
        });
        assert_eq!(sched.len(), 1);
        assert_eq!(
            sched[0],
            NightLightCommand::Set {
                temperature_k: Some(3800),
                mode: Some("schedule".to_owned()),
                start_minute: Some(1320),
                end_minute: Some(420),
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: Some(45),
            }
        );

        // Auto-solar & solar modes: populates lat/lon only (strips start/end), no On.
        for solar_mode in ["auto-solar", "solar"] {
            let solar = build_night_light_commands(&NightLightSettings {
                mode: solar_mode.to_owned(),
                transition_mins: 30,
                ..base.clone()
            });
            assert_eq!(solar.len(), 1);
            assert_eq!(
                solar[0],
                NightLightCommand::Set {
                    temperature_k: Some(3800),
                    mode: Some(solar_mode.to_owned()),
                    start_minute: None,
                    end_minute: None,
                    latitude_deg: Some(48.1351),
                    longitude_deg: Some(11.5820),
                    transition_mins: Some(30),
                }
            );
        }

        // Off mode: single Set { mode: Some("off") } with no redundant trailing Off.
        let off = build_night_light_commands(&NightLightSettings {
            enabled: false,
            mode: "off".to_owned(),
            transition_mins: 30,
            ..base.clone()
        });
        assert_eq!(off.len(), 1);
        assert_eq!(
            off[0],
            NightLightCommand::Set {
                temperature_k: Some(3800),
                mode: Some("off".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: Some(30),
            }
        );

        // Disabled while preserving a schedule mode: Set followed by a single Off.
        let disabled_sched = build_night_light_commands(&NightLightSettings {
            enabled: false,
            mode: "schedule".to_owned(),
            transition_mins: 30,
            ..base
        });
        assert_eq!(disabled_sched.len(), 2);
        assert_eq!(disabled_sched[1], NightLightCommand::Off);
    }

    #[test]
    fn order_display_layout_commands_orders_safely_and_rejects_invalid_layouts() {
        let make_out = |name: &str, enabled: bool, mirror_of: Option<&str>| OutputSummary {
            name: name.to_owned(),
            make: "Test".to_owned(),
            model: "Panel".to_owned(),
            serial: "SN-001".to_owned(),
            description: "Test Panel".to_owned(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            transform: 0,
            physical_width_mm: 527,
            physical_height_mm: 296,
            internal: false,
            enabled,
            focused: false,
            mirror_of: mirror_of.map(str::to_owned),
            available_modes: Vec::new(),
            active_workspace: 1,
            gamma_controlled: false,
            vrr: VrrMode::Off,
            vrr_capable: false,
            vrr_active: false,
            tearing: kylver_protocol::ipc::TearingPolicy::Off,
            async_flip_capable: false,
        };

        // Swapping the active output: DP-1 (enabled independent) must be sent before eDP-1 (disabled),
        // and per-output tearing policy must be forwarded in MonitorCommand::Set.
        let mut dp1 = make_out("DP-1", true, None);
        dp1.tearing = kylver_protocol::ipc::TearingPolicy::Fullscreen;
        let swapped = order_display_layout_commands(&[make_out("eDP-1", false, None), dp1])
            .expect("valid active swap");
        let names: Vec<&str> = swapped
            .iter()
            .filter_map(|cmd| match cmd {
                MonitorCommand::Set { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["DP-1", "eDP-1"]);
        assert!(matches!(
            &swapped[0],
            MonitorCommand::Set {
                tearing: Some(kylver_protocol::ipc::TearingPolicy::Fullscreen),
                ..
            }
        ));
        assert!(matches!(
            &swapped[1],
            MonitorCommand::Set {
                tearing: Some(kylver_protocol::ipc::TearingPolicy::Off),
                ..
            }
        ));

        // Swapping mirror roles + disabling third display:
        // independent -> mirrored -> disabled.
        let mirrored_swap = order_display_layout_commands(&[
            make_out("HDMI-A-1", false, None),
            make_out("eDP-1", true, Some("DP-1")),
            make_out("DP-1", true, None),
        ])
        .expect("valid mirror swap");
        let mirror_names: Vec<&str> = mirrored_swap
            .iter()
            .filter_map(|cmd| match cmd {
                MonitorCommand::Set { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(mirror_names, vec!["DP-1", "eDP-1", "HDMI-A-1"]);

        // Reject empty, all-disabled, and all-mirrored layouts up front.
        assert!(order_display_layout_commands(&[]).is_err());
        assert!(
            order_display_layout_commands(&[
                make_out("eDP-1", false, None),
                make_out("DP-1", false, None),
            ])
            .is_err()
        );
        assert!(
            order_display_layout_commands(&[
                make_out("eDP-1", true, Some("DP-1")),
                make_out("DP-1", true, Some("eDP-1")),
            ])
            .is_err()
        );
    }

    #[test]
    fn in_memory_set_stay_awake_and_integer_solar_toml_coordinates_stay_consistent() {
        let mem = InMemorySettingsHost::new();
        mem.set_stay_awake(true).expect("set_stay_awake");
        let power = mem.load_power_lock();
        assert!(power.stay_awake);
        assert!(power.idle_monitor.as_ref().is_some_and(|m| m.stay_awake));

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let nl_path = paths
            .shell_config
            .as_deref()
            .and_then(Path::parent)
            .expect("config dir")
            .join("night_light.toml");
        fs::create_dir_all(nl_path.parent().expect("parent")).expect("mkdir");
        fs::write(
            &nl_path,
            "enabled = true\nnight_temp_k = 4100\ntransition_mins = 999\n[mode]\nkind = \"auto-solar\"\nlatitude_deg = 52\nlongitude_deg = 13\n",
        )
        .expect("write night_light.toml");

        let live = LiveSettingsHost::with_service_paths(
            paths,
            Some(tmp.path().join("config/keybinds.toml")),
            tmp.path().join("missing.sock"),
            None,
        );
        let displays = live.load_displays();
        assert_eq!(displays.night_light.mode, "auto-solar");
        assert_eq!(displays.night_light.latitude_deg, Some(52.0));
        assert_eq!(displays.night_light.longitude_deg, Some(13.0));
        assert_eq!(displays.night_light.transition_mins, 720);
    }
}
