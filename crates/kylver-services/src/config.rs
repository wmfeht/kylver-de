// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub use kylver_core::{
    DEFAULT_WORKSPACE_COUNT, LidCloseAction, LidCloseOutcome, MAX_WORKSPACE_COUNT,
    MIN_WORKSPACE_COUNT, PowerButtonAction, WorkspaceSwitchingMode, clamp_workspace_count,
    evaluate_lid_close_policy,
};
use kylver_tokens::{ThemeSnapshot, ThemeTone, XdgEnv, kylver_data_file_candidates};
use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::notifications::NotificationsConfig;

mod appearance;
mod atomic;
mod bar;
mod capture;
mod clipboard;
mod extensions;
mod osd;
mod patch;
mod power;
mod power_confirm;

pub use appearance::AppearanceConfig;
pub(crate) use atomic::write_file_atomic;
pub use atomic::{format_toml_pretty, parse_toml, write_file_atomic_private};
pub use bar::{
    BarBackgroundMode, BarConfig, BarDisplayMode, BarEdge, BarLayoutConfig, BarPosition, BarZone,
    DEFAULT_FLOATING_MARGIN_X, DEFAULT_FLOATING_MARGIN_Y, MAX_BAR_HEIGHT_SCALE,
    MAX_FLOATING_MARGIN, MIN_BAR_HEIGHT_SCALE, is_bar_widget_mounted,
};
pub use capture::{CaptureConfig, DEFAULT_ANNOTATE_COMMAND};
pub use clipboard::{
    ClipboardModalConfig, DEFAULT_CLIPBOARD_DECODE_MAX_PX, DEFAULT_CLIPBOARD_MAX_VISIBLE,
    DEFAULT_EMOJI_COLUMNS, DEFAULT_EMOJI_MAX_RECENTS, EmojiPickerConfig,
    MAX_CLIPBOARD_DECODE_MAX_PX, MAX_CLIPBOARD_MAX_VISIBLE, MAX_EMOJI_COLUMNS,
    MAX_EMOJI_MAX_RECENTS, MIN_CLIPBOARD_DECODE_MAX_PX, MIN_CLIPBOARD_MAX_VISIBLE,
    MIN_EMOJI_COLUMNS, MIN_EMOJI_MAX_RECENTS,
};
pub use extensions::ExtensionsConfig;
pub use osd::{
    DEFAULT_OSD_BOTTOM_MARGIN, DEFAULT_OSD_TIMEOUT_MS, MAX_OSD_BOTTOM_MARGIN, MAX_OSD_TIMEOUT_MS,
    MIN_OSD_BOTTOM_MARGIN, MIN_OSD_TIMEOUT_MS, OsdConfig,
};
pub use power::{
    DEFAULT_DPMS_SECS, DEFAULT_IDLE_DIM_PERCENT, DEFAULT_POWER_CHARGE_LIMIT_PCT,
    DEFAULT_SUSPEND_SECS, IdleConfig, LockConfig, LockScreenConfig, MAX_IDLE_DIM_PERCENT,
    MAX_IDLE_TIMEOUT_SECS, MAX_POWER_CHARGE_LIMIT_PCT, MIN_IDLE_DIM_PERCENT,
    MIN_POWER_CHARGE_LIMIT_PCT, PowerPolicyConfig, PowerTriggerAction,
};
pub use power_confirm::{
    POWER_CONFIRM_EXTENSION_IDS, POWER_CONFIRM_SETTING_KEY, PowerConfirmPolicy,
    power_confirm_extension_overrides,
};

pub const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";

pub const DEFAULT_MAX_RECENT: usize = 8;
pub const MAX_RECENT_LIMIT: usize = 50;
pub const DEFAULT_LAUNCHER_TOP_INSET_PX: f32 = 36.0;
pub const MAX_LAUNCHER_TOP_INSET_PX: f32 = 240.0;
pub const DEFAULT_LAUNCHER_BACKDROP_DIM: u8 = 36;
pub const MAX_LAUNCHER_BACKDROP_DIM: u8 = 100;
pub const DEFAULT_SCROLLBAR_HOVER_WIDTH: u32 = 8;
pub const MIN_SCROLLBAR_HOVER_WIDTH: u32 = 6;
pub const MAX_SCROLLBAR_HOVER_WIDTH: u32 = 24;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal: Option<String>,
}

impl GeneralConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.editor = normalize_optional_command(self.editor);
        self.terminal = normalize_optional_command(self.terminal);
        self
    }
}

fn normalize_optional_command(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
}

fn normalize_ids(list: &mut Vec<String>, seen: &mut HashSet<String>) {
    let mut cleaned = Vec::with_capacity(list.len());
    for raw in list.drain(..) {
        let id = raw.trim().to_owned();
        if !id.is_empty() && seen.insert(id.clone()) {
            cleaned.push(id);
        }
    }
    *list = cleaned;
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub max_recent: usize,
    pub show_open_windows: bool,
    pub top_inset_auto: bool,
    pub top_inset_px: f32,
    pub backdrop_dim: u8,
    #[serde(default = "default_true")]
    pub transparency: bool,
    pub enable_calculator: bool,
    pub enable_command_runner: bool,
    pub confirm_power_actions: bool,
    #[serde(default)]
    pub hidden_apps: Vec<String>,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            max_recent: DEFAULT_MAX_RECENT,
            show_open_windows: true,
            top_inset_auto: true,
            top_inset_px: DEFAULT_LAUNCHER_TOP_INSET_PX,
            backdrop_dim: DEFAULT_LAUNCHER_BACKDROP_DIM,
            transparency: true,
            enable_calculator: true,
            enable_command_runner: true,
            confirm_power_actions: true,
            hidden_apps: Vec::new(),
        }
    }
}

impl LauncherConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.max_recent = self.max_recent.min(MAX_RECENT_LIMIT);
        self.top_inset_px = clamp_finite(
            self.top_inset_px,
            DEFAULT_LAUNCHER_TOP_INSET_PX,
            0.0,
            MAX_LAUNCHER_TOP_INSET_PX,
        );
        self.backdrop_dim = self.backdrop_dim.min(MAX_LAUNCHER_BACKDROP_DIM);
        normalize_ids(&mut self.hidden_apps, &mut HashSet::new());
        self
    }

    #[must_use]
    pub fn is_app_hidden(&self, desktop_id: &str) -> bool {
        let target = desktop_id.trim();
        !target.is_empty() && self.hidden_apps.iter().any(|entry| entry.trim() == target)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollbarsConfig {
    pub expand_on_hover: bool,
    pub hover_width: u32,
}

impl Default for ScrollbarsConfig {
    fn default() -> Self {
        Self {
            expand_on_hover: true,
            hover_width: DEFAULT_SCROLLBAR_HOVER_WIDTH,
        }
    }
}

impl ScrollbarsConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.hover_width = self
            .hover_width
            .clamp(MIN_SCROLLBAR_HOVER_WIDTH, MAX_SCROLLBAR_HOVER_WIDTH);
        self
    }
}

pub use kylver_tokens::SystemBellMode;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPreferencesConfig {
    pub system_bell_mode: SystemBellMode,
}

impl AudioPreferencesConfig {
    #[must_use]
    pub const fn normalized(self) -> Self {
        self
    }
}

fn clamp_finite(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayeredShellConfigError {
    pub path: PathBuf,
    pub message: String,
    pub unparseable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayeredShellConfig {
    pub config: ShellConfig,
    pub errors: Vec<LayeredShellConfigError>,
}

const fn default_workspace_count() -> u32 {
    DEFAULT_WORKSPACE_COUNT
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    #[serde(default = "default_workspace_count")]
    pub workspace_count: u32,
    #[serde(default)]
    pub workspace_switching: WorkspaceSwitchingMode,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub theme_variants: BTreeMap<String, ThemeTone>,
    pub general: GeneralConfig,
    pub appearance: AppearanceConfig,
    pub clipboard: ClipboardModalConfig,
    pub emoji: EmojiPickerConfig,
    pub bar: BarConfig,
    pub launcher: LauncherConfig,
    pub scrollbars: ScrollbarsConfig,
    pub notifications: NotificationsConfig,
    pub osd: OsdConfig,
    pub idle: IdleConfig,
    pub power: PowerPolicyConfig,
    pub lock: LockConfig,
    pub audio: AudioPreferencesConfig,
    pub capture: CaptureConfig,
    pub extensions: ExtensionsConfig,
    pub updates: kylver_tokens::UpdatesConfig,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            workspace_switching: WorkspaceSwitchingMode::default(),
            theme_variants: BTreeMap::new(),
            general: GeneralConfig::default(),
            appearance: AppearanceConfig::default(),
            clipboard: ClipboardModalConfig::default(),
            emoji: EmojiPickerConfig::default(),
            bar: BarConfig::default(),
            launcher: LauncherConfig::default(),
            scrollbars: ScrollbarsConfig::default(),
            notifications: NotificationsConfig::default(),
            osd: OsdConfig::default(),
            idle: IdleConfig::default(),
            power: PowerPolicyConfig::default(),
            lock: LockConfig::default(),
            audio: AudioPreferencesConfig::default(),
            capture: CaptureConfig::default(),
            extensions: ExtensionsConfig::default(),
            updates: kylver_tokens::UpdatesConfig::default(),
        }
    }
}

impl ShellConfig {
    #[must_use]
    pub fn theme_variant(&self, slug: &str) -> ThemeTone {
        self.theme_variants.get(slug).copied().unwrap_or_default()
    }

    pub fn save_theme_variant(
        path: &Path,
        slug: &str,
        tone: ThemeTone,
    ) -> Result<(), ServiceError> {
        let tone_str = tone.as_str();
        patch::update_shell_toml_atomic(path, |doc, existing| {
            if let Some(raw) = existing {
                let _ = patch::parse_canonical_shell_config(raw)?;
            }
            let variants = doc
                .entry("theme_variants")
                .or_insert(toml_edit::table())
                .as_table_like_mut()
                .ok_or_else(|| ServiceError::Config("theme_variants must be a table".to_owned()))?;
            if variants.get(slug).and_then(|item| item.as_str()) == Some(tone_str) {
                return Ok(false);
            }
            variants.insert(slug, toml_edit::value(tone_str));
            Ok(true)
        })
    }

    #[must_use]
    pub fn shell_theme(&self, mut base: ThemeSnapshot) -> ThemeSnapshot {
        let tone = self.theme_variant(&base.active_preset);
        if tone != ThemeTone::Default {
            base.tokens = base.tokens.with_tone(tone);
        }
        base
    }

    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_shell_config_path()
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        let parsed: Self = toml::from_str(raw)?;
        Ok(parsed.normalized())
    }

    pub fn to_toml_string_pretty(&self) -> Result<String, ServiceError> {
        let mut text = toml::to_string_pretty(self)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    pub fn inspect_user_file(path: &Path) -> Result<Option<Self>, ServiceError> {
        let Some(table) = read_shell_layer_if_exists(path)? else {
            return Ok(None);
        };
        let parsed: Self = toml::Value::Table(table).try_into()?;
        Ok(Some(parsed.normalized()))
    }

    pub fn load_layered_with_errors(
        layer_paths: &[PathBuf],
    ) -> Result<LayeredShellConfig, ServiceError> {
        let mut merged = toml::Table::new();
        let mut errors = Vec::new();
        for path in layer_paths {
            let table = match read_shell_layer_if_exists(path) {
                Ok(Some(table)) => table,
                Ok(None) => continue,
                Err(err) => {
                    let message = err.to_string();
                    tracing::warn!(
                        path = %path.display(),
                        error = %message,
                        "ignoring malformed or unreadable shell.toml layer"
                    );
                    errors.push(LayeredShellConfigError {
                        path: path.clone(),
                        message,
                        unparseable: true,
                    });
                    continue;
                }
            };
            let mut candidate = merged.clone();
            merge_toml_tables(&mut candidate, table.clone());
            match toml::Value::Table(candidate.clone()).try_into::<Self>() {
                Ok(_) => merged = candidate,
                Err(err) => {
                    let message = err.to_string();
                    tracing::warn!(
                        path = %path.display(),
                        error = %message,
                        "shell.toml layer contains invalid fields; keeping valid overrides"
                    );
                    errors.push(LayeredShellConfigError {
                        path: path.clone(),
                        message,
                        unparseable: false,
                    });
                    let mut prefix = Vec::new();
                    merge_valid_shell_fields(&mut merged, &mut prefix, table);
                }
            }
        }
        let parsed: Self = toml::Value::Table(merged).try_into()?;
        Ok(LayeredShellConfig {
            config: parsed.normalized(),
            errors,
        })
    }

    pub fn load_layered(layer_paths: &[PathBuf]) -> Result<Self, ServiceError> {
        Ok(Self::load_layered_with_errors(layer_paths)?.config)
    }

    #[must_use]
    pub fn load_default() -> Self {
        let env = XdgEnv::from_env();
        let layers = shell_config_layers_for_env(&env);
        match Self::load_layered(&layers) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to parse layered kylver shell.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        patch::save_shell_atomic(self, path)
    }

    pub fn save_diff_atomic(path: &Path, base: &Self, next: &Self) -> Result<(), ServiceError> {
        patch::save_shell_diff_atomic(path, base, next)
    }

    pub fn save_diff_atomic_layered(
        path: &Path,
        base: &Self,
        next: &Self,
        system_base: Option<&Self>,
    ) -> Result<(), ServiceError> {
        patch::save_shell_diff_atomic_layered(path, base, next, system_base)
    }

    pub fn update_muted_apps_atomic(
        path: &Path,
        key: &str,
        muted: bool,
        fallback_base: &[String],
    ) -> Result<(), ServiceError> {
        patch::update_muted_apps_atomic(path, key, muted, fallback_base)
    }

    pub fn update_hidden_apps_atomic(
        path: &Path,
        desktop_id: &str,
        hidden: bool,
        fallback_base: &[String],
    ) -> Result<(), ServiceError> {
        patch::update_hidden_apps_atomic(path, desktop_id, hidden, fallback_base)
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            workspace_count: clamp_workspace_count(self.workspace_count),
            workspace_switching: self.workspace_switching,
            theme_variants: self.theme_variants,
            general: self.general.normalized(),
            appearance: self.appearance.normalized(),
            clipboard: self.clipboard.normalized(),
            emoji: self.emoji.normalized(),
            bar: self.bar.normalized(),
            launcher: self.launcher.normalized(),
            scrollbars: self.scrollbars.normalized(),
            notifications: self.notifications.clamped(),
            osd: self.osd.normalized(),
            idle: self.idle.normalized(),
            power: self.power.normalized(),
            lock: self.lock.normalized(),
            audio: self.audio.normalized(),
            capture: self.capture.normalized(),
            extensions: self.extensions.normalized(),
            updates: self.updates,
        }
    }
}

pub fn merge_toml_tables(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match value {
            toml::Value::Table(overlay_sub) => match base.get_mut(&key) {
                Some(toml::Value::Table(base_sub)) => {
                    merge_toml_tables(base_sub, overlay_sub);
                }
                _ => {
                    base.insert(key, toml::Value::Table(overlay_sub));
                }
            },
            other => {
                base.insert(key, other);
            }
        }
    }
}

fn read_shell_layer_if_exists(path: &Path) -> Result<Option<toml::Table>, ServiceError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let mut table = toml::from_str::<toml::Table>(&raw)?;
    canonicalize_shell_toml_aliases(&mut table);
    Ok(Some(table))
}

fn table_at_path_mut<'a>(mut table: &'a mut toml::Table, path: &[String]) -> &'a mut toml::Table {
    for segment in path {
        if !table.get(segment).is_some_and(toml::Value::is_table) {
            table.insert(segment.clone(), toml::Value::Table(toml::Table::new()));
        }
        table = table
            .get_mut(segment)
            .and_then(toml::Value::as_table_mut)
            .expect("inserted table at segment");
    }
    table
}

fn try_insert_valid_value(root: &mut toml::Table, path: &[String], key: &str, value: &toml::Value) {
    let mut candidate = root.clone();
    let target = table_at_path_mut(&mut candidate, path);
    target.insert(key.to_owned(), value.clone());
    if toml::Value::Table(candidate.clone())
        .try_into::<ShellConfig>()
        .is_ok()
    {
        *root = candidate;
    }
}

fn merge_valid_shell_fields(root: &mut toml::Table, path: &mut Vec<String>, overlay: toml::Table) {
    for (key, value) in overlay {
        match value {
            toml::Value::Table(sub) => {
                let mut candidate = root.clone();
                let target = table_at_path_mut(&mut candidate, path);
                match target.get_mut(&key) {
                    Some(toml::Value::Table(existing)) => merge_toml_tables(existing, sub.clone()),
                    _ => {
                        target.insert(key.clone(), toml::Value::Table(sub.clone()));
                    }
                }
                if toml::Value::Table(candidate.clone())
                    .try_into::<ShellConfig>()
                    .is_ok()
                {
                    *root = candidate;
                } else {
                    path.push(key);
                    merge_valid_shell_fields(root, path, sub);
                    path.pop();
                }
            }
            other => try_insert_valid_value(root, path, &key, &other),
        }
    }
}

fn canonicalize_shell_toml_aliases(table: &mut toml::Table) {
    if let Some(toml::Value::Table(idle)) = table.get_mut("idle") {
        rename_alias_key(idle, "dim_secs", "screensaver_secs");
        rename_alias_key(idle, "dpms_off_secs", "dpms_secs");
    }
    if let Some(toml::Value::Table(lock)) = table.get_mut("lock") {
        rename_alias_key(lock, "show_media", "show_media_widget");
        rename_alias_key(lock, "lock_before_suspend", "lock_on_sleep");
    }
    if let Some(toml::Value::Table(bar)) = table.get_mut("bar")
        && let Some(toml::Value::Table(layout)) = bar.get_mut("layout")
    {
        rename_alias_key(layout, "center-begin", "center_begin");
        rename_alias_key(layout, "center-end", "center_end");
    }
    if let Some(toml::Value::Table(notif)) = table.get_mut("notifications") {
        canonicalize_notification_aliases(notif);
    }
}

fn canonicalize_notification_aliases(notif: &mut toml::Table) {
    for (alias, canonical) in [
        ("max_visible", "maxVisible"),
        ("default_timeout_ms", "defaultTimeoutMs"),
        ("low_timeout_ms", "lowTimeoutMs"),
        ("critical_timeout_ms", "criticalTimeoutMs"),
        ("pause_on_hover", "pauseOnHover"),
        ("quiet_on_fullscreen", "quietOnFullscreen"),
        ("critical_bypasses_dnd", "criticalBypassesDnd"),
        ("group_by_app", "groupByApp"),
        ("sound_enabled", "soundEnabled"),
        ("history_limit", "historyLimit"),
        ("persist_history", "persistHistory"),
        ("muted_apps", "mutedApps"),
    ] {
        rename_alias_key(notif, alias, canonical);
    }
    if let Some(toml::Value::Array(rules)) = notif.get_mut("rules") {
        canonicalize_notification_rules(rules);
    }
}

fn canonicalize_notification_rules(rules: &mut [toml::Value]) {
    for rule in rules {
        if let toml::Value::Table(rule_tbl) = rule {
            canonicalize_rule_aliases(rule_tbl);
        }
    }
}

fn canonicalize_rule_aliases(rule_tbl: &mut toml::Table) {
    for (alias, canonical) in [
        ("app_name", "appName"),
        ("desktop_entry", "desktopEntry"),
        ("summary_contains", "summaryContains"),
        ("bypass_dnd", "bypassDnd"),
        ("timeout_ms", "timeoutMs"),
        ("urgency_override", "urgencyOverride"),
    ] {
        rename_alias_key(rule_tbl, alias, canonical);
    }
}

fn rename_alias_key(section: &mut toml::Table, alias: &str, canonical: &str) {
    if section.contains_key(canonical) {
        if section.remove(alias).is_some() {
            tracing::warn!(
                alias,
                canonical,
                "ignoring redundant shell.toml alias because canonical key is already set"
            );
        }
        return;
    }
    if let Some(val) = section.remove(alias) {
        section.insert(canonical.to_owned(), val);
    }
}

#[must_use]
pub fn shell_config_layers_for_env(env: &XdgEnv) -> Vec<PathBuf> {
    let mut layers = kylver_data_file_candidates(env, "shell.toml");
    if let Some(user_path) = env.kylver_config_dir().map(|dir| dir.join("shell.toml")) {
        if let Some(pos) = layers.iter().position(|existing| existing == &user_path) {
            layers.remove(pos);
        }
        layers.push(user_path);
    }
    layers
}

fn check_user_config_path(path: &Path) -> Result<(), ServiceError> {
    if is_immutable_data_config_path(path) {
        return Err(ServiceError::Config(format!(
            "refusing to write shell.toml to immutable data layer `{}`; persist only to user config path",
            path.display()
        )));
    }
    Ok(())
}

fn is_immutable_data_config_path(path: &Path) -> bool {
    let env = XdgEnv::from_env();
    let user_config_path = env.kylver_config_dir().map(|dir| dir.join("shell.toml"));
    if user_config_path.as_deref() == Some(path) {
        return false;
    }
    path == Path::new(SYSTEM_SHELL_CONFIG_PATH)
        || kylver_data_file_candidates(&env, "shell.toml")
            .iter()
            .any(|candidate| candidate == path)
}

#[must_use]
pub fn kylver_config_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_config_dir()
}

#[must_use]
pub fn kylver_state_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_state_dir()
}

#[must_use]
pub fn kylver_cache_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_cache_dir()
}

#[must_use]
pub fn default_shell_config_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("shell.toml"))
}

#[cfg(test)]
mod tests;
