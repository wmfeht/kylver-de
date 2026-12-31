// SPDX-License-Identifier: MIT

use kylver_luau::{DefaultValue, FocusPolicy, KeybindCategory, SettingFieldSchema, validate_chord};
use kylver_protocol::ipc::{
    CalibrationPatchEncoding, GpuSummary, InputDeviceSummary, NightLightSnapshot, OutputSummary,
    WindowSummary,
};
use kylver_services::calibration::{ArgyllToolStatus, CcssEntry, SensorProbeResult};
use kylver_services::{
    AppInhibitor, BacklightStatus, BarLayoutConfig, DEFAULT_CHARGE_LIMIT_PERCENT, EditorTarget,
    IdleMonitorStatus, NetworkSnapshot, PowerSnapshot, ThemeOwnership,
};
use kylver_tokens::hdr::{
    CaptureHdrConfig, HdrDefaultsConfig, HdrPreset, OutputHdrConfig, ResolvedWindowHdr,
    WindowHdrRule, builtin_hdr_presets,
};
use kylver_tokens::{GpuConfig, InputConfig, SemanticTokens, ThemeCatalogInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const BASE_FONT_SIZE_STOPS: &[f32] = &[9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 20.0];

#[derive(Clone, Debug, PartialEq)]
pub struct ThemeCatalogEntry {
    pub slug: String,
    pub name: String,
    pub is_light: bool,
    pub is_custom: bool,
    pub ownership: ThemeOwnership,
    pub origin_stock: Option<String>,
    pub cloned_from: Option<String>,
    pub stock_available: bool,
    pub path: Option<PathBuf>,
    pub tokens: SemanticTokens,
}

impl From<ThemeCatalogInfo> for ThemeCatalogEntry {
    fn from(info: ThemeCatalogInfo) -> Self {
        let name = if info.tokens.name.trim().is_empty()
            || kylver_tokens::normalize_theme_slug(&info.tokens.name) == info.slug
        {
            format_theme_display_name(&info.slug)
        } else {
            info.tokens.name.trim().to_owned()
        };
        let is_light = info.tokens.is_light;
        let is_bundled = kylver_tokens::BUNDLED_PRESET_NAMES.contains(&info.slug.as_str());
        let ownership = match (is_bundled, info.is_custom) {
            (true, false) => ThemeOwnership::Stock,
            (true, true) => ThemeOwnership::Modified,
            (false, _) => ThemeOwnership::Custom,
        };
        let origin_stock = info.tokens.origin_stock.clone();
        let cloned_from = info.tokens.cloned_from.clone();
        Self {
            slug: info.slug,
            name,
            is_light,
            is_custom: info.is_custom,
            ownership,
            origin_stock,
            cloned_from,
            stock_available: is_bundled,
            path: info.path,
            tokens: info.tokens,
        }
    }
}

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedItemSummary {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    #[serde(default = "default_pin_available")]
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecorationPackSummary {
    pub id: String,
    pub name: String,
    pub is_custom: bool,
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
    pub enabled: bool,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationsRuntimeStatus {
    #[serde(default)]
    pub dbus_owned: bool,
    #[serde(default)]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub dnd: bool,
    #[serde(default)]
    pub fullscreen_quiet_active: bool,
    #[serde(default)]
    pub active_count: usize,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindEntry {
    pub id: String,
    pub category: KeybindCategory,
    pub label: String,
    pub description: String,
    pub default_chord: String,
    pub default_aliases: Vec<String>,
    pub current_chord: String,
    pub active_aliases: Vec<String>,
    pub overridden: bool,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LuauConfigEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub is_user_override: bool,
    pub target: EditorTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsDiagnostics {
    pub compositor_connected: bool,
    pub socket_path: String,
    pub active_layout: String,
    pub available_layouts: Vec<String>,
    pub active_decoration: String,
    pub bar_hidden: bool,
    pub stay_awake: bool,
    pub portal_is_light: bool,
    pub portal_accent_hex: String,
    pub detected_editor: String,
    pub detected_terminal: String,
    pub notifications_status: NotificationsRuntimeStatus,
    pub shell_ownership_mode: Option<String>,
    pub shell_disable_reason: Option<String>,
    pub config_dir: PathBuf,
    pub theme_path: PathBuf,
    pub themes_dir: PathBuf,
    pub shell_config_path: PathBuf,
    pub keybinds_path: PathBuf,
    pub layouts_config_path: PathBuf,
    pub pins_path: PathBuf,
    pub workflows_dir: PathBuf,
    pub layouts_dir: PathBuf,
    pub decorations_dir: PathBuf,
    pub extensions_dir: PathBuf,
    pub sync_config_path: PathBuf,
    pub sync_dir: PathBuf,
    pub hdr_config_path: PathBuf,
}

#[must_use]
pub fn shell_disabled_message_for(reason: Option<&str>) -> &'static str {
    match reason {
        Some("cli_flag") => {
            "Kylver Shell is disabled for this session (--no-shell). Restart without --no-shell to use built-in shell controls."
        }
        Some("env_var") => {
            "Kylver Shell is disabled for this session (KYLVER_NO_SHELL). Unset KYLVER_NO_SHELL and restart to use built-in shell controls."
        }
        _ => {
            "Kylver Shell is disabled in configuration. Re-enable [shell] enabled = true to use built-in shell controls."
        }
    }
}

impl SettingsDiagnostics {
    #[must_use]
    pub fn is_shell_disabled(&self) -> bool {
        self.shell_ownership_mode.as_deref() == Some("disabled")
    }

    #[must_use]
    pub fn shell_disabled_message(&self) -> Option<&'static str> {
        self.is_shell_disabled()
            .then(|| shell_disabled_message_for(self.shell_disable_reason.as_deref()))
    }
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InputConfigSnapshot {
    pub config: InputConfig,
    #[serde(default)]
    pub available_cursor_themes: Vec<String>,
    #[serde(default)]
    pub active_layout_index: u32,
    #[serde(default)]
    pub connected_devices: Vec<InputDeviceSummary>,
    #[serde(default)]
    pub active_input_method: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NightLightSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub active: bool,
    #[serde(default = "default_night_light_mode")]
    pub mode: String,
    #[serde(default = "default_night_light_day_k")]
    pub effective_kelvin: u32,
    #[serde(default = "default_night_light_target_k")]
    pub target_night_kelvin: u32,
    #[serde(default = "default_night_light_start_min")]
    pub start_minute: u16,
    #[serde(default = "default_night_light_end_min")]
    pub end_minute: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude_deg: Option<f64>,
    #[serde(default = "default_night_light_transition_mins")]
    pub transition_mins: u16,
    #[serde(default)]
    pub hardware_ctm_active: bool,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplaysSnapshot {
    #[serde(default)]
    pub outputs: Vec<OutputSummary>,
    #[serde(default)]
    pub night_light: NightLightSettings,
    #[serde(default)]
    pub backlight: BacklightStatus,
    #[serde(default)]
    pub ddc_brightness: BTreeMap<String, u32>,
    #[serde(default)]
    pub gpus: Vec<GpuSummary>,
    #[serde(default)]
    pub gpu_config: GpuConfig,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default)]
    pub vcgt_present: bool,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HdrSettingsSnapshot {
    #[serde(default)]
    pub simulate_nested: bool,
    #[serde(default)]
    pub defaults: HdrDefaultsConfig,
    #[serde(default)]
    pub capture: CaptureHdrConfig,
    #[serde(default)]
    pub outputs: BTreeMap<String, OutputHdrConfig>,
    #[serde(default)]
    pub window_rules: Vec<WindowHdrRule>,
    #[serde(default)]
    pub open_windows: Vec<WindowSummary>,
    #[serde(default)]
    pub window_profiles: BTreeMap<u64, ResolvedWindowHdr>,
    #[serde(default = "builtin_hdr_presets")]
    pub presets: Vec<HdrPreset>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedNetworkProfile {
    pub uuid: String,
    pub name: String,
    pub kind: String,
    pub autoconnect: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkSettingsSnapshot {
    #[serde(default)]
    pub snapshot: NetworkSnapshot,
    #[serde(default)]
    pub saved_profiles: Vec<SavedNetworkProfile>,
    #[serde(default)]
    pub dns_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerLockSnapshot {
    #[serde(default)]
    pub power: PowerSnapshot,
    #[serde(default)]
    pub charge_limit_supported: bool,
    #[serde(default)]
    pub charge_limit_enabled: bool,
    #[serde(default = "default_charge_limit_pct")]
    pub charge_limit_pct: u8,
    #[serde(default)]
    pub stay_awake: bool,
    #[serde(default)]
    pub active_inhibitors: Vec<AppInhibitor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_monitor: Option<IdleMonitorStatus>,
}

#[must_use]
pub fn default_bar_layout() -> BarLayoutConfig {
    BarLayoutConfig::default_bundled()
}
