// SPDX-License-Identifier: MIT

//! Kylver shell configuration (`~/.config/kylver/shell.toml`) with atomic persistence and safe
//! defaults.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub use kylver_core::{
    DEFAULT_WORKSPACE_COUNT, LidCloseAction, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT,
    PowerButtonAction, WorkspaceSwitchingMode, clamp_workspace_count,
};
use kylver_tokens::{ThemeSnapshot, ThemeTone, XdgEnv, kylver_data_file_candidates};
use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::notifications::NotificationsConfig;

mod atomic;
mod bar;
mod capture;
mod extensions;
mod power;

pub(crate) use atomic::{write_file_atomic, write_file_atomic_private};
pub use bar::{
    BarBackgroundMode, BarConfig, BarDisplayMode, BarEdge, BarLayoutConfig, BarPosition, BarZone,
    DEFAULT_FLOATING_MARGIN_X, DEFAULT_FLOATING_MARGIN_Y, MAX_BAR_HEIGHT_SCALE,
    MAX_FLOATING_MARGIN, MIN_BAR_HEIGHT_SCALE, is_bar_widget_mounted,
};
pub use capture::{CaptureConfig, DEFAULT_ANNOTATE_COMMAND};
pub use extensions::ExtensionsConfig;
pub use power::{
    DEFAULT_DPMS_SECS, DEFAULT_IDLE_DIM_PERCENT, DEFAULT_POWER_CHARGE_LIMIT_PCT,
    DEFAULT_SUSPEND_SECS, IdleConfig, LockConfig, LockScreenConfig, MAX_IDLE_DIM_PERCENT,
    MAX_IDLE_TIMEOUT_SECS, MAX_POWER_CHARGE_LIMIT_PCT, MIN_IDLE_DIM_PERCENT,
    MIN_POWER_CHARGE_LIMIT_PCT, PowerPolicyConfig, PowerTriggerAction,
};

/// Immutable distribution-level default shell configuration path.
pub const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";

/// Default maximum number of recent files displayed in the launcher.
pub const DEFAULT_MAX_RECENT: usize = 8;
/// Upper bound on recent files shown in the launcher.
pub const MAX_RECENT_LIMIT: usize = 50;
/// Default custom launcher top inset in logical pixels.
pub const DEFAULT_LAUNCHER_TOP_INSET_PX: f32 = 36.0;
/// Maximum allowed custom launcher top inset in logical pixels.
pub const MAX_LAUNCHER_TOP_INSET_PX: f32 = 240.0;
/// Default launcher backdrop dim percentage (`0..=100`).
pub const DEFAULT_LAUNCHER_BACKDROP_DIM: u8 = 36;
/// Maximum launcher backdrop dim percentage (`0..=100`).
pub const MAX_LAUNCHER_BACKDROP_DIM: u8 = 100;
/// Default expanded overlay scrollbar width on hover in logical pixels.
pub const DEFAULT_SCROLLBAR_HOVER_WIDTH: u32 = 8;
/// Minimum allowed expanded overlay scrollbar width in logical pixels.
pub const MIN_SCROLLBAR_HOVER_WIDTH: u32 = 6;
/// Maximum allowed expanded overlay scrollbar width in logical pixels.
pub const MAX_SCROLLBAR_HOVER_WIDTH: u32 = 24;

/// `[general]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// Optional user-preferred text editor command (e.g. `"zed"`, `"nvim"`, `"code --wait"`).
    /// Blank strings normalize to `None` so editor resolution falls back to `$VISUAL`, `$EDITOR`,
    /// common GUI editors on `$PATH`, and finally `xdg-open`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
}

impl GeneralConfig {
    /// Returns a normalized copy with leading/trailing whitespace trimmed and blank editor
    /// strings collapsed to `None`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.editor = self
            .editor
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self
    }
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

/// Launcher presentation layout (`launcher.layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherLayout {
    /// Two-column Start Menu layout (menu/apps + pinned grid).
    #[serde(alias = "start_menu", alias = "startmenu")]
    StartMenu,
    /// Wide single-column command-palette layout.
    #[default]
    Omacast,
}

/// Presentation style for pinned items inside the launcher (`launcher.pinned_layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinnedLayout {
    /// Compact grid of pinned tiles.
    Tiles,
    /// Single-column vertical list rows.
    #[default]
    List,
}

/// `[launcher]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    /// Visual layout mode for the launcher surface.
    pub layout: LauncherLayout,
    /// Presentation style for pinned items (`tiles` or `list`).
    pub pinned_layout: PinnedLayout,
    /// Maximum number of recent files included in the launcher.
    pub max_recent: usize,
    /// Whether open compositor windows are surfaced in launcher search and views.
    pub show_open_windows: bool,
    /// Whether the launcher automatically computes its top inset from the active bar height.
    pub top_inset_auto: bool,
    /// Custom top inset in logical pixels when `top_inset_auto == false` (`0.0..=240.0`).
    pub top_inset_px: f32,
    /// Backdrop dimming percentage behind the launcher overlay (`0..=100`, default `36`).
    pub backdrop_dim: u8,
    /// Whether inline calculator evaluation is enabled in launcher search (default `true`).
    pub enable_calculator: bool,
    /// Whether the `>` command runner mode is enabled in the launcher (default `true`).
    pub enable_command_runner: bool,
    /// Whether destructive session/power actions (`Logout`, `Reboot`, `Shutdown`) prompt for
    /// confirmation before executing (default `true`).
    pub confirm_power_actions: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            layout: LauncherLayout::Omacast,
            pinned_layout: PinnedLayout::List,
            max_recent: DEFAULT_MAX_RECENT,
            show_open_windows: true,
            top_inset_auto: true,
            top_inset_px: DEFAULT_LAUNCHER_TOP_INSET_PX,
            backdrop_dim: DEFAULT_LAUNCHER_BACKDROP_DIM,
            enable_calculator: true,
            enable_command_runner: true,
            confirm_power_actions: true,
        }
    }
}

impl LauncherConfig {
    /// Returns a normalized copy with numeric bounds clamped safely.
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
        self
    }
}

/// `[scrollbars]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollbarsConfig {
    /// Whether overlay scrollbars expand smoothly on pointer hover.
    pub expand_on_hover: bool,
    /// Expanded scrollbar width in logical pixels (`6..=24`, default `8`).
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
    /// Returns a normalized copy with `hover_width` clamped into `6..=24`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.hover_width = self
            .hover_width
            .clamp(MIN_SCROLLBAR_HOVER_WIDTH, MAX_SCROLLBAR_HOVER_WIDTH);
        self
    }
}

/// Feedback mode for terminal/system bell alerts (`audio.system_bell_mode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SystemBellMode {
    /// Play an audible system bell sound.
    #[default]
    Sound,
    /// Flash a visual bell indicator without audio.
    Visual,
    /// Trigger both audible and visual bell feedback.
    Both,
    /// Disable system bell feedback completely.
    Off,
}

impl SystemBellMode {
    /// Returns the canonical kebab-case config/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sound => "sound",
            Self::Visual => "visual",
            Self::Both => "both",
            Self::Off => "off",
        }
    }
}

/// `[audio]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPreferencesConfig {
    /// System bell feedback mode (default [`SystemBellMode::Sound`]).
    pub system_bell_mode: SystemBellMode,
}

impl AudioPreferencesConfig {
    /// Returns a normalized copy of audio preferences.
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

/// Read, syntax, or schema error captured while loading a `shell.toml` layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayeredShellConfigError {
    pub path: PathBuf,
    pub message: String,
}

/// Merged [`ShellConfig`] paired with any per-layer read, parse, or validation errors.
#[derive(Clone, Debug, PartialEq)]
pub struct LayeredShellConfig {
    pub config: ShellConfig,
    pub errors: Vec<LayeredShellConfigError>,
}

const fn default_workspace_count() -> u32 {
    DEFAULT_WORKSPACE_COUNT
}

/// Top-level Kylver shell configuration loaded from `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// Configured minimum number of workspace slots (`1..=10`, default `5`).
    ///
    /// Synchronized across the compositor, overview, built-in status bar, and
    /// `kylver.workspaces` bar widget.
    #[serde(default = "default_workspace_count")]
    pub workspace_count: u32,
    /// Per-monitor workspace switching mode (`"independent"` or `"linked"`).
    #[serde(default)]
    pub workspace_switching: WorkspaceSwitchingMode,
    /// Shell and Settings palette variants keyed by canonical theme slug.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub theme_variants: BTreeMap<String, ThemeTone>,
    /// General shell preferences (such as preferred text editor).
    pub general: GeneralConfig,
    /// Status bar behavior and visual configuration.
    pub bar: BarConfig,
    /// Launcher layout and provider settings.
    pub launcher: LauncherConfig,
    /// Overlay scrollbar behavior and hover width.
    pub scrollbars: ScrollbarsConfig,
    /// Native desktop notification daemon and toast configuration.
    pub notifications: NotificationsConfig,
    /// Screensaver, dim, DPMS, lock, and suspend timeout configuration.
    pub idle: IdleConfig,
    /// Power trigger policies (lid close, power button) and battery charge limit configuration.
    pub power: PowerPolicyConfig,
    /// Session lock screen, PAM service, and hardware switch policy configuration.
    pub lock: LockConfig,
    /// Audio and system bell preferences.
    pub audio: AudioPreferencesConfig,
    /// Screenshot annotation and capture shell preferences.
    pub capture: CaptureConfig,
    /// Luau shell extension enablement and per-extension setting overrides.
    pub extensions: ExtensionsConfig,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            workspace_switching: WorkspaceSwitchingMode::default(),
            theme_variants: BTreeMap::new(),
            general: GeneralConfig::default(),
            bar: BarConfig::default(),
            launcher: LauncherConfig::default(),
            scrollbars: ScrollbarsConfig::default(),
            notifications: NotificationsConfig::default(),
            idle: IdleConfig::default(),
            power: PowerPolicyConfig::default(),
            lock: LockConfig::default(),
            audio: AudioPreferencesConfig::default(),
            capture: CaptureConfig::default(),
            extensions: ExtensionsConfig::default(),
        }
    }
}

impl ShellConfig {
    /// Returns the remembered shell variant, falling back to the authored palette.
    #[must_use]
    pub fn theme_variant(&self, slug: &str) -> ThemeTone {
        self.theme_variants.get(slug).copied().unwrap_or_default()
    }

    /// Updates just one user preference, preserving inherited defaults and compositor tables.
    ///
    /// # Errors
    /// Returns an error for an immutable path, invalid configuration, or failed file operation.
    pub fn save_theme_variant(
        path: &Path,
        slug: &str,
        tone: ThemeTone,
    ) -> Result<(), ServiceError> {
        check_user_config_path(path)?;
        let mut doc = match fs::read_to_string(path) {
            Ok(raw) => raw
                .parse::<toml_edit::DocumentMut>()
                .map_err(|err| ServiceError::Config(err.to_string()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => toml_edit::DocumentMut::new(),
            Err(err) => return Err(err.into()),
        };
        let variants = doc
            .entry("theme_variants")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .ok_or_else(|| ServiceError::Config("theme_variants must be a table".to_owned()))?;
        variants.insert(slug, toml_edit::value(tone.as_str()));
        let text = doc.to_string();
        Self::from_toml_str(&text)?;
        write_file_atomic(path, text.as_bytes())
    }

    /// Derives a presentation snapshot from the unmodified theme (including live previews).
    /// App Sync always works from the original committed tokens.
    #[must_use]
    pub fn shell_theme(&self, mut base: ThemeSnapshot) -> ThemeSnapshot {
        let tone = self.theme_variant(&base.active_preset);
        if tone != ThemeTone::Default {
            base.tokens = base.tokens.with_tone(tone);
        }
        base
    }

    /// Resolves the default user configuration path: `$XDG_CONFIG_HOME/kylver/shell.toml` or
    /// `~/.config/kylver/shell.toml`.
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_shell_config_path()
    }

    /// Parses a [`ShellConfig`] from a TOML string and normalizes numeric ranges.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, ServiceError> {
        let parsed: Self = toml::from_str(raw)?;
        Ok(parsed.normalized())
    }

    /// Serializes this configuration to pretty-printed TOML with a trailing newline.
    ///
    /// # Errors
    /// Returns [`ServiceError::TomlSerialize`] if TOML serialization fails.
    pub fn to_toml_string_pretty(&self) -> Result<String, ServiceError> {
        let mut text = toml::to_string_pretty(self)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        Ok(text)
    }

    /// Loads `shell.toml` from `path`, returning `Ok(ShellConfig::default())` when the file does
    /// not exist yet.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Toml`] if reading or parsing an existing
    /// file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, ServiceError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    /// Loads and validates a single `shell.toml` file (including legacy alias canonicalization).
    ///
    /// Returns `Ok(None)` when `path` does not exist.
    ///
    /// # Errors
    /// Returns [`ServiceError::Io`] or [`ServiceError::Toml`] if reading or parsing fails.
    pub fn inspect_user_file(path: &Path) -> Result<Option<Self>, ServiceError> {
        let Some(table) = read_shell_layer_if_exists(path)? else {
            return Ok(None);
        };
        let parsed: Self = toml::Value::Table(table).try_into()?;
        Ok(Some(parsed.normalized()))
    }

    /// Loads and recursively merges ascending-precedence `shell.toml` layers, returning any
    /// per-layer read, parse, or validation errors instead of dropping them silently.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the final merged table cannot be deserialized into
    /// [`ShellConfig`].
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
                    });
                    continue;
                }
            };
            let mut candidate = merged.clone();
            merge_toml_tables(&mut candidate, table);
            match toml::Value::Table(candidate.clone()).try_into::<Self>() {
                Ok(_) => merged = candidate,
                Err(err) => {
                    let message = err.to_string();
                    tracing::warn!(
                        path = %path.display(),
                        error = %message,
                        "ignoring invalid shell.toml layer"
                    );
                    errors.push(LayeredShellConfigError {
                        path: path.clone(),
                        message,
                    });
                }
            }
        }
        let parsed: Self = toml::Value::Table(merged).try_into()?;
        Ok(LayeredShellConfig {
            config: parsed.normalized(),
            errors,
        })
    }

    /// Loads and recursively merges ascending-precedence `shell.toml` layers.
    ///
    /// Later entries in `layer_paths` override earlier entries key-by-key via
    /// [`merge_toml_tables`]. Missing files are skipped silently; unreadable, syntactically
    /// malformed, or schema-invalid individual layers emit a warning and are skipped so valid
    /// distribution/system defaults are never dropped.
    ///
    /// # Errors
    /// Returns [`ServiceError::Toml`] if the final merged table cannot be deserialized into
    /// [`ShellConfig`].
    pub fn load_layered(layer_paths: &[PathBuf]) -> Result<Self, ServiceError> {
        Ok(Self::load_layered_with_errors(layer_paths)?.config)
    }

    /// Loads layered `shell.toml` from `$XDG_DATA_DIRS` / `$XDG_DATA_HOME` (`kylver/shell.toml`,
    /// covering `/usr/share/kylver/shell.toml`, `/usr/local/share/kylver/shell.toml`, and
    /// `~/.local/share/kylver/shell.toml`) overlaid by [`Self::default_path`]
    /// (`~/.config/kylver/shell.toml`), skipping missing files and warning without aborting if an
    /// individual layer is malformed.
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

    /// Persists `self` atomically to `path` via a sibling temporary file + POSIX rename so
    /// concurrent watchers never observe a partially written file.
    ///
    /// Refuses to write into immutable system/data layers (such as `/usr/share/kylver/shell.toml`
    /// or `~/.local/share/kylver/shell.toml`); callers must persist only to the per-user config
    /// path (`~/.config/kylver/shell.toml`).
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `path` targets an immutable system/data layer, or
    /// [`ServiceError`] if serialization, temp-file creation, sync, or rename fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        check_user_config_path(path)?;
        let toml_text = self.clone().normalized().to_toml_string_pretty()?;
        write_file_atomic(path, toml_text.as_bytes())
    }

    /// Returns a normalized copy with all numeric bounds clamped and collections cleaned.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            workspace_count: clamp_workspace_count(self.workspace_count),
            workspace_switching: self.workspace_switching,
            theme_variants: self.theme_variants,
            general: self.general.normalized(),
            bar: self.bar.normalized(),
            launcher: self.launcher.normalized(),
            scrollbars: self.scrollbars.normalized(),
            notifications: self.notifications.clamped(),
            idle: self.idle.normalized(),
            power: self.power.normalized(),
            lock: self.lock.normalized(),
            audio: self.audio.normalized(),
            capture: self.capture.normalized(),
            extensions: self.extensions.normalized(),
        }
    }
}

/// Recursively merges `overlay` into `base`.
///
/// Nested TOML tables are merged key-by-key recursively; scalars, arrays, and values whose types
/// differ between `base` and `overlay` are replaced wholesale by `overlay`.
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

fn canonicalize_shell_toml_aliases(table: &mut toml::Table) {
    if let Some(toml::Value::Table(idle)) = table.get_mut("idle") {
        rename_alias_key(idle, "dim_secs", "screensaver_secs");
        rename_alias_key(idle, "dpms_off_secs", "dpms_secs");
    }
    if let Some(toml::Value::Table(lock)) = table.get_mut("lock") {
        rename_alias_key(lock, "show_media", "show_media_widget");
        rename_alias_key(lock, "lock_before_suspend", "lock_on_sleep");
    }
}

fn rename_alias_key(section: &mut toml::Table, alias: &str, canonical: &str) {
    if !section.contains_key(canonical)
        && let Some(val) = section.remove(alias)
    {
        section.insert(canonical.to_owned(), val);
    }
}

/// Resolves ascending-precedence `shell.toml` layer paths for `env`:
/// data layers from [`kylver_data_file_candidates`] (e.g. `/usr/share/kylver/shell.toml`,
/// `/usr/local/share/kylver/shell.toml`, `~/.local/share/kylver/shell.toml`) followed by the
/// per-user `$XDG_CONFIG_HOME/kylver/shell.toml` (or `~/.config/kylver/shell.toml`).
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

/// Resolves the per-user Kylver config directory (`$XDG_CONFIG_HOME/kylver` or
/// `~/.config/kylver`).
#[must_use]
pub fn kylver_config_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_config_dir()
}

/// Resolves the per-user Kylver state directory (`$XDG_STATE_HOME/kylver` or
/// `~/.local/state/kylver`).
#[must_use]
pub fn kylver_state_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_state_dir()
}

/// Resolves the per-user Kylver cache directory (`$XDG_CACHE_HOME/kylver` or
/// `~/.cache/kylver`).
#[must_use]
pub fn kylver_cache_dir() -> Option<PathBuf> {
    XdgEnv::from_env().kylver_cache_dir()
}

/// Resolves the default `shell.toml` path (`$XDG_CONFIG_HOME/kylver/shell.toml` or
/// `~/.config/kylver/shell.toml`).
#[must_use]
pub fn default_shell_config_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("shell.toml"))
}

#[cfg(test)]
mod tests;
