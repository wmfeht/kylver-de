//! Kylver shell configuration (`~/.config/kylver/shell.toml`) with atomic persistence and safe
//! defaults.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::ServiceError;

/// Default maximum number of recent files displayed in the launcher.
pub const DEFAULT_MAX_RECENT: usize = 8;
/// Upper bound on recent files shown in the launcher.
pub const MAX_RECENT_LIMIT: usize = 50;
/// Minimum allowed bar height scale multiplier.
pub const MIN_BAR_HEIGHT_SCALE: f32 = 0.5;
/// Maximum allowed bar height scale multiplier.
pub const MAX_BAR_HEIGHT_SCALE: f32 = 2.0;

/// Screen edge where the shell bar is anchored (`bar.position`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarPosition {
    /// Docked along the top screen edge.
    #[default]
    Top,
    /// Docked along the bottom screen edge.
    Bottom,
    /// Docked along the left screen edge.
    Left,
    /// Docked along the right screen edge.
    Right,
}

/// Alias for [`BarPosition`] matching screen-edge terminology.
pub type BarEdge = BarPosition;

impl BarPosition {
    /// Returns `true` when the bar runs vertically along the left or right edge.
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Returns `true` when the bar runs horizontally along the top or bottom edge.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Visual backdrop mode for the shell bar (`bar.background`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BarBackgroundMode {
    /// Solid opaque surface fill.
    #[default]
    Opaque,
    /// Translucent frosted-glass backdrop.
    Glassy,
    /// Fully transparent bar background (only widgets/pills carry chrome).
    #[serde(alias = "none")]
    Transparent,
}

/// Launcher presentation layout (`launcher.layout`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LauncherLayout {
    /// Two-column Start Menu layout (menu/apps + pinned grid).
    #[default]
    #[serde(alias = "start_menu", alias = "startmenu")]
    StartMenu,
    /// Wide single-column command-palette layout.
    Omacast,
}

/// `[bar]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    /// Screen edge where the bar is anchored.
    pub position: BarPosition,
    /// Visual backdrop rendering mode.
    pub background: BarBackgroundMode,
    /// Whether the bar floats inset from the screen edges instead of spanning edge-to-edge.
    pub floating: bool,
    /// Whether to display the center clock widget.
    pub show_clock: bool,
    /// Whether to display the focused window title in the bar.
    pub show_window_title: bool,
    /// Scale multiplier applied to the semantic token `space.bar_height` (`0.5..=2.0`).
    pub bar_height_scale: f32,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            position: BarPosition::Top,
            background: BarBackgroundMode::Opaque,
            floating: false,
            show_clock: true,
            show_window_title: true,
            bar_height_scale: 1.0,
        }
    }
}

impl BarConfig {
    /// Returns a normalized copy with `bar_height_scale` clamped into safe finite bounds.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if !self.bar_height_scale.is_finite() {
            self.bar_height_scale = 1.0;
        } else {
            self.bar_height_scale = self
                .bar_height_scale
                .clamp(MIN_BAR_HEIGHT_SCALE, MAX_BAR_HEIGHT_SCALE);
        }
        self
    }
}

/// `[launcher]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    /// Visual layout mode for the launcher surface.
    pub layout: LauncherLayout,
    /// Maximum number of recent files included in the launcher.
    pub max_recent: usize,
    /// Whether open compositor windows are surfaced in launcher search and views.
    pub show_open_windows: bool,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            layout: LauncherLayout::StartMenu,
            max_recent: DEFAULT_MAX_RECENT,
            show_open_windows: true,
        }
    }
}

impl LauncherConfig {
    /// Returns a normalized copy with `max_recent` clamped to [`MAX_RECENT_LIMIT`].
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.max_recent = self.max_recent.min(MAX_RECENT_LIMIT);
        self
    }
}

/// Top-level Kylver shell configuration loaded from `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// Status bar behavior and visual configuration.
    pub bar: BarConfig,
    /// Launcher layout and provider settings.
    pub launcher: LauncherConfig,
}

impl ShellConfig {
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

    /// Loads `shell.toml` from [`Self::default_path`], falling back to defaults if absent or
    /// malformed.
    #[must_use]
    pub fn load_default() -> Self {
        let Some(path) = Self::default_path() else {
            return Self::default();
        };
        match Self::load_from_path(&path) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse kylver shell.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Persists `self` atomically to `path` via a sibling temporary file + POSIX rename so
    /// concurrent watchers never observe a partially written file.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if serialization, temp-file creation, sync, or rename fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let toml_text = self.to_toml_string_pretty()?;
        write_file_atomic(path, toml_text.as_bytes())
    }

    /// Returns a normalized copy with all numeric bounds clamped cleanly.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            bar: self.bar.normalized(),
            launcher: self.launcher.normalized(),
        }
    }
}

/// Resolves the per-user Kylver config directory (`$XDG_CONFIG_HOME/kylver` or
/// `~/.config/kylver`).
#[must_use]
pub fn kylver_config_dir() -> Option<PathBuf> {
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(config_home).join("kylver"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".config/kylver"))
}

/// Resolves the per-user Kylver state directory (`$XDG_STATE_HOME/kylver` or
/// `~/.local/state/kylver`).
#[must_use]
pub fn kylver_state_dir() -> Option<PathBuf> {
    if let Some(state_home) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(state_home).join("kylver"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".local/state/kylver"))
}

/// Resolves the per-user Kylver cache directory (`$XDG_CACHE_HOME/kylver` or
/// `~/.cache/kylver`).
#[must_use]
pub fn kylver_cache_dir() -> Option<PathBuf> {
    if let Some(cache_home) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(cache_home).join("kylver"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".cache/kylver"))
}

/// Resolves the default `shell.toml` path (`$XDG_CONFIG_HOME/kylver/shell.toml` or
/// `~/.config/kylver/shell.toml`).
#[must_use]
pub fn default_shell_config_path() -> Option<PathBuf> {
    kylver_config_dir().map(|dir| dir.join("shell.toml"))
}

/// Writes `bytes` atomically to `path` via a unique sibling temporary file + `sync_all` + rename.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, false)
}

/// Writes `bytes` atomically to `path` with strict owner-only permissions (`0600` file, `0700`
/// parent directory on Unix) so sensitive state such as clipboard history or notification records
/// is never world-readable.
///
/// # Errors
/// Returns [`ServiceError::Io`] if directory creation, file writing, syncing, or renaming fails.
pub(crate) fn write_file_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), ServiceError> {
    write_file_atomic_inner(path, bytes, true)
}

fn write_file_atomic_inner(path: &Path, bytes: &[u8], private: bool) -> Result<(), ServiceError> {
    static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let pid = std::process::id();
    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ServiceError::Io(err));
    }
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_partial_toml_overrides() {
        let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
        assert_eq!(defaults, ShellConfig::default());
        assert_eq!(defaults.bar.position, BarPosition::Top);
        assert!(defaults.bar.position.is_horizontal());
        assert!(!defaults.bar.position.is_vertical());
        assert_eq!(defaults.bar.background, BarBackgroundMode::Opaque);
        assert!(!defaults.bar.floating);
        assert!(defaults.bar.show_clock);
        assert!(defaults.bar.show_window_title);
        assert_eq!(defaults.bar.bar_height_scale, 1.0);
        assert_eq!(defaults.launcher.layout, LauncherLayout::StartMenu);
        assert_eq!(defaults.launcher.max_recent, DEFAULT_MAX_RECENT);
        assert!(defaults.launcher.show_open_windows);

        let custom = ShellConfig::from_toml_str(
            r#"
[bar]
position = "left"
background = "glassy"
floating = true
show_clock = false
bar_height_scale = 1.25

[launcher]
layout = "omacast"
max_recent = 12
show_open_windows = false
"#,
        )
        .expect("custom toml parses");

        assert_eq!(custom.bar.position, BarPosition::Left);
        assert!(custom.bar.position.is_vertical());
        assert_eq!(custom.bar.background, BarBackgroundMode::Glassy);
        assert!(custom.bar.floating);
        assert!(!custom.bar.show_clock);
        assert!(custom.bar.show_window_title);
        assert_eq!(custom.bar.bar_height_scale, 1.25);
        assert_eq!(custom.launcher.layout, LauncherLayout::Omacast);
        assert_eq!(custom.launcher.max_recent, 12);
        assert!(!custom.launcher.show_open_windows);
    }

    #[test]
    fn clamps_numeric_bounds_and_round_trips_atomically() {
        let clamped = ShellConfig::from_toml_str(
            r#"
[bar]
bar_height_scale = 9.0
background = "transparent"

[launcher]
max_recent = 999
"#,
        )
        .expect("clamped parse");
        assert_eq!(clamped.bar.bar_height_scale, MAX_BAR_HEIGHT_SCALE);
        assert_eq!(clamped.bar.background, BarBackgroundMode::Transparent);
        assert_eq!(clamped.launcher.max_recent, MAX_RECENT_LIMIT);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("kylver/shell.toml");
        assert_eq!(
            ShellConfig::load_from_path(&path).expect("missing returns default"),
            ShellConfig::default()
        );

        clamped.save_atomic(&path).expect("save atomic");
        let reloaded = ShellConfig::load_from_path(&path).expect("reload saved");
        assert_eq!(reloaded, clamped);
    }
}
