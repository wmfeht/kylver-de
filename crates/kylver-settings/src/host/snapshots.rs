// SPDX-License-Identifier: MIT

//! Settings page snapshots and catalog entries.

use kylver_luau::{DefaultValue, FocusPolicy, KeybindCategory, SettingFieldSchema, validate_chord};
use kylver_protocol::ipc::{
    CalibrationPatchEncoding, InputDeviceSummary, NightLightSnapshot, OutputSummary, WindowSummary,
};
use kylver_services::calibration::{ArgyllToolStatus, CcssEntry, SensorProbeResult};
use kylver_services::{
    AppInhibitor, BacklightStatus, BarLayoutConfig, DEFAULT_CHARGE_LIMIT_PERCENT, EditorTarget,
    IdleMonitorStatus, NetworkSnapshot, PowerSnapshot,
};
use kylver_tokens::hdr::{
    CaptureHdrConfig, HdrDefaultsConfig, HdrPreset, OutputHdrConfig, ResolvedWindowHdr,
    WindowHdrRule, builtin_hdr_presets,
};
use kylver_tokens::{InputConfig, SemanticTokens, ThemeCatalogInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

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

fn default_pin_available() -> bool {
    true
}

/// Summary of a single pinned launcher item from `pins.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItemSummary {
    /// Stable launcher item identifier (e.g. `"apps.foot"`).
    pub id: String,
    /// Human-readable label shown in Settings.
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<String>,
    /// Enclosing folder ID when this item belongs to a pinned folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Enclosing folder display name when this item belongs to a pinned folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    #[serde(default = "default_pin_available")]
    pub available: bool,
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

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutPluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub icon: Option<String>,
    pub focus_policy: FocusPolicy,
    pub is_bundled: bool,
    pub is_override: bool,
    pub entry_file: String,
    pub manifest_target: EditorTarget,
    pub script_target: EditorTarget,
    pub defaults: BTreeMap<String, DefaultValue>,
    pub settings_schema: Vec<SettingFieldSchema>,
}

impl LayoutPluginSummary {
    #[must_use]
    pub fn default_json(&self, key: &str) -> Option<serde_json::Value> {
        self.defaults.get(key).map(|value| match value {
            DefaultValue::Bool(b) => serde_json::Value::Bool(*b),
            DefaultValue::Int(i) => serde_json::Value::from(*i),
            DefaultValue::Float(f) => serde_json::Number::from_f64(*f)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            DefaultValue::String(s) => serde_json::Value::String(s.clone()),
        })
    }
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
    /// Whether fullscreen quiet mode is currently active.
    #[serde(default)]
    pub fullscreen_quiet_active: bool,
    /// Count of currently visible toast cards.
    #[serde(default)]
    pub active_count: usize,
    /// Count of retained Notification Center history records.
    #[serde(default)]
    pub history_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestNotificationOutcome {
    Queued {
        id: Option<u32>,
    },
    Suppressed {
        id: Option<u32>,
        reason: Option<kylver_services::SuppressionReason>,
    },
    SubmittedUnknownVisibility {
        id: Option<u32>,
    },
}

impl TestNotificationOutcome {
    #[must_use]
    pub fn status_message(&self) -> String {
        let id_suffix = |id: Option<u32>| match id {
            Some(v) if v > 0 => format!(" (ID {v})"),
            _ => String::new(),
        };
        match self {
            Self::Queued { id } => format!(
                "Test notification queued for toast display{}; on-screen visibility is not confirmed.",
                id_suffix(*id)
            ),
            Self::Suppressed { id, reason } => suppression_message(*reason, &id_suffix(*id)),
            Self::SubmittedUnknownVisibility { id } => format!(
                "Test notification request submitted{}; toast visibility is unknown.",
                id_suffix(*id)
            ),
        }
    }
}

fn suppression_message(
    reason: Option<kylver_services::SuppressionReason>,
    id_suffix: &str,
) -> String {
    use kylver_services::SuppressionReason;
    match reason {
        Some(SuppressionReason::DoNotDisturb) => format!(
            "Test notification silenced by Do Not Disturb{id_suffix}; saved to history, no toast shown."
        ),
        Some(SuppressionReason::FullscreenQuiet) => format!(
            "Test notification silenced by fullscreen quiet mode{id_suffix}; saved to history, no toast shown."
        ),
        Some(SuppressionReason::AppMuted) => format!(
            "Test notification muted because Kylver is in muted apps{id_suffix}; no toast shown."
        ),
        Some(SuppressionReason::RuleMuted) => {
            format!("Test notification muted by a notification rule{id_suffix}; no toast shown.")
        }
        Some(SuppressionReason::RuleIgnored) => {
            format!("Test notification ignored by a notification rule{id_suffix}; no toast shown.")
        }
        None => format!("Test notification suppressed{id_suffix}; no toast shown."),
    }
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
    /// Default alias chords from `workflows/keybinds/keybinds.luau`.
    pub default_aliases: Vec<String>,
    /// Currently active chord (override if present, else default).
    pub current_chord: String,
    /// Currently active alias chords (empty when an explicit override replaces built-in chords).
    pub active_aliases: Vec<String>,
    /// `true` when an explicit override changes the effective chord set from defaults.
    pub overridden: bool,
    /// Other action IDs sharing any active chord (primary or alias).
    pub conflict_with: Vec<String>,
}

fn chords_match(left: &str, right: &str) -> bool {
    match (validate_chord(left), validate_chord(right)) {
        (Ok(left_chord), Ok(right_chord)) => left_chord == right_chord,
        _ => left.trim().eq_ignore_ascii_case(right.trim()),
    }
}

impl KeybindEntry {
    fn replaces_default_aliases(&self) -> bool {
        self.overridden && self.active_aliases.is_empty()
    }

    #[must_use]
    pub fn disabled_aliases(&self) -> Vec<&str> {
        if !self.replaces_default_aliases() {
            return Vec::new();
        }
        self.default_aliases
            .iter()
            .map(String::as_str)
            .filter(|alias| !chords_match(alias, &self.current_chord))
            .collect()
    }

    #[must_use]
    pub fn disabled_default_chord(&self) -> Option<&str> {
        if !self.replaces_default_aliases() || self.default_aliases.is_empty() {
            return None;
        }
        (!chords_match(&self.default_chord, &self.current_chord))
            .then_some(self.default_chord.as_str())
    }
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
    /// Path to `hdr.toml`.
    pub hdr_config_path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResetGroup {
    ThemeOverrides,
    Shell,
    Keybinds,
    Layouts,
}

impl ResetGroup {
    pub const ALL: [Self; 4] = [
        Self::ThemeOverrides,
        Self::Shell,
        Self::Keybinds,
        Self::Layouts,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ThemeOverrides => "theme",
            Self::Shell => "shell",
            Self::Keybinds => "keybinds",
            Self::Layouts => "layouts",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ThemeOverrides => "Theme overrides",
            Self::Shell => "Shell & Bar (shell.toml)",
            Self::Keybinds => "Keybinds (keybinds.toml)",
            Self::Layouts => "Layouts (layouts.toml)",
        }
    }

    #[must_use]
    pub const fn summary_label(self) -> &'static str {
        match self {
            Self::ThemeOverrides => "theme overrides",
            Self::Shell => "shell.toml",
            Self::Keybinds => "keybinds.toml",
            Self::Layouts => "layouts.toml",
        }
    }

    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::ThemeOverrides => "theme.toml",
            Self::Shell => "shell.toml",
            Self::Keybinds => "keybinds.toml",
            Self::Layouts => "layouts.toml",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::ThemeOverrides => {
                "Clear sparse visual overrides in theme.toml while keeping the active preset."
            }
            Self::Shell => "Restore bar, launcher, notifications, idle, lock, and editor defaults.",
            Self::Keybinds => {
                "Restore default keybind chords, resize step, and lock-screen Volume & mute, Playback, and Brightness key permissions (all allowed)."
            }
            Self::Layouts => "Clear saved per-workspace and per-output layout assignments.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetSelection {
    pub theme_overrides: bool,
    pub shell: bool,
    pub keybinds: bool,
    pub layouts: bool,
}

impl Default for ResetSelection {
    fn default() -> Self {
        Self {
            theme_overrides: true,
            shell: true,
            keybinds: true,
            layouts: false,
        }
    }
}

impl ResetSelection {
    #[must_use]
    pub const fn is_selected(self, group: ResetGroup) -> bool {
        match group {
            ResetGroup::ThemeOverrides => self.theme_overrides,
            ResetGroup::Shell => self.shell,
            ResetGroup::Keybinds => self.keybinds,
            ResetGroup::Layouts => self.layouts,
        }
    }

    pub fn set(&mut self, group: ResetGroup, selected: bool) {
        match group {
            ResetGroup::ThemeOverrides => self.theme_overrides = selected,
            ResetGroup::Shell => self.shell = selected,
            ResetGroup::Keybinds => self.keybinds = selected,
            ResetGroup::Layouts => self.layouts = selected,
        }
    }

    pub fn toggle(&mut self, group: ResetGroup) {
        let next = !self.is_selected(group);
        self.set(group, next);
    }

    #[must_use]
    pub const fn any_selected(self) -> bool {
        self.theme_overrides || self.shell || self.keybinds || self.layouts
    }

    #[must_use]
    pub fn summary_labels(self) -> Vec<&'static str> {
        ResetGroup::ALL
            .into_iter()
            .filter(|&group| self.is_selected(group))
            .map(ResetGroup::summary_label)
            .collect()
    }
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalibrationProfileMetaSnapshot {
    pub primaries_xy: Option<[[f32; 2]; 4]>,
    pub white_point_xy: Option<[f32; 2]>,
    pub peak_nits: Option<f32>,
    pub min_nits: Option<f32>,
    pub avg_de2000: Option<f32>,
    pub max_de2000: Option<f32>,
    pub ccss: Option<String>,
    pub argyll_version: Option<String>,
    pub patch_count: Option<u32>,
    pub timestamp: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationLutSummarySnapshot {
    pub profile: String,
    pub path: String,
    pub generation: u64,
    pub lut_3d_size: usize,
    pub shaper_1d_size: usize,
    pub shaper_mode: String,
    pub tetrahedral: bool,
    pub output_is_encoded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<CalibrationProfileMetaSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationPatchSummarySnapshot {
    pub session_id: u64,
    pub revision: u64,
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub apply_calibration_lut: bool,
    pub remaining_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputCalibrationStatusSnapshot {
    pub output: String,
    #[serde(default)]
    pub hdr_enabled: bool,
    #[serde(default)]
    pub calibration_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_lut: Option<CalibrationLutSummarySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_patch: Option<CalibrationPatchSummarySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationPatchSetRequest {
    pub output: String,
    pub session_id: u64,
    pub encoding: CalibrationPatchEncoding,
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub window_area_fraction: f32,
    pub apply_calibration_lut: bool,
    pub ttl_secs: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationPreflightReport {
    pub tools: ArgyllToolStatus,
    pub sensor: SensorProbeResult,
    #[serde(default)]
    pub ccss_entries: Vec<CcssEntry>,
    #[serde(default)]
    pub hdr_enabled: bool,
}

/// Complete HDR defaults, per-output calibration, capture policy, saved rules, open windows,
/// and built-in presets surfaced on the Displays & Color page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HdrSettingsSnapshot {
    /// Whether nested development simulated HDR preview mode is active.
    #[serde(default)]
    pub simulate_nested: bool,
    /// Global `[defaults]` SDR -> HDR and native HDR content mapping defaults.
    #[serde(default)]
    pub defaults: HdrDefaultsConfig,
    /// Global `[capture]` screenshot and recording/streaming HDR policy.
    #[serde(default)]
    pub capture: CaptureHdrConfig,
    /// Per-connector HDR calibration and default overrides keyed by Wayland connector name.
    #[serde(default)]
    pub outputs: BTreeMap<String, OutputHdrConfig>,
    /// Persisted `[[window_rules]]` entries in `hdr.toml` order.
    #[serde(default)]
    pub window_rules: Vec<WindowHdrRule>,
    /// Live top-level windows reported by compositor status (for accordion & add-profile picker).
    #[serde(default)]
    pub open_windows: Vec<WindowSummary>,
    /// Cached resolved HDR profiles for windows with active session overrides or open drawers.
    #[serde(default)]
    pub window_profiles: BTreeMap<u64, ResolvedWindowHdr>,
    /// Built-in HDR preset definitions displayed as quick-select pills.
    #[serde(default = "builtin_hdr_presets")]
    pub presets: Vec<HdrPreset>,
    /// Whether the live compositor answered `HdrCommand::Status`.
    #[serde(default)]
    pub loaded: bool,
    #[serde(default)]
    pub calibration_status: BTreeMap<String, OutputCalibrationStatusSnapshot>,
    #[serde(skip)]
    pub calibration_wizard: crate::pages::displays::hdr_calibration::CalibrationWizardState,
}

impl Default for HdrSettingsSnapshot {
    fn default() -> Self {
        Self {
            simulate_nested: false,
            defaults: HdrDefaultsConfig::default(),
            capture: CaptureHdrConfig::default(),
            outputs: BTreeMap::new(),
            window_rules: Vec::new(),
            open_windows: Vec::new(),
            window_profiles: BTreeMap::new(),
            presets: builtin_hdr_presets(),
            loaded: false,
            calibration_status: BTreeMap::new(),
            calibration_wizard: Default::default(),
        }
    }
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

/// Default 5-zone bar layout mirroring Kylver's bundled bar extensions.
#[must_use]
pub fn default_bar_layout() -> BarLayoutConfig {
    BarLayoutConfig::default_bundled()
}
