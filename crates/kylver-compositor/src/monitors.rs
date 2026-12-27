// SPDX-License-Identifier: MIT

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub use kylver_gpu::TearingPolicy;
pub use kylver_protocol::ipc::VrrMode;
pub use kylver_tokens::{GpuConfig, SecondaryCopyMode};
use serde::{Deserialize, Serialize};
use tracing::warn;

pub mod reflow;

const MONITORS_CONFIG_REL: &str = "kylver/monitors.toml";

static NEXT_MONITORS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMonitorConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_120: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(default)]
    pub tearing: TearingPolicy,
    #[serde(default)]
    pub vrr: VrrMode,
    #[serde(default)]
    pub hdr: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOutputChange {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub scale_120: u32,
    pub transform: u8,
    pub x: i32,
    pub y: i32,
    pub enabled: bool,
    pub mirror_of: Option<String>,
    pub vrr: VrrMode,
    pub tearing: TearingPolicy,
    pub hdr: bool,
}

enum ConnectorError {
    EmptyName,
    SelfMirror,
}

impl SavedMonitorConfig {
    fn normalize_connectors(&mut self) -> Result<(), ConnectorError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ConnectorError::EmptyName);
        }
        if name.len() != self.name.len() {
            self.name = name.to_owned();
        }
        if let Some(serial) = self.serial.as_deref() {
            let trimmed = serial.trim();
            if trimmed.is_empty() {
                self.serial = None;
            } else if trimmed.len() != serial.len() {
                self.serial = Some(trimmed.to_owned());
            }
        }
        let Some(mirror) = self.mirror_of.as_deref() else {
            return Ok(());
        };
        let target = mirror.trim();
        if target.is_empty() {
            self.mirror_of = None;
        } else if target.eq_ignore_ascii_case(&self.name) {
            return Err(ConnectorError::SelfMirror);
        } else if target.len() != mirror.len() {
            self.mirror_of = Some(target.to_owned());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct MonitorsFile {
    #[serde(default, skip_serializing_if = "GpuConfig::is_default")]
    gpu: GpuConfig,
    #[serde(default)]
    monitors: Vec<SavedMonitorConfig>,
}

#[derive(Clone, Debug)]
pub struct MonitorConfigStore {
    path: Option<PathBuf>,
    gpu: GpuConfig,
    entries: Vec<SavedMonitorConfig>,
}

impl Default for MonitorConfigStore {
    fn default() -> Self {
        Self::load_default()
    }
}

fn find_monitor_read_index(
    entries: &[SavedMonitorConfig],
    name: &str,
    serial: Option<&str>,
) -> Option<usize> {
    let trimmed_name = name.trim();
    let trimmed_serial = serial.map(str::trim).filter(|s| !s.is_empty());
    if let Some(req_serial) = trimmed_serial {
        if let Some(idx) = entries
            .iter()
            .position(|cfg| cfg.serial.as_deref().map(str::trim) == Some(req_serial))
        {
            return Some(idx);
        }
        return entries.iter().position(|cfg| {
            cfg.name.trim() == trimmed_name
                && cfg.serial.as_deref().is_none_or(|s| s.trim().is_empty())
        });
    }
    entries
        .iter()
        .position(|cfg| cfg.name.trim() == trimmed_name)
}

fn find_monitor_upsert_index(
    entries: &[SavedMonitorConfig],
    name: &str,
    serial: Option<&str>,
) -> Option<usize> {
    let trimmed_name = name.trim();
    let trimmed_serial = serial.map(str::trim).filter(|s| !s.is_empty());
    if let Some(req_serial) = trimmed_serial {
        if let Some(idx) = entries
            .iter()
            .position(|cfg| cfg.serial.as_deref().map(str::trim) == Some(req_serial))
        {
            return Some(idx);
        }
        // Only upgrade an unnamed-serial entry with the same connector name; never clobber a
        // conflicting non-empty serial.
        return entries.iter().position(|cfg| {
            cfg.name.trim() == trimmed_name
                && cfg.serial.as_deref().is_none_or(|s| s.trim().is_empty())
        });
    }
    entries.iter().position(|cfg| {
        cfg.name.trim() == trimmed_name && cfg.serial.as_deref().is_none_or(|s| s.trim().is_empty())
    })
}

fn upsert_entry(entries: &mut Vec<SavedMonitorConfig>, mut cfg: SavedMonitorConfig) {
    if let Some(idx) = find_monitor_upsert_index(entries, &cfg.name, cfg.serial.as_deref()) {
        if cfg.id.is_none() {
            cfg.id = entries[idx].id.clone();
        }
        entries[idx] = cfg;
    } else {
        entries.push(cfg);
    }
}

impl MonitorConfigStore {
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

    #[must_use]
    pub fn load_default() -> Self {
        match Self::default_config_path() {
            Some(path) => Self::load_from_path(path),
            None => Self {
                path: None,
                gpu: GpuConfig::default(),
                entries: Vec::new(),
            },
        }
    }

    #[must_use]
    pub fn load_from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (gpu, entries) = Self::load_file(&path);
        Self {
            path: Some(path),
            gpu,
            entries,
        }
    }

    fn load_file(path: &Path) -> (GpuConfig, Vec<SavedMonitorConfig>) {
        let mut entries = Vec::new();
        let Ok(raw) = fs::read_to_string(path) else {
            return (GpuConfig::default(), entries);
        };
        let parsed = match toml::from_str::<MonitorsFile>(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to parse monitors.toml; ignoring persisted monitor config");
                return (GpuConfig::default(), entries);
            }
        };
        let gpu = parsed.gpu.normalized();
        for mut cfg in parsed.monitors {
            match cfg.normalize_connectors() {
                Ok(()) => {}
                Err(ConnectorError::EmptyName) => continue,
                Err(ConnectorError::SelfMirror) => {
                    warn!(
                        path = %path.display(),
                        monitor = %cfg.name,
                        "ignoring self-mirroring monitor entry in monitors.toml"
                    );
                    cfg.mirror_of = None;
                }
            }
            upsert_entry(&mut entries, cfg);
        }
        (gpu, entries)
    }

    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            gpu: GpuConfig::default(),
            entries: Vec::new(),
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub const fn gpu_config(&self) -> &GpuConfig {
        &self.gpu
    }

    pub fn set_gpu_config(&mut self, gpu: GpuConfig) {
        self.gpu = gpu.normalized();
    }

    pub fn set_gpu_config_and_save(&mut self, gpu: GpuConfig) -> anyhow::Result<GpuConfig> {
        let normalized = gpu.normalized();
        if let Some(ref path) = self.path {
            write_monitors_file(path, &normalized, &self.entries)?;
        }
        self.gpu = normalized.clone();
        Ok(normalized)
    }

    #[must_use]
    pub fn entries(&self) -> &[SavedMonitorConfig] {
        &self.entries
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SavedMonitorConfig> {
        let trimmed = name.trim();
        self.entries.iter().find(|cfg| cfg.name.trim() == trimmed)
    }

    #[must_use]
    pub fn get_for_output(&self, name: &str, serial: Option<&str>) -> Option<&SavedMonitorConfig> {
        find_monitor_read_index(&self.entries, name, serial).map(|idx| &self.entries[idx])
    }

    pub fn upsert_and_save(&mut self, mut cfg: SavedMonitorConfig) -> anyhow::Result<()> {
        match cfg.normalize_connectors() {
            Ok(()) => {}
            Err(ConnectorError::EmptyName) => {
                anyhow::bail!("monitor connector name must not be empty");
            }
            Err(ConnectorError::SelfMirror) => {
                anyhow::bail!("monitor `{}` cannot mirror itself", cfg.name);
            }
        }

        if let Some(ref path) = self.path {
            let mut next_entries = self.entries.clone();
            upsert_entry(&mut next_entries, cfg);
            write_monitors_file(path, &self.gpu, &next_entries)?;
            self.entries = next_entries;
        } else {
            upsert_entry(&mut self.entries, cfg);
        }
        Ok(())
    }
}

fn write_monitors_file(
    path: &Path,
    gpu: &GpuConfig,
    entries: &[SavedMonitorConfig],
) -> anyhow::Result<()> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir)?;
    }
    let dir = parent.unwrap_or_else(|| Path::new("."));
    let file = MonitorsFile {
        gpu: gpu.clone(),
        monitors: entries.to_vec(),
    };
    let serialized = toml::to_string_pretty(&file)?;
    let seq = NEXT_MONITORS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".monitors.toml.tmp.{}.{seq}", std::process::id()));
    if let Err(err) = fs::write(&tmp_path, serialized) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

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

#[must_use]
pub const fn transform_from_quarter_turns(turns: u8) -> smithay::utils::Transform {
    match turns % 4 {
        1 => smithay::utils::Transform::_90,
        2 => smithay::utils::Transform::_180,
        3 => smithay::utils::Transform::_270,
        _ => smithay::utils::Transform::Normal,
    }
}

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
            id: Some("main-display".to_owned()),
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
            vrr: VrrMode::FullscreenOnly,
            hdr: true,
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
    fn vrr_mode_toml_defaults_to_off_and_round_trips_snake_case_variants() {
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
vrr = "fullscreen_only"

[[monitors]]
name = "DP-2"
vrr = "on"

[[monitors]]
name = "HDMI-A-1"
vrr = "off"
"#,
        )
        .expect("write monitors.toml");

        let mut store = MonitorConfigStore::load_from_path(&path);
        assert_eq!(store.get("eDP-1").expect("eDP-1").vrr, VrrMode::Off);
        assert_eq!(
            store.get("DP-1").expect("DP-1").vrr,
            VrrMode::FullscreenOnly
        );
        assert_eq!(store.get("DP-2").expect("DP-2").vrr, VrrMode::On);
        assert_eq!(store.get("HDMI-A-1").expect("HDMI-A-1").vrr, VrrMode::Off);

        // Saving and reloading preserves all VRR modes and serializes canonical snake_case strings.
        let mut dp1 = store.get("DP-1").expect("DP-1").clone();
        dp1.vrr = VrrMode::On;
        store.upsert_and_save(dp1).expect("save updated DP-1 vrr");

        let raw = fs::read_to_string(&path).expect("read saved monitors.toml");
        assert!(
            raw.contains(r#"vrr = "on""#),
            "expected snake_case vrr in {raw}"
        );
        let reloaded = MonitorConfigStore::load_from_path(&path);
        assert_eq!(
            reloaded.get("DP-1").expect("reloaded DP-1").vrr,
            VrrMode::On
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

    #[test]
    fn upsert_and_save_rejects_blank_connector_names_without_mutating_store_or_disk() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        let mut store = MonitorConfigStore::load_from_path(&path);

        for blank in ["", "   ", "\t\n"] {
            let err = store
                .upsert_and_save(SavedMonitorConfig {
                    name: blank.to_owned(),
                    width: Some(1920),
                    height: Some(1080),
                    ..SavedMonitorConfig::default()
                })
                .expect_err("blank connector name must be rejected");
            assert!(
                err.to_string().contains("must not be empty"),
                "unexpected error for `{blank:?}`: {err}"
            );
            assert!(store.get(blank).is_none());
            assert!(store.entries.is_empty());
            assert!(
                !path.exists(),
                "rejected blank connector must not create monitors.toml"
            );
        }

        // Save a valid monitor, then verify a subsequent blank upsert leaves disk and memory intact.
        let valid = SavedMonitorConfig {
            name: "  DP-1  ".to_owned(),
            width: Some(2560),
            height: Some(1440),
            ..SavedMonitorConfig::default()
        };
        store.upsert_and_save(valid).expect("save trimmed name");
        assert_eq!(
            store.get("DP-1").map(|c| c.name.as_str()),
            Some("DP-1"),
            "connector name should be stored trimmed"
        );
        let before_raw = fs::read_to_string(&path).expect("read monitors.toml");

        assert!(
            store
                .upsert_and_save(SavedMonitorConfig {
                    name: "   ".to_owned(),
                    ..SavedMonitorConfig::default()
                })
                .is_err()
        );
        assert_eq!(store.entries.len(), 1);
        let after_raw = fs::read_to_string(&path).expect("read monitors.toml after rejection");
        assert_eq!(before_raw, after_raw);
    }

    #[test]
    fn store_rejects_self_mirror_on_save_and_sanitizes_on_load() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        let mut store = MonitorConfigStore::load_from_path(&path);

        for self_mirror in ["DP-1", "  DP-1  ", "dp-1"] {
            let err = store
                .upsert_and_save(SavedMonitorConfig {
                    name: "DP-1".to_owned(),
                    mirror_of: Some(self_mirror.to_owned()),
                    ..SavedMonitorConfig::default()
                })
                .expect_err("self-mirroring entry must be rejected");
            assert!(
                err.to_string().contains("cannot mirror itself"),
                "unexpected error for `{self_mirror}`: {err}"
            );
            assert!(store.entries.is_empty());
            assert!(!path.exists());
        }

        // Mirroring a different connector succeeds and trims surrounding whitespace.
        store
            .upsert_and_save(SavedMonitorConfig {
                name: "DP-1".to_owned(),
                mirror_of: Some("  HDMI-A-1 ".to_owned()),
                ..SavedMonitorConfig::default()
            })
            .expect("mirroring another connector should succeed");
        assert_eq!(
            store.get("DP-1").and_then(|c| c.mirror_of.as_deref()),
            Some("HDMI-A-1")
        );

        // Hand-edited monitors.toml with self-mirror or blank mirror_of is sanitized on load.
        let hand_edited = r#"
[[monitors]]
name = "  DP-1  "
width = 1920
height = 1080
mirror_of = "dp-1"

[[monitors]]
name = "HDMI-A-1"
mirror_of = "   "

[[monitors]]
name = "   "
width = 800
"#;
        fs::write(&path, hand_edited).expect("write hand-edited monitors.toml");
        let reloaded = MonitorConfigStore::load_from_path(&path);
        assert_eq!(reloaded.entries.len(), 2);
        assert_eq!(
            reloaded.get("DP-1").and_then(|c| c.mirror_of.as_deref()),
            None
        );
        assert_eq!(
            reloaded
                .get("HDMI-A-1")
                .and_then(|c| c.mirror_of.as_deref()),
            None
        );
    }

    #[test]
    fn legacy_monitors_toml_defaults_hdr_false_and_serial_first_upsert_never_clobbers() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        fs::write(
            &path,
            r#"
[[monitors]]
name = "DP-1"
serial = "OLED-1"
width = 3840
height = 2160
refresh_mhz = 120000
"#,
        )
        .expect("write legacy monitors.toml");

        let mut store = MonitorConfigStore::load_from_path(&path);
        let oled = store.get("DP-1").expect("DP-1");
        assert!(
            !oled.hdr,
            "legacy entry without hdr key must default to false"
        );

        // Re-enumerating the same serial under DP-3 refreshes `name` in place.
        let mut moved = oled.clone();
        moved.name = "DP-3".to_owned();
        moved.hdr = true;
        store
            .upsert_and_save(moved)
            .expect("refresh name on serial match");
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].name, "DP-3");
        assert!(store.entries()[0].hdr);
        assert!(store.get("DP-1").is_none());

        // Conflicting non-empty serial on same connector name DP-3 must NOT clobber OLED-1.
        store
            .upsert_and_save(SavedMonitorConfig {
                name: "DP-3".to_owned(),
                serial: Some("IPS-2".to_owned()),
                width: Some(2560),
                height: Some(1440),
                hdr: false,
                ..SavedMonitorConfig::default()
            })
            .expect("insert conflicting serial");
        assert_eq!(store.entries().len(), 2);
        assert!(
            store
                .get_for_output("DP-3", Some("OLED-1"))
                .expect("OLED-1")
                .hdr
        );
        assert_eq!(
            store
                .get_for_output("DP-3", Some("IPS-2"))
                .expect("IPS-2")
                .width,
            Some(2560)
        );

        // Unnamed monitor on reused port DP-3 must append cleanly without clobbering serial-bearing entries.
        store
            .upsert_and_save(SavedMonitorConfig {
                name: "DP-3".to_owned(),
                serial: None,
                width: Some(1920),
                height: Some(1080),
                hdr: false,
                ..SavedMonitorConfig::default()
            })
            .expect("insert unnamed DP-3");
        assert_eq!(store.entries().len(), 3);
        assert!(
            store
                .get_for_output("DP-3", Some("OLED-1"))
                .expect("OLED-1 preserved")
                .hdr
        );
        assert_eq!(
            store
                .get_for_output("DP-3", Some("IPS-2"))
                .expect("IPS-2 preserved")
                .width,
            Some(2560)
        );
        assert_eq!(
            store
                .entries()
                .iter()
                .find(|c| c.serial.is_none())
                .expect("unnamed entry appended")
                .width,
            Some(1920)
        );
    }

    #[test]
    fn gpu_section_omitted_when_default_and_preserved_on_monitor_saves() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("monitors.toml");
        let mut store = MonitorConfigStore::load_from_path(&path);
        assert!(store.gpu_config().is_default());

        store
            .upsert_and_save(SavedMonitorConfig {
                name: "eDP-1".to_owned(),
                width: Some(1920),
                height: Some(1080),
                ..SavedMonitorConfig::default()
            })
            .expect("save default gpu monitors.toml");
        let raw_default = fs::read_to_string(&path).expect("read default monitors.toml");
        assert!(
            !raw_default.contains("[gpu]"),
            "default GpuConfig must omit [gpu] section:\n{raw_default}"
        );

        let custom_gpu = GpuConfig {
            primary: "0000:00:02.0".to_owned(),
            devices: vec!["/dev/dri/by-path/pci-0000:00:02.0-card".to_owned()],
            secondary_copy_mode: SecondaryCopyMode::GpuBlit,
            allow_dormant_secondary: false,
            dormant_teardown_delay_ms: 8000,
        };
        let saved = store
            .set_gpu_config_and_save(custom_gpu.clone())
            .expect("save custom gpu config");
        assert_eq!(saved, custom_gpu);

        // Saving a display layout must preserve the non-default [gpu] section.
        store
            .upsert_and_save(SavedMonitorConfig {
                name: "HDMI-A-1".to_owned(),
                width: Some(2560),
                height: Some(1440),
                ..SavedMonitorConfig::default()
            })
            .expect("save second monitor");
        let raw_with_gpu = fs::read_to_string(&path).expect("read monitors.toml with gpu");
        assert!(
            raw_with_gpu.contains("[gpu]"),
            "non-default GpuConfig must be preserved:\n{raw_with_gpu}"
        );

        let reloaded = MonitorConfigStore::load_from_path(&path);
        assert_eq!(reloaded.gpu_config(), &custom_gpu);
        assert_eq!(reloaded.entries().len(), 2);
    }
}
