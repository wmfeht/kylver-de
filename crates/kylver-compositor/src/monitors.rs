//! Native monitor configuration persistence (`~/.config/kylver/monitors.toml`) and live output
//! reconfiguration descriptors for `kylver-compositor`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub use kylver_gpu::TearingPolicy;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// Default relative path under `$XDG_CONFIG_HOME` / `~/.config`.
const MONITORS_CONFIG_REL: &str = "kylver/monitors.toml";

/// Persisted display configuration for a single Wayland/DRM output connector.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMonitorConfig {
    /// Connector name (e.g. `"DP-1"`, `"HDMI-A-1"`, `"eDP-1"`).
    pub name: String,
    /// Physical mode width in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Physical mode height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Refresh rate in millihertz (e.g. `144_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_mhz: Option<u32>,
    /// Fractional scale numerator in 1/120th units (`120` = 1.0x, `150` = 1.25x, `240` = 2.0x).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_120: Option<u32>,
    /// Quarter-turn rotation (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<u8>,
    /// Logical X layout position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    /// Logical Y layout position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Optional mirrored target connector name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    /// Optional enabled flag (`Some(false)` keeps the connected output disabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Optional EDID serial fingerprint used as a fallback lookup key when connector numbering
    /// changes across dock/MST reconnects (e.g. `DP-3` vs `DP-5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Asynchronous page-flip (tearing) policy for this output (`"off"`, `"fullscreen"`, or
    /// `"always"`; defaults to `"off"`).
    #[serde(default)]
    pub tearing: TearingPolicy,
}

/// Live output reconfiguration request queued on [`crate::state::KylverState`] for the active
/// backend (`drm` or `nested`) to apply atomically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOutputChange {
    /// Target connector name.
    pub name: String,
    /// Target physical width in pixels.
    pub width: u32,
    /// Target physical height in pixels.
    pub height: u32,
    /// Target refresh rate in millihertz.
    pub refresh_mhz: u32,
    /// Target fractional scale in 1/120th units.
    pub scale_120: u32,
    /// Target quarter-turn rotation (`0..=3`).
    pub transform: u8,
    /// Target logical X coordinate.
    pub x: i32,
    /// Target logical Y coordinate.
    pub y: i32,
    /// Whether this output head should be enabled (`false` disables CRTC/scanout).
    pub enabled: bool,
    /// Optional mirrored target connector name (`None` clears mirroring).
    pub mirror_of: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct MonitorsFile {
    #[serde(default)]
    monitors: Vec<SavedMonitorConfig>,
}

/// Manages reading and writing `~/.config/kylver/monitors.toml`.
#[derive(Clone, Debug)]
pub struct MonitorConfigStore {
    path: Option<PathBuf>,
    entries: BTreeMap<String, SavedMonitorConfig>,
}

impl Default for MonitorConfigStore {
    fn default() -> Self {
        Self::load_default()
    }
}

impl MonitorConfigStore {
    /// Resolves the canonical user config path (`$XDG_CONFIG_HOME/kylver/monitors.toml` or
    /// `~/.config/kylver/monitors.toml`).
    #[must_use]
    pub fn default_config_path() -> Option<PathBuf> {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join(MONITORS_CONFIG_REL));
        }
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config").join(MONITORS_CONFIG_REL))
    }

    /// Loads persisted monitor settings from [`Self::default_config_path`], tolerating a missing
    /// or unreadable file cleanly.
    #[must_use]
    pub fn load_default() -> Self {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(path),
            None => Self {
                path: None,
                entries: BTreeMap::new(),
            },
        }
    }

    /// Loads persisted monitor settings from an explicit path.
    #[must_use]
    pub fn load_from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut entries = BTreeMap::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            match toml::from_str::<MonitorsFile>(&raw) {
                Ok(parsed) => {
                    for cfg in parsed.monitors {
                        if !cfg.name.trim().is_empty() {
                            entries.insert(cfg.name.clone(), cfg);
                        }
                    }
                }
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "failed to parse monitors.toml; ignoring persisted monitor config");
                }
            }
        }
        Self {
            path: Some(path),
            entries,
        }
    }

    /// Creates an in-memory-only store (used in headless/isolated tests).
    #[must_use]
    pub const fn in_memory() -> Self {
        Self {
            path: None,
            entries: BTreeMap::new(),
        }
    }

    /// Returns the backing file path, if configured.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Looks up the saved monitor configuration for connector `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SavedMonitorConfig> {
        self.entries.get(name)
    }

    /// Looks up a saved monitor configuration by connector `name`, falling back to matching a
    /// non-empty EDID `serial` fingerprint when connector numbering changed (e.g. DisplayPort MST
    /// dock re-enumeration).
    #[must_use]
    pub fn get_for_output(&self, name: &str, serial: Option<&str>) -> Option<&SavedMonitorConfig> {
        if let Some(exact) = self.entries.get(name) {
            return Some(exact);
        }
        let trimmed_serial = serial.map(str::trim).filter(|s| !s.is_empty())?;
        self.entries
            .values()
            .find(|cfg| cfg.serial.as_deref().map(str::trim) == Some(trimmed_serial))
    }

    /// Inserts or updates the saved configuration for `cfg.name` and atomically writes
    /// `monitors.toml` when a backing path is configured.
    ///
    /// # Errors
    /// Returns an I/O or serialization error if writing `monitors.toml` fails.
    pub fn upsert_and_save(&mut self, cfg: SavedMonitorConfig) -> anyhow::Result<()> {
        self.entries.insert(cfg.name.clone(), cfg);
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = MonitorsFile {
            monitors: self.entries.values().cloned().collect(),
        };
        let serialized = toml::to_string_pretty(&file)?;
        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, serialized)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

/// Computes the logical output size from physical pixels, fractional `scale_120`, and quarter-turn
/// `transform` (`0` = 0°, `1` = 90°, `2` = 180°, `3` = 270°).
#[must_use]
pub fn logical_output_size(
    width: u32,
    height: u32,
    scale_120: u32,
    transform: u8,
) -> kylver_core::Size {
    let scale = f64::from(scale_120.max(30)) / 120.0;
    let lw = (f64::from(width.max(1)) / scale).round().max(1.0) as i32;
    let lh = (f64::from(height.max(1)) / scale).round().max(1.0) as i32;
    match transform % 4 {
        1 | 3 => kylver_core::Size::new(lh, lw),
        _ => kylver_core::Size::new(lw, lh),
    }
}

/// Converts a quarter-turn integer (`0..=3`) to a Smithay [`smithay::utils::Transform`].
#[must_use]
pub const fn transform_from_quarter_turns(turns: u8) -> smithay::utils::Transform {
    match turns % 4 {
        1 => smithay::utils::Transform::_90,
        2 => smithay::utils::Transform::_180,
        3 => smithay::utils::Transform::_270,
        _ => smithay::utils::Transform::Normal,
    }
}

/// Returns `true` when `connector_name` looks like an integrated/internal laptop panel.
#[must_use]
pub fn is_internal_connector(connector_name: &str) -> bool {
    let upper = connector_name.to_ascii_uppercase();
    upper.starts_with("EDP") || upper.starts_with("LVDS") || upper.starts_with("DSI")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn round_trips_monitors_toml_config() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        let mut store = MonitorConfigStore::load_from_path(&path);
        assert!(store.get("DP-1").is_none());

        let cfg = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            width: Some(3840),
            height: Some(2160),
            refresh_mhz: Some(144_000),
            scale_120: Some(150),
            transform: Some(1),
            x: Some(1920),
            y: Some(0),
            mirror_of: None,
            enabled: Some(true),
            serial: Some("CN0X92K4".to_owned()),
            tearing: TearingPolicy::Fullscreen,
        };
        store.upsert_and_save(cfg.clone()).expect("save monitors");

        let reloaded = MonitorConfigStore::load_from_path(&path);
        assert_eq!(reloaded.get("DP-1"), Some(&cfg));
        // Connector re-numbered across dock MST reconnect matches via EDID serial fallback.
        assert_eq!(reloaded.get("DP-5"), None);
        assert_eq!(
            reloaded.get_for_output("DP-5", Some("CN0X92K4")),
            Some(&cfg)
        );
        assert_eq!(reloaded.get_for_output("DP-5", Some("")), None);
        assert_eq!(reloaded.get_for_output("DP-5", None), None);
    }

    #[test]
    fn tearing_policy_toml_defaults_to_off_and_parses_kebab_case_variants() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        fs::write(
            &path,
            r#"
[[monitors]]
name = "eDP-1"
width = 1920
height = 1080

[[monitors]]
name = "DP-1"
tearing = "fullscreen"

[[monitors]]
name = "DP-2"
tearing = "always"

[[monitors]]
name = "HDMI-A-1"
tearing = "off"
"#,
        )
        .expect("write monitors.toml");

        let store = MonitorConfigStore::load_from_path(&path);
        assert_eq!(
            store.get("eDP-1").expect("eDP-1").tearing,
            TearingPolicy::Off
        );
        assert_eq!(
            store.get("DP-1").expect("DP-1").tearing,
            TearingPolicy::Fullscreen
        );
        assert_eq!(
            store.get("DP-2").expect("DP-2").tearing,
            TearingPolicy::Always
        );
        assert_eq!(
            store.get("HDMI-A-1").expect("HDMI-A-1").tearing,
            TearingPolicy::Off
        );
    }

    #[test]
    fn logical_size_accounts_for_fractional_scale_and_rotation() {
        // 3840x2160 @ 1.5x (180/120) -> 2560x1440
        assert_eq!(
            logical_output_size(3840, 2160, 180, 0),
            kylver_core::Size::new(2560, 1440)
        );
        // 2560x1440 @ 1.25x (150/120) rotated 90 deg -> 1152x2048
        assert_eq!(
            logical_output_size(2560, 1440, 150, 1),
            kylver_core::Size::new(1152, 2048)
        );
    }
}
