//! Display backlight and asynchronous DDC/CI external monitor brightness service for
//! `kylver-shell`.
//!
//! Provides two layers:
//! - Synchronous sysfs backlight helpers ([`BacklightStatus`], [`read_backlight_status`],
//!   [`set_backlight_percent`], [`adjust_backlight_percent`]) preserved for backwards compatibility
//!   with internal laptop panels (`/sys/class/backlight/*`).
//! - Asynchronous per-connector brightness management ([`MonitorBrightnessService`]) unifying
//!   kernel sysfs backlights with external DDC/CI monitors over Linux I2C buses (`/dev/i2c-*`):
//!   - Fast DRM sysfs connector-to-I2C discovery (`/sys/class/drm/card*-<connector>/{ddc/,}i2c-*`)
//!     with `ddcutil detect --terse` EDID fallback when sysfs lacks a `ddc` symlink.
//!   - Per-connector brightness cache with 30 s on-demand refresh TTL (no unconditional background
//!     polling while idle) and 1.5 s post-write readback holdoff to eliminate slider flicker during
//!     rapid drags.
//!   - Per-bus coalesced latest-value writer (`tokio::sync::watch`) with 150 ms debounce,
//!     guaranteeing at most one in-flight `ddcutil` command per physical I2C bus.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use kylver_protocol::ipc::OutputSummary;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as AsyncMutex, Notify, watch};

const SYSFS_BACKLIGHT_ROOT: &str = "/sys/class/backlight";
const SYSFS_LEDS_ROOT: &str = "/sys/class/leds";
const SYSFS_DRM_ROOT: &str = "/sys/class/drm";
const DEV_ROOT: &str = "/dev";
const DDCUTIL_PROGRAM: &str = "ddcutil";
const DDCUTIL_SLEEP_MULTIPLIER: &str = "0.4";
const DDC_VCP_BRIGHTNESS: &str = "10";

/// UPower well-known D-Bus service name used for keyboard backlight control fallback.
pub const UPOWER_KBD_BACKLIGHT_BUS_NAME: &str = "org.freedesktop.UPower";
/// UPower keyboard backlight D-Bus object path.
pub const UPOWER_KBD_BACKLIGHT_OBJECT_PATH: &str = "/org/freedesktop/UPower/KbdBacklight";
/// UPower keyboard backlight D-Bus interface name.
pub const UPOWER_KBD_BACKLIGHT_INTERFACE: &str = "org.freedesktop.UPower.KbdBacklight";

const UPOWER_KBD_BACKLIGHT_TIMEOUT: Duration = Duration::from_secs(2);

/// Default refresh TTL for cached per-connector brightness readbacks (30 seconds).
pub const DEFAULT_BRIGHTNESS_CACHE_TTL: Duration = Duration::from_secs(30);

/// Default post-write readback holdoff preventing stale DDC/CI readbacks from overwriting
/// optimistic slider updates (1.5 seconds).
pub const DEFAULT_BRIGHTNESS_WRITE_HOLDOFF: Duration = Duration::from_millis(1_500);

/// Default per-bus write debounce interval coalescing rapid slider drags (150 ms).
pub const DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE: Duration = Duration::from_millis(150);

/// Default write debounce interval for standalone per-monitor DDC/CI slider coalescing (250 ms).
pub const DEFAULT_MONITOR_WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

/// Default bounded timeout per `ddcutil` subprocess invocation (3 seconds).
pub const DEFAULT_DDCUTIL_TIMEOUT: Duration = Duration::from_secs(3);

/// Snapshot of display backlight brightness availability and current percentage (`1..=100`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightStatus {
    /// Whether a Linux backlight device is present on this machine.
    pub available: bool,
    /// Current brightness percentage (`1..=100`, or `100` when unavailable).
    pub percent: u32,
    /// Sysfs device directory name (e.g. `"intel_backlight"`, `"amdgpu_bl0"`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// Snapshot of keyboard LED backlight availability and current percentage (`0..=100`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdBacklightStatus {
    /// Whether a Linux `/sys/class/leds/*kbd_backlight` device is present on this machine.
    pub available: bool,
    /// Current keyboard backlight percentage (`0..=100`, or `0` when unavailable).
    pub percent: u32,
    /// Sysfs LED device directory name (e.g. `"tpacpi::kbd_backlight"`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// Reactive monitor brightness and Night Light snapshot exposed on [`crate::ShellSnapshot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    /// Primary display backlight availability and brightness percentage (`1..=100`).
    pub display_backlight: BacklightStatus,
    /// Keyboard LED backlight availability and brightness percentage (`0..=100`).
    pub kbd_backlight: KbdBacklightStatus,
    /// Whether Night Light display warming is currently enabled.
    pub night_light_enabled: bool,
    /// Active or target Night Light color temperature in Kelvin (`1700..=6500`).
    pub night_light_kelvin: u32,
}

impl Default for MonitorSnapshot {
    fn default() -> Self {
        Self {
            display_backlight: BacklightStatus::default(),
            kbd_backlight: KbdBacklightStatus::default(),
            night_light_enabled: false,
            night_light_kelvin: kylver_core::DEFAULT_DAY_TEMP_K,
        }
    }
}

/// Brightness control backend bound to a specific display connector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BrightnessBackend {
    /// Linux kernel `/sys/class/backlight/<device>` interface (internal laptop panels).
    Sysfs {
        /// Sysfs backlight device directory name (e.g. `"intel_backlight"`, `"amdgpu_bl0"`).
        device: String,
    },
    /// External display DDC/CI over a Linux I2C bus (`/dev/i2c-<bus>`).
    DdcCi {
        /// Numeric I2C bus index (e.g. `7` for `/dev/i2c-7`).
        bus: u32,
    },
    /// Brightness control is unavailable for this connector.
    Unavailable,
}

impl BrightnessBackend {
    /// Returns the human-readable backing device identifier (`"intel_backlight"` or `"i2c-7"`),
    /// if a backend is bound.
    #[must_use]
    pub fn device_name(&self) -> Option<String> {
        match self {
            Self::Sysfs { device } => Some(device.clone()),
            Self::DdcCi { bus } => Some(format!("i2c-{bus}")),
            Self::Unavailable => None,
        }
    }

    /// Returns the canonical kebab-case backend kind string (`"sysfs"`, `"ddc-ci"`, or
    /// `"unavailable"`).
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Sysfs { .. } => "sysfs",
            Self::DdcCi { .. } => "ddc-ci",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Per-connector display brightness state and bound control backend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBrightnessInfo {
    /// Wayland/DRM output connector name (e.g. `"eDP-1"`, `"DP-1"`, `"HDMI-A-1"`).
    pub connector: String,
    /// Whether brightness reading and setting is available on this connector.
    pub available: bool,
    /// Current brightness percentage (`0..=100`, or `100` when unavailable).
    pub percent: u32,
    /// Active brightness control backend bound to this connector.
    pub backend: BrightnessBackend,
}

impl DisplayBrightnessInfo {
    /// Constructs an unavailable brightness record for `connector`.
    #[must_use]
    pub fn unavailable(connector: impl Into<String>) -> Self {
        Self {
            connector: connector.into(),
            available: false,
            percent: 100,
            backend: BrightnessBackend::Unavailable,
        }
    }
}

/// Output descriptor hint used by [`read_all_monitor_brightness`] and
/// [`read_all_monitor_brightness_in`] to dispatch internal sysfs backlights vs external DDC/CI
/// displays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputBrightnessHint {
    /// Logical Wayland output name (e.g. `"eDP-1"`, `"DP-1"`).
    pub output_name: String,
    /// DRM connector name (e.g. `"eDP-1"`, `"DP-1"`, `"HDMI-A-1"`).
    pub connector: String,
    /// Whether this output is an integrated internal panel (`eDP-*`, `LVDS-*`, `DSI-*`).
    pub is_internal: bool,
    /// Optional EDID serial number used to match external displays to DDC/CI buses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_serial: Option<String>,
}

impl OutputBrightnessHint {
    /// Returns the trimmed output name, falling back to [`Self::connector`] when empty.
    #[must_use]
    pub fn effective_output_name(&self) -> &str {
        let name = self.output_name.trim();
        if !name.is_empty() {
            name
        } else {
            self.connector.trim()
        }
    }

    /// Returns the trimmed DRM connector name, falling back to [`Self::output_name`] when empty.
    #[must_use]
    pub fn effective_connector(&self) -> &str {
        let conn = self.connector.trim();
        if !conn.is_empty() {
            conn
        } else {
            self.output_name.trim()
        }
    }

    /// Returns `true` when this output is flagged internal or matches internal DRM connector
    /// naming (`eDP-*`, `LVDS-*`, `DSI-*`).
    #[must_use]
    pub fn is_internal_panel(&self) -> bool {
        self.is_internal
            || is_internal_connector(self.effective_connector())
            || is_internal_connector(self.effective_output_name())
    }

    /// Converts this hint into an [`OutputDescriptor`] for DDC/CI bus matching.
    #[must_use]
    pub fn to_descriptor(&self) -> OutputDescriptor {
        OutputDescriptor {
            connector: self.effective_connector().to_owned(),
            internal: self.is_internal_panel(),
            make: String::new(),
            model: String::new(),
            serial: self.edid_serial.clone().unwrap_or_default(),
        }
    }
}

impl From<&OutputSummary> for OutputBrightnessHint {
    fn from(out: &OutputSummary) -> Self {
        Self {
            output_name: out.name.clone(),
            connector: out.name.clone(),
            is_internal: out.internal || is_internal_connector(&out.name),
            edid_serial: (!out.serial.trim().is_empty()).then(|| out.serial.clone()),
        }
    }
}

impl From<&OutputDescriptor> for OutputBrightnessHint {
    fn from(desc: &OutputDescriptor) -> Self {
        Self {
            output_name: desc.connector.clone(),
            connector: desc.connector.clone(),
            is_internal: desc.internal || is_internal_connector(&desc.connector),
            edid_serial: (!desc.serial.trim().is_empty()).then(|| desc.serial.clone()),
        }
    }
}

/// Per-monitor brightness entry returned by [`read_all_monitor_brightness`],
/// [`set_monitor_brightness`], and [`MonitorBrightnessService::entries`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorBrightnessEntry {
    /// Wayland/DRM output name (e.g. `"eDP-1"`, `"DP-1"`, `"HDMI-A-1"`).
    pub output_name: String,
    /// Active brightness control backend bound to this output.
    pub backend: BrightnessBackend,
    /// Whether brightness reading and setting is available on this output.
    pub available: bool,
    /// Current brightness percentage (`0..=100`, or `100` when unavailable).
    pub percent: u32,
    /// Backing device identifier (e.g. `"intel_backlight"` or `"i2c-7"`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

impl From<&DisplayBrightnessInfo> for MonitorBrightnessEntry {
    fn from(info: &DisplayBrightnessInfo) -> Self {
        Self {
            output_name: info.connector.clone(),
            device: info.backend.device_name(),
            backend: info.backend.clone(),
            available: info.available,
            percent: info.percent,
        }
    }
}

impl From<DisplayBrightnessInfo> for MonitorBrightnessEntry {
    fn from(info: DisplayBrightnessInfo) -> Self {
        Self {
            output_name: info.connector,
            device: info.backend.device_name(),
            backend: info.backend,
            available: info.available,
            percent: info.percent,
        }
    }
}

/// Minimal output metadata used to match connectors to sysfs backlights or DDC/CI I2C buses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputDescriptor {
    /// Wayland/DRM output connector name (e.g. `"DP-1"`, `"eDP-1"`).
    pub connector: String,
    /// Whether this connector is an integrated internal panel (`eDP-*`, `LVDS-*`, `DSI-*`).
    pub internal: bool,
    /// Optional EDID manufacturer string.
    pub make: String,
    /// Optional EDID model string.
    pub model: String,
    /// Optional EDID serial string.
    pub serial: String,
}

impl From<&OutputSummary> for OutputDescriptor {
    fn from(out: &OutputSummary) -> Self {
        Self {
            connector: out.name.clone(),
            internal: out.internal || is_internal_connector(&out.name),
            make: out.make.clone(),
            model: out.model.clone(),
            serial: out.serial.clone(),
        }
    }
}

/// Returns `true` if `connector` follows Linux DRM naming for an internal panel (`eDP-*`,
/// `LVDS-*`, or `DSI-*`).
#[must_use]
pub fn is_internal_connector(connector: &str) -> bool {
    let lower = connector.trim().to_ascii_lowercase();
    lower.starts_with("edp") || lower.starts_with("lvds") || lower.starts_with("dsi")
}

/// Reads the current primary backlight status from `/sys/class/backlight`.
#[must_use]
pub fn read_backlight_status() -> BacklightStatus {
    read_backlight_status_in(Path::new(SYSFS_BACKLIGHT_ROOT))
}

/// Deterministic helper reading backlight status from `root`.
#[must_use]
pub fn read_backlight_status_in(root: &Path) -> BacklightStatus {
    let Some((name, dev_dir)) = find_primary_backlight_device(root) else {
        return BacklightStatus {
            available: false,
            percent: 100,
            device: None,
        };
    };

    let Some((cur, max)) = read_raw_brightness(&dev_dir) else {
        return BacklightStatus {
            available: false,
            percent: 100,
            device: Some(name),
        };
    };

    let pct = raw_to_percent(cur, max);
    BacklightStatus {
        available: true,
        percent: pct,
        device: Some(name),
    }
}

/// Sets backlight brightness to `percent` (clamped to `1..=100`).
///
/// Tries direct sysfs write first and falls back to `brightnessctl set <pct>%` if sysfs is
/// root-owned. Returns the resulting [`BacklightStatus`].
///
/// # Errors
/// Returns an error message if no backlight device exists or neither sysfs nor `brightnessctl`
/// succeeded.
pub fn set_backlight_percent(percent: u32) -> Result<BacklightStatus, String> {
    set_backlight_percent_in(Path::new(SYSFS_BACKLIGHT_ROOT), percent)
}

/// Deterministic helper setting the primary backlight inside `root` to `percent` (`1..=100`).
///
/// Falls back to `brightnessctl` only when `root` is the live `/sys/class/backlight` directory.
///
/// # Errors
/// Returns an error message if no backlight device exists in `root` or writing fails.
pub fn set_backlight_percent_in(root: &Path, percent: u32) -> Result<BacklightStatus, String> {
    let clamped = percent.clamp(1, 100);
    let Some((name, dev_dir)) = find_primary_backlight_device(root) else {
        return Err("no backlight device available".to_owned());
    };
    set_backlight_device_percent_in(root, &name, &dev_dir, clamped)
}

fn set_backlight_device_percent_in(
    root: &Path,
    name: &str,
    dev_dir: &Path,
    clamped: u32,
) -> Result<BacklightStatus, String> {
    let (_, max) = read_raw_brightness(dev_dir)
        .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
    let raw_target = percent_to_raw(clamped, max);

    if fs::write(dev_dir.join("brightness"), format!("{raw_target}\n")).is_ok() {
        return Ok(BacklightStatus {
            available: true,
            percent: clamped,
            device: Some(name.to_owned()),
        });
    }

    if root != Path::new(SYSFS_BACKLIGHT_ROOT) {
        return Err(format!(
            "failed to write sysfs brightness for `{name}` in `{}`",
            root.display()
        ));
    }

    // Fallback to `brightnessctl` when sysfs requires udev/logind permissions.
    let status = Command::new("brightnessctl")
        .args(["-q", "set", &format!("{clamped}%")])
        .status()
        .map_err(|err| format!("failed to invoke brightnessctl: {err}"))?;
    if !status.success() {
        return Err(format!("brightnessctl exited with status {status}"));
    }

    Ok(BacklightStatus {
        available: true,
        percent: clamped,
        device: Some(name.to_owned()),
    })
}

/// Adjusts backlight brightness relatively by `delta_percent` (clamped to `1..=100`).
///
/// # Errors
/// Returns an error if no backlight device is available or updating brightness fails.
pub fn adjust_backlight_percent(delta_percent: i32) -> Result<BacklightStatus, String> {
    adjust_backlight_percent_in(Path::new(SYSFS_BACKLIGHT_ROOT), delta_percent)
}

/// Deterministic helper adjusting the primary backlight inside `root` relatively by
/// `delta_percent` (clamped to `1..=100`).
///
/// # Errors
/// Returns an error if no backlight device is available in `root` or updating brightness fails.
pub fn adjust_backlight_percent_in(
    root: &Path,
    delta_percent: i32,
) -> Result<BacklightStatus, String> {
    let current = read_backlight_status_in(root);
    if !current.available {
        return Err("no backlight device available".to_owned());
    }
    let next = i32::try_from(current.percent)
        .unwrap_or(100)
        .saturating_add(delta_percent)
        .clamp(1, 100);
    set_backlight_percent_in(root, u32::try_from(next).unwrap_or(1))
}

/// Reads the current keyboard LED backlight status from `/sys/class/leds/*kbd_backlight`.
#[must_use]
pub fn read_kbd_backlight_status() -> KbdBacklightStatus {
    read_kbd_backlight_status_in(Path::new(SYSFS_LEDS_ROOT))
}

/// Deterministic helper reading keyboard LED backlight status from `root`
/// (`<root>/*kbd_backlight/{brightness,max_brightness}`).
#[must_use]
pub fn read_kbd_backlight_status_in(root: &Path) -> KbdBacklightStatus {
    let Some((name, dev_dir)) = find_primary_kbd_backlight_device(root) else {
        return KbdBacklightStatus {
            available: false,
            percent: 0,
            device: None,
        };
    };

    let Some((cur, max)) = read_raw_brightness(&dev_dir) else {
        return KbdBacklightStatus {
            available: false,
            percent: 0,
            device: Some(name),
        };
    };

    KbdBacklightStatus {
        available: true,
        percent: kbd_raw_to_percent(cur, max),
        device: Some(name),
    }
}

/// Sets keyboard LED backlight brightness to `percent` (clamped to `0..=100`).
///
/// Writes directly to `/sys/class/leds/*kbd_backlight/brightness` first; if sysfs denies access
/// (`EACCES`/`EPERM`), falls back to native `zbus` `org.freedesktop.UPower.KbdBacklight` D-Bus
/// calls without spawning external binaries.
///
/// # Errors
/// Returns an error message if no keyboard backlight device exists or both sysfs and UPower D-Bus
/// writes fail.
pub fn set_kbd_backlight_percent(percent: u32) -> Result<KbdBacklightStatus, String> {
    set_kbd_backlight_percent_in(Path::new(SYSFS_LEDS_ROOT), percent)
}

/// Deterministic helper setting the primary keyboard LED backlight inside `root` to `percent`
/// (`0..=100`).
///
/// Falls back to `org.freedesktop.UPower.KbdBacklight` over system D-Bus only when `root` is the
/// live `/sys/class/leds` directory and the sysfs write fails with `PermissionDenied`.
///
/// # Errors
/// Returns an error message if no `*kbd_backlight` device exists in `root` or writing fails.
pub fn set_kbd_backlight_percent_in(
    root: &Path,
    percent: u32,
) -> Result<KbdBacklightStatus, String> {
    let clamped = percent.min(100);
    let Some((name, dev_dir)) = find_primary_kbd_backlight_device(root) else {
        return Err("no keyboard backlight device available".to_owned());
    };
    let (_, max) = read_raw_brightness(&dev_dir)
        .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
    let raw_target = kbd_percent_to_raw(clamped, max);
    write_kbd_backlight_raw_in(root, &name, &dev_dir, raw_target, max)
}

fn write_kbd_backlight_raw_in(
    root: &Path,
    name: &str,
    dev_dir: &Path,
    raw_target: u64,
    max: u64,
) -> Result<KbdBacklightStatus, String> {
    let clamped_raw = raw_target.min(max);
    let quantized_pct = kbd_raw_to_percent(clamped_raw, max);

    match fs::write(dev_dir.join("brightness"), format!("{clamped_raw}\n")) {
        Ok(()) => Ok(KbdBacklightStatus {
            available: true,
            percent: quantized_pct,
            device: Some(name.to_owned()),
        }),
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                && root == Path::new(SYSFS_LEDS_ROOT) =>
        {
            set_kbd_backlight_via_upower_sync(quantized_pct)?;
            Ok(KbdBacklightStatus {
                available: true,
                percent: quantized_pct,
                device: Some(name.to_owned()),
            })
        }
        Err(err) => Err(format!(
            "failed to write sysfs keyboard brightness for `{name}` in `{}`: {err}",
            root.display()
        )),
    }
}

/// Adjusts keyboard LED backlight brightness relatively by `delta_percent` (clamped to `0..=100`).
///
/// # Errors
/// Returns an error if no keyboard backlight device is available or updating brightness fails.
pub fn adjust_kbd_backlight_percent(delta_percent: i32) -> Result<KbdBacklightStatus, String> {
    adjust_kbd_backlight_percent_in(Path::new(SYSFS_LEDS_ROOT), delta_percent)
}

/// Deterministic helper adjusting the primary keyboard LED backlight inside `root` relatively by
/// `delta_percent` (clamped to `0..=100`).
///
/// Guarantees at least one discrete hardware step when `delta_percent` is non-zero and the device
/// is not already at `0` or `max_brightness` (preventing stalls on 2-step or 3-step laptop
/// keyboard backlights).
///
/// # Errors
/// Returns an error if no `*kbd_backlight` device is available in `root` or updating brightness
/// fails.
pub fn adjust_kbd_backlight_percent_in(
    root: &Path,
    delta_percent: i32,
) -> Result<KbdBacklightStatus, String> {
    let Some((name, dev_dir)) = find_primary_kbd_backlight_device(root) else {
        return Err("no keyboard backlight device available".to_owned());
    };
    let (cur_raw, max) = read_raw_brightness(&dev_dir)
        .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
    let cur = cur_raw.min(max);
    let current_pct = kbd_raw_to_percent(cur, max);
    let next_pct = i32::try_from(current_pct)
        .unwrap_or(0)
        .saturating_add(delta_percent)
        .clamp(0, 100);
    let mut raw_target = kbd_percent_to_raw(u32::try_from(next_pct).unwrap_or(0), max);

    if delta_percent > 0 && cur < max && raw_target <= cur {
        raw_target = cur.saturating_add(1).min(max);
    } else if delta_percent < 0 && cur > 0 && raw_target >= cur {
        raw_target = cur.saturating_sub(1);
    }

    write_kbd_backlight_raw_in(root, &name, &dev_dir, raw_target, max)
}

/// Sets keyboard backlight brightness (`0..=100`) natively over system D-Bus via
/// `org.freedesktop.UPower.KbdBacklight`.
///
/// # Errors
/// Returns an error string if system D-Bus or UPower is unreachable, `GetMaxBrightness()` returns
/// a non-positive value, or `SetBrightness()` fails/times out.
pub async fn set_kbd_backlight_via_upower(percent: u32) -> Result<(), String> {
    let clamped = percent.min(100);
    tokio::time::timeout(UPOWER_KBD_BACKLIGHT_TIMEOUT, async {
        let conn = zbus::Connection::system()
            .await
            .map_err(|err| format!("failed to connect to system D-Bus: {err}"))?;
        let proxy = zbus::Proxy::new(
            &conn,
            UPOWER_KBD_BACKLIGHT_BUS_NAME,
            UPOWER_KBD_BACKLIGHT_OBJECT_PATH,
            UPOWER_KBD_BACKLIGHT_INTERFACE,
        )
        .await
        .map_err(|err| format!("failed to create UPower KbdBacklight proxy: {err}"))?;
        let max_raw: i32 = proxy
            .call("GetMaxBrightness", &())
            .await
            .map_err(|err| format!("UPower KbdBacklight.GetMaxBrightness failed: {err}"))?;
        if max_raw <= 0 {
            return Err(format!(
                "UPower KbdBacklight reported non-positive max brightness ({max_raw})"
            ));
        }
        let target_raw = kbd_percent_to_raw(clamped, u64::try_from(max_raw).unwrap_or(0));
        let target_i32 = i32::try_from(target_raw)
            .unwrap_or(max_raw)
            .clamp(0, max_raw);
        let _: () = proxy
            .call("SetBrightness", &(target_i32,))
            .await
            .map_err(|err| {
                format!("UPower KbdBacklight.SetBrightness({target_i32}) failed: {err}")
            })?;
        Ok(())
    })
    .await
    .map_err(|_| {
        format!(
            "UPower KbdBacklight.SetBrightness timed out after {}s",
            UPOWER_KBD_BACKLIGHT_TIMEOUT.as_secs()
        )
    })?
}

fn set_kbd_backlight_via_upower_sync(percent: u32) -> Result<(), String> {
    // Run on a dedicated single-thread Tokio runtime inside a short-lived worker thread so this
    // fallback works safely whether called from synchronous code, `spawn_blocking`, or inside an
    // existing Tokio runtime without panicking on nested `block_on`.
    let handle = std::thread::Builder::new()
        .name("kylver-upower-kbd".to_owned())
        .spawn(move || -> Result<(), String> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| format!("failed to initialize UPower D-Bus runtime: {err}"))?;
            rt.block_on(set_kbd_backlight_via_upower(percent))
        })
        .map_err(|err| format!("failed to spawn UPower keyboard backlight thread: {err}"))?;

    handle
        .join()
        .map_err(|_| "UPower keyboard backlight worker thread panicked".to_owned())?
}

fn find_primary_backlight_device(root: &Path) -> Option<(String, PathBuf)> {
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let path = e.path();
            if path.join("brightness").exists() && path.join("max_brightness").exists() {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().next()
}

fn find_primary_kbd_backlight_device(root: &Path) -> Option<(String, PathBuf)> {
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            if !name.to_ascii_lowercase().ends_with("kbd_backlight") {
                return None;
            }
            let path = e.path();
            let has_brightness = fs::symlink_metadata(path.join("brightness"))
                .is_ok_and(|m| m.file_type().is_file());
            let has_max = fs::symlink_metadata(path.join("max_brightness"))
                .is_ok_and(|m| m.file_type().is_file());
            if has_brightness && has_max {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().next()
}

fn read_raw_brightness(dev_dir: &Path) -> Option<(u64, u64)> {
    let cur: u64 = fs::read_to_string(dev_dir.join("brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let max: u64 = fs::read_to_string(dev_dir.join("max_brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if max == 0 {
        return None;
    }
    Some((cur, max))
}

fn raw_to_percent(cur: u64, max: u64) -> u32 {
    if max == 0 {
        return 100;
    }
    let cur128 = u128::from(cur.min(max));
    let max128 = u128::from(max);
    let pct = (cur128 * 100 + max128 / 2) / max128;
    pct.clamp(1, 100) as u32
}

fn percent_to_raw(percent: u32, max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let max128 = u128::from(max);
    let raw = (max128 * u128::from(percent.clamp(1, 100)) + 50) / 100;
    raw.clamp(1, max128) as u64
}

fn kbd_raw_to_percent(cur: u64, max: u64) -> u32 {
    if max == 0 {
        return 0;
    }
    let cur128 = u128::from(cur.min(max));
    let max128 = u128::from(max);
    let pct = (cur128 * 100 + max128 / 2) / max128;
    pct.min(100) as u32
}

fn kbd_percent_to_raw(percent: u32, max: u64) -> u64 {
    if percent == 0 || max == 0 {
        return 0;
    }
    let max128 = u128::from(max);
    let raw = (max128 * u128::from(percent.min(100)) + 50) / 100;
    raw.min(max128) as u64
}

/// Scans `/sys/class/drm` to map display connector names (e.g. `"DP-1"`) to Linux I2C bus indices
/// (e.g. `7` for `/dev/i2c-7`).
#[must_use]
pub fn discover_connector_i2c_buses() -> BTreeMap<String, u32> {
    discover_connector_i2c_buses_in(Path::new(SYSFS_DRM_ROOT))
}

/// Deterministic helper scanning `drm_root` (`card*-<connector>/ddc/i2c-*`,
/// `card*-<connector>/ddc` symlink -> `.../i2c-*`, and `card*-<connector>/i2c-*`) to map DRM
/// connector names to I2C bus numbers without stalling on unrelated SMBus/GPU adapters.
#[must_use]
pub fn discover_connector_i2c_buses_in(drm_root: &Path) -> BTreeMap<String, u32> {
    let Ok(read_dir) = fs::read_dir(drm_root) else {
        return BTreeMap::new();
    };

    let mut candidates: Vec<(u32, String, PathBuf)> = read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let (card_idx, connector) = parse_drm_connector_dir_name(&name)?;
            Some((card_idx, connector, entry.path()))
        })
        .collect();

    // Deterministic ordering: lowest card index first, then connector name.
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut mapping = BTreeMap::new();
    for (_, connector, conn_dir) in candidates {
        if mapping.contains_key(&connector) {
            continue;
        }
        if let Some(bus) = find_connector_i2c_bus(&conn_dir) {
            mapping.insert(connector, bus);
        }
    }
    mapping
}

fn parse_drm_connector_dir_name(name: &str) -> Option<(u32, String)> {
    let rest = name.strip_prefix("card")?;
    let (card_digits, connector) = rest.split_once('-')?;
    if card_digits.is_empty()
        || !card_digits.bytes().all(|b| b.is_ascii_digit())
        || connector.is_empty()
    {
        return None;
    }
    let card_idx = card_digits.parse::<u32>().ok()?;
    Some((card_idx, connector.to_owned()))
}

fn parse_i2c_bus_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("i2c-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn find_i2c_bus_in_dir(dir: &Path) -> Option<u32> {
    let read_dir = fs::read_dir(dir).ok()?;
    read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| parse_i2c_bus_name(entry.file_name().to_str()?))
        .min()
}

fn find_connector_i2c_bus(conn_dir: &Path) -> Option<u32> {
    // 1. Prefer `<conn_dir>/ddc`: either a symlink to `.../i2c-<N>` (real Linux DRM sysfs) or a
    //    directory containing `i2c-<N>` / `i2c-dev/i2c-<N>`.
    let ddc_path = conn_dir.join("ddc");
    if let Ok(target) = fs::read_link(&ddc_path)
        && let Some(bus) = target
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(parse_i2c_bus_name)
    {
        return Some(bus);
    }
    if ddc_path.is_dir() {
        if let Some(bus) = find_i2c_bus_in_dir(&ddc_path) {
            return Some(bus);
        }
        if let Some(bus) = find_i2c_bus_in_dir(&ddc_path.join("i2c-dev")) {
            return Some(bus);
        }
    }

    // 2. Fallback: `<conn_dir>/i2c-*` or `<conn_dir>/i2c-dev/i2c-*`.
    if let Some(bus) = find_i2c_bus_in_dir(conn_dir) {
        return Some(bus);
    }
    find_i2c_bus_in_dir(&conn_dir.join("i2c-dev"))
}

/// Diagnostic summary of Linux `/dev/i2c-*` character device accessibility for DDC/CI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct I2cDeviceAccess {
    /// Total number of `/dev/i2c-*` device nodes discovered.
    pub device_count: usize,
    /// Number of `/dev/i2c-*` device nodes readable and writable by the current user.
    pub accessible_count: usize,
    /// Actionable remediation hint when `/dev/i2c-*` nodes exist but cannot be opened read/write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Probes `/dev/i2c-*` read/write permissions for diagnostics (e.g. `kylverctl doctor`).
#[must_use]
pub fn probe_i2c_access() -> I2cDeviceAccess {
    probe_i2c_access_in(Path::new(DEV_ROOT))
}

/// Deterministic helper probing `i2c-*` device permissions inside `dev_root`.
#[must_use]
pub fn probe_i2c_access_in(dev_root: &Path) -> I2cDeviceAccess {
    let Ok(entries) = fs::read_dir(dev_root) else {
        return I2cDeviceAccess::default();
    };
    let mut device_count = 0usize;
    let mut accessible_count = 0usize;
    for entry in entries.filter_map(Result::ok) {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if parse_i2c_bus_name(&name).is_none() {
            continue;
        }
        device_count += 1;
        if fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(entry.path())
            .is_ok()
        {
            accessible_count += 1;
        }
    }
    let hint = if device_count > 0 && accessible_count == 0 {
        Some(
            "no accessible /dev/i2c-* devices; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`) and load the `i2c-dev` kernel module".to_owned(),
        )
    } else {
        None
    };
    I2cDeviceAccess {
        device_count,
        accessible_count,
        hint,
    }
}

/// Single DDC/CI-capable display entry parsed from `ddcutil detect --terse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdcDetectedDisplay {
    /// 1-based display index reported by `ddcutil`.
    pub display_number: u32,
    /// Linux I2C bus number parsed from `/dev/i2c-<bus>`.
    pub bus: u32,
    /// Normalized DRM connector name (e.g. `"DP-1"` stripped from `"card0-DP-1"`), if reported.
    pub connector: Option<String>,
    /// EDID 3-letter manufacturer identifier (first field of `Monitor:`), if present.
    pub manufacturer: Option<String>,
    /// EDID monitor model name (second field of `Monitor:`), if present.
    pub model: Option<String>,
    /// EDID monitor serial number (third field of `Monitor:`), if present.
    pub serial: Option<String>,
}

/// Parses `ddcutil --terse getvcp 10` stdout (e.g. `VCP 10 C 65 100`) into a brightness
/// percentage (`0..=100`).
#[must_use]
pub fn parse_ddcutil_getvcp_terse(output: &str) -> Option<u32> {
    for line in output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 5 {
            continue;
        }
        if !tokens[0].eq_ignore_ascii_case("VCP") {
            continue;
        }
        let feature = tokens[1]
            .strip_prefix("0x")
            .or_else(|| tokens[1].strip_prefix("0X"))
            .unwrap_or(tokens[1]);
        if !feature.eq_ignore_ascii_case(DDC_VCP_BRIGHTNESS) {
            continue;
        }
        if !tokens[2].eq_ignore_ascii_case("C") {
            continue;
        }
        let Ok(cur) = tokens[3].parse::<u64>() else {
            continue;
        };
        let Ok(max) = tokens[4].parse::<u64>() else {
            continue;
        };
        if max == 0 {
            return None;
        }
        let pct = ((cur as f64 / max as f64) * 100.0).round();
        return Some(pct.clamp(0.0, 100.0) as u32);
    }
    None
}

/// Parses `ddcutil detect --terse` stdout into [`DdcDetectedDisplay`] records, skipping invalid or
/// phantom displays.
#[must_use]
pub fn parse_ddcutil_detect_terse(output: &str) -> Vec<DdcDetectedDisplay> {
    struct PartialDisplay {
        display_number: u32,
        bus: Option<u32>,
        connector: Option<String>,
        manufacturer: Option<String>,
        model: Option<String>,
        serial: Option<String>,
    }

    let mut displays = Vec::new();
    let mut current: Option<PartialDisplay> = None;

    let flush = |slot: &mut Option<PartialDisplay>, out: &mut Vec<DdcDetectedDisplay>| {
        if let Some(p) = slot.take()
            && let Some(bus) = p.bus
        {
            out.push(DdcDetectedDisplay {
                display_number: p.display_number,
                bus,
                connector: p.connector,
                manufacturer: p.manufacturer,
                model: p.model,
                serial: p.serial,
            });
        }
    };

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        if !is_indented {
            flush(&mut current, &mut displays);
            if let Some(rest) = trimmed.strip_prefix("Display ")
                && let Ok(num) = rest.trim().parse::<u32>()
            {
                current = Some(PartialDisplay {
                    display_number: num,
                    bus: None,
                    connector: None,
                    manufacturer: None,
                    model: None,
                    serial: None,
                });
            }
            continue;
        }

        let Some(active) = current.as_mut() else {
            continue;
        };

        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key_norm = key.trim().to_ascii_lowercase();
        let val = value.trim();
        match key_norm.as_str() {
            "i2c bus" => {
                let bus_name = val.rsplit('/').next().unwrap_or(val);
                if let Some(bus) = parse_i2c_bus_name(bus_name) {
                    active.bus = Some(bus);
                }
            }
            "drm connector" => {
                if !val.is_empty() {
                    let normalized = parse_drm_connector_dir_name(val)
                        .map_or_else(|| val.to_owned(), |(_, conn)| conn);
                    active.connector = Some(normalized);
                }
            }
            "monitor" => {
                let mut parts = val.splitn(3, ':');
                let mfg = parts.next().map(str::trim).filter(|s| !s.is_empty());
                let model = parts.next().map(str::trim).filter(|s| !s.is_empty());
                let serial = parts.next().map(str::trim).filter(|s| !s.is_empty());
                active.manufacturer = mfg.map(str::to_owned);
                active.model = model.map(str::to_owned);
                active.serial = serial.map(str::to_owned);
            }
            _ => {}
        }
    }

    flush(&mut current, &mut displays);
    displays
}

/// Matches an [`OutputDescriptor`] against `ddcutil detect --terse` entries using connector name
/// first, then EDID serial, then EDID model.
#[must_use]
pub fn match_detected_display_bus(
    output: &OutputDescriptor,
    detected: &[DdcDetectedDisplay],
) -> Option<u32> {
    // 1. Exact DRM connector name match.
    if !output.connector.trim().is_empty()
        && let Some(found) = detected.iter().find(|d| {
            d.connector
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(output.connector.trim()))
        })
    {
        return Some(found.bus);
    }

    // 2. Non-empty EDID serial match (tie-breaking with model if available).
    let out_serial = output.serial.trim();
    if !out_serial.is_empty() {
        let serial_matches: Vec<&DdcDetectedDisplay> = detected
            .iter()
            .filter(|d| {
                d.serial
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(out_serial))
            })
            .collect();
        if serial_matches.len() == 1 {
            return Some(serial_matches[0].bus);
        }
        let out_model = output.model.trim();
        if !out_model.is_empty()
            && let Some(found) = serial_matches.iter().find(|d| {
                d.model
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(out_model))
            })
        {
            return Some(found.bus);
        }
        if let Some(first) = serial_matches.first() {
            return Some(first.bus);
        }
    }

    // 3. Non-empty EDID model match (exact first, then case-insensitive containment).
    let out_model = output.model.trim();
    if !out_model.is_empty() {
        if let Some(found) = detected.iter().find(|d| {
            d.model
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(out_model))
        }) {
            return Some(found.bus);
        }
        let out_model_lower = out_model.to_ascii_lowercase();
        if let Some(found) = detected.iter().find(|d| {
            d.model.as_deref().is_some_and(|m| {
                let m_low = m.to_ascii_lowercase();
                m_low.contains(&out_model_lower) || out_model_lower.contains(&m_low)
            })
        }) {
            return Some(found.bus);
        }
    }

    None
}

/// Boxed asynchronous future returned by [`DdcTransport`] operations.
pub type DdcFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by [`DdcTransport`] implementations.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DdcError {
    /// `ddcutil` is not installed or unavailable in this environment.
    #[error("ddcutil unavailable: {0}")]
    ToolUnavailable(String),
    /// Current user lacks read/write permissions on `/dev/i2c-*` (e.g. not in `i2c` group).
    #[error("i2c permission denied: {0}")]
    PermissionDenied(String),
    /// Subprocess exceeded its bounded timeout.
    #[error("ddcutil timed out after {timeout_ms}ms on i2c bus {bus}")]
    Timeout {
        /// I2C bus index (`0` for `detect`).
        bus: u32,
        /// Configured timeout in milliseconds.
        timeout_ms: u64,
    },
    /// `ddcutil` exited with an error or returned unparseable output.
    #[error("ddcutil command failed: {0}")]
    CommandFailed(String),
}

impl DdcError {
    /// Returns `true` when this error indicates persistent host unavailability (missing `ddcutil`
    /// binary or missing `/dev/i2c-*` group permissions) rather than a transient bus error.
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(self, Self::ToolUnavailable(_) | Self::PermissionDenied(_))
    }
}

/// Asynchronous DDC/CI brightness transport abstraction.
pub trait DdcTransport: Send + Sync {
    /// Reads current brightness percentage (`0..=100`, VCP `0x10`) from I2C `bus`.
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>>;

    /// Sets brightness percentage (`1..=100`, VCP `0x10`) on I2C `bus`.
    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>>;

    /// Discovers DDC/CI-capable displays via `ddcutil detect --terse`.
    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>>;
}

/// Production [`DdcTransport`] backed by asynchronous `ddcutil` invocations with bounded timeouts
/// and single-shot actionable diagnostics on missing binary or `i2c` group permissions.
#[derive(Debug)]
pub struct DdcutilTransport {
    program: OsString,
    timeout: Duration,
    warned_unavailable: AtomicBool,
}

impl Default for DdcutilTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl DdcutilTransport {
    /// Creates a [`DdcutilTransport`] invoking `ddcutil` from `PATH` with
    /// [`DEFAULT_DDCUTIL_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            program: OsString::from(DDCUTIL_PROGRAM),
            timeout: DEFAULT_DDCUTIL_TIMEOUT,
            warned_unavailable: AtomicBool::new(false),
        }
    }

    /// Creates a [`DdcutilTransport`] with an explicit executable path and bounded timeout.
    #[must_use]
    pub fn with_program(program: impl Into<OsString>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            timeout,
            warned_unavailable: AtomicBool::new(false),
        }
    }

    fn warn_once(&self, hint: &str) {
        if !self.warned_unavailable.swap(true, Ordering::AcqRel) {
            tracing::warn!(hint, "DDC/CI external monitor brightness unavailable");
        }
    }

    async fn run_command(&self, bus: u32, args: &[String]) -> Result<String, DdcError> {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.warn_once(
                    "install `ddcutil` and join the `i2c` group (`sudo usermod -aG i2c $USER`) to enable external monitor brightness control",
                );
                return Err(DdcError::ToolUnavailable(err.to_string()));
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                self.warn_once(
                    "insufficient permissions to execute `ddcutil` or access `/dev/i2c-*`; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`)",
                );
                return Err(DdcError::PermissionDenied(err.to_string()));
            }
            Err(err) => {
                return Err(DdcError::CommandFailed(format!(
                    "failed to spawn ddcutil: {err}"
                )));
            }
        };

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let mut stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stdout_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });
        let mut stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr_pipe {
                let _ = pipe.read_to_end(&mut buf).await;
            }
            buf
        });

        let wait_and_drain = async {
            let status = child.wait().await?;
            let stdout_bytes = (&mut stdout_task).await.unwrap_or_default();
            let stderr_bytes = (&mut stderr_task).await.unwrap_or_default();
            Ok::<_, std::io::Error>((status, stdout_bytes, stderr_bytes))
        };

        let (status, stdout_bytes, stderr_bytes) =
            match tokio::time::timeout(self.timeout, wait_and_drain).await {
                Ok(Ok(res)) => res,
                Ok(Err(err)) => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(DdcError::CommandFailed(format!(
                        "failed waiting for ddcutil: {err}"
                    )));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    let timeout_ms = u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX);
                    return Err(DdcError::Timeout { bus, timeout_ms });
                }
            };

        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        if !status.success() {
            let combined_lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
            if combined_lower.contains("permission denied")
                || combined_lower.contains("eacces")
                || combined_lower.contains("no permission")
                || (combined_lower.contains("/dev/i2c") && combined_lower.contains("denied"))
            {
                self.warn_once(
                    "insufficient `/dev/i2c-*` permissions for DDC/CI; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`) and re-login",
                );
                return Err(DdcError::PermissionDenied(stderr.trim().to_owned()));
            }
            let detail = if stderr.trim().is_empty() {
                stdout.trim().to_owned()
            } else {
                stderr.trim().to_owned()
            };
            return Err(DdcError::CommandFailed(format!(
                "ddcutil exited with {status}: {detail}"
            )));
        }

        Ok(stdout)
    }
}

impl DdcTransport for DdcutilTransport {
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async move {
            let args = vec![
                "--bus".to_owned(),
                bus.to_string(),
                "--sleep-multiplier".to_owned(),
                DDCUTIL_SLEEP_MULTIPLIER.to_owned(),
                "--terse".to_owned(),
                "getvcp".to_owned(),
                DDC_VCP_BRIGHTNESS.to_owned(),
            ];
            let stdout = self.run_command(bus, &args).await?;
            parse_ddcutil_getvcp_terse(&stdout).ok_or_else(|| {
                DdcError::CommandFailed(format!(
                    "unparseable ddcutil getvcp output on bus {bus}: {}",
                    stdout.trim()
                ))
            })
        })
    }

    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async move {
            let clamped = percent.clamp(1, 100);
            let args = vec![
                "--bus".to_owned(),
                bus.to_string(),
                "--sleep-multiplier".to_owned(),
                DDCUTIL_SLEEP_MULTIPLIER.to_owned(),
                "--terse".to_owned(),
                "setvcp".to_owned(),
                DDC_VCP_BRIGHTNESS.to_owned(),
                clamped.to_string(),
            ];
            let _ = self.run_command(bus, &args).await?;
            Ok(())
        })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async move {
            let args = vec!["detect".to_owned(), "--terse".to_owned()];
            let stdout = self.run_command(0, &args).await?;
            Ok(parse_ddcutil_detect_terse(&stdout))
        })
    }
}

/// Offline no-op transport that never spawns subprocesses.
#[derive(Debug, Default)]
struct OfflineDdcTransport;

impl DdcTransport for OfflineDdcTransport {
    fn get_brightness(&self, _bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async { Err(DdcError::ToolUnavailable("offline mode".to_owned())) })
    }

    fn set_brightness(&self, _bus: u32, _percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async { Err(DdcError::ToolUnavailable("offline mode".to_owned())) })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Deterministic in-memory [`DdcTransport`] for unit and integration tests.
///
/// Tracks all `get_brightness` / `set_brightness` calls, optional simulated I2C latency, per-bus
/// maximum concurrency (to assert at most one in-flight command per bus), and injectable errors.
#[derive(Debug, Default)]
pub struct InMemoryDdcTransport {
    state: Mutex<InMemoryDdcState>,
}

#[derive(Debug, Default)]
struct InMemoryDdcState {
    buses: BTreeMap<u32, u32>,
    detected: Vec<DdcDetectedDisplay>,
    get_calls: Vec<u32>,
    set_calls: Vec<(u32, u32)>,
    get_delay: Duration,
    set_delay: Duration,
    detect_delay: Duration,
    active_per_bus: BTreeMap<u32, usize>,
    max_concurrent_per_bus: BTreeMap<u32, usize>,
    forced_error: Option<DdcError>,
}

impl InMemoryDdcTransport {
    /// Creates an empty [`InMemoryDdcTransport`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds an I2C `bus` with an initial brightness `percent` (`0..=100`).
    #[must_use]
    pub fn with_bus(self, bus: u32, percent: u32) -> Self {
        self.set_bus_value(bus, percent);
        self
    }

    /// Configures fallback `ddcutil detect --terse` entries returned by [`Self::detect_displays`].
    #[must_use]
    pub fn with_detected(self, detected: Vec<DdcDetectedDisplay>) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detected = detected;
        self
    }

    /// Configures artificial latency applied to each [`Self::set_brightness`] call.
    #[must_use]
    pub fn with_set_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_delay = delay;
        self
    }

    /// Configures artificial latency applied to each [`Self::get_brightness`] call.
    #[must_use]
    pub fn with_get_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_delay = delay;
        self
    }

    /// Configures artificial latency applied to each [`Self::detect_displays`] call.
    #[must_use]
    pub fn with_detect_delay(self, delay: Duration) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detect_delay = delay;
        self
    }

    /// Forces every transport method to fail with `error`.
    #[must_use]
    pub fn with_error(self, error: DdcError) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forced_error = Some(error);
        self
    }

    /// Sets or updates the simulated brightness reading for `bus` directly (useful to simulate a
    /// stale or externally changed hardware register).
    pub fn set_bus_value(&self, bus: u32, percent: u32) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .buses
            .insert(bus, percent.min(100));
    }

    /// Returns the current simulated brightness stored for `bus`, if any.
    #[must_use]
    pub fn brightness_for_bus(&self, bus: u32) -> Option<u32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .buses
            .get(&bus)
            .copied()
    }

    /// Returns all recorded `(bus, percent)` write calls in execution order.
    #[must_use]
    pub fn set_calls(&self) -> Vec<(u32, u32)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_calls
            .clone()
    }

    /// Returns all recorded `bus` read calls in execution order.
    #[must_use]
    pub fn get_calls(&self) -> Vec<u32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_calls
            .clone()
    }

    /// Returns the highest simultaneous in-flight I2C command count (reads + writes) observed on
    /// `bus`.
    #[must_use]
    pub fn max_concurrent_for_bus(&self, bus: u32) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_concurrent_per_bus
            .get(&bus)
            .copied()
            .unwrap_or(0)
    }
}

impl DdcTransport for InMemoryDdcTransport {
    fn get_brightness(&self, bus: u32) -> DdcFuture<'_, Result<u32, DdcError>> {
        Box::pin(async move {
            let (delay, forced_error) = {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let active = guard.active_per_bus.entry(bus).or_insert(0);
                *active += 1;
                let current_active = *active;
                let peak = guard.max_concurrent_per_bus.entry(bus).or_insert(0);
                if current_active > *peak {
                    *peak = current_active;
                }
                guard.get_calls.push(bus);
                (guard.get_delay, guard.forced_error.clone())
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = guard.active_per_bus.get_mut(&bus) {
                *active = active.saturating_sub(1);
            }
            if let Some(err) = forced_error {
                return Err(err);
            }
            guard
                .buses
                .get(&bus)
                .copied()
                .ok_or_else(|| DdcError::CommandFailed(format!("no display on bus {bus}")))
        })
    }

    fn set_brightness(&self, bus: u32, percent: u32) -> DdcFuture<'_, Result<(), DdcError>> {
        Box::pin(async move {
            let clamped = percent.clamp(1, 100);
            let (delay, forced_error) = {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let active = guard.active_per_bus.entry(bus).or_insert(0);
                *active += 1;
                let current_active = *active;
                let peak = guard.max_concurrent_per_bus.entry(bus).or_insert(0);
                if current_active > *peak {
                    *peak = current_active;
                }
                (guard.set_delay, guard.forced_error.clone())
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(active) = guard.active_per_bus.get_mut(&bus) {
                *active = active.saturating_sub(1);
            }
            if let Some(err) = forced_error {
                return Err(err);
            }
            guard.set_calls.push((bus, clamped));
            guard.buses.insert(bus, clamped);
            Ok(())
        })
    }

    fn detect_displays(&self) -> DdcFuture<'_, Result<Vec<DdcDetectedDisplay>, DdcError>> {
        Box::pin(async move {
            let delay = {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .detect_delay
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(err) = guard.forced_error.clone() {
                return Err(err);
            }
            Ok(guard.detected.clone())
        })
    }
}

type BrightnessSubscriber = Arc<dyn Fn(&BTreeMap<String, DisplayBrightnessInfo>) + Send + Sync>;

struct ConnectorEntry {
    info: DisplayBrightnessInfo,
    last_refreshed: Option<Instant>,
    last_write_at: Option<Instant>,
}

struct BusWorker {
    tx: watch::Sender<Option<(u64, u32)>>,
    handle: tokio::task::JoinHandle<()>,
}

struct ServiceState {
    entries: BTreeMap<String, ConnectorEntry>,
    outputs: Vec<OutputDescriptor>,
    connector_set: BTreeSet<String>,
    pending_connector_set: Option<BTreeSet<String>>,
    discovery_task: Option<tokio::task::JoinHandle<()>>,
    discovered: bool,
    drm_root: PathBuf,
    backlight_root: PathBuf,
    transport: Arc<dyn DdcTransport>,
    cache_ttl: Duration,
    write_holdoff: Duration,
    write_debounce: Duration,
    offline: bool,
    runtime_handle: Option<tokio::runtime::Handle>,
    workers: BTreeMap<u32, BusWorker>,
    bus_locks: BTreeMap<u32, Arc<AsyncMutex<()>>>,
    in_flight_refreshes: BTreeSet<String>,
    refresh_tasks: Vec<tokio::task::JoinHandle<()>>,
    subscribers: Vec<BrightnessSubscriber>,
}

fn is_entry_stale(
    entry: &ConnectorEntry,
    now: Instant,
    cache_ttl: Duration,
    write_holdoff: Duration,
) -> bool {
    if matches!(entry.info.backend, BrightnessBackend::Unavailable) {
        return false;
    }
    if entry
        .last_write_at
        .is_some_and(|w| now.saturating_duration_since(w) < write_holdoff)
    {
        return false;
    }
    entry
        .last_refreshed
        .is_none_or(|t| now.saturating_duration_since(t) >= cache_ttl)
}

struct RefreshFlightGuard {
    inner: Arc<MonitorBrightnessServiceInner>,
    connectors: BTreeSet<String>,
}

impl RefreshFlightGuard {
    fn mark_done(&mut self, connector: &str) {
        if self.connectors.remove(connector) {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight_refreshes.remove(connector);
        }
    }
}

impl Drop for RefreshFlightGuard {
    fn drop(&mut self) {
        if self.connectors.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for conn in &self.connectors {
            guard.in_flight_refreshes.remove(conn);
        }
    }
}

struct MonitorBrightnessServiceInner {
    state: Mutex<ServiceState>,
    write_gen: AtomicU64,
    discovery_gen: AtomicU64,
    active: AtomicBool,
    stop_notify: Notify,
}

impl MonitorBrightnessServiceInner {
    fn snapshot(&self) -> BTreeMap<String, DisplayBrightnessInfo> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.info.clone()))
            .collect()
    }

    fn notify_subscribers(&self) {
        let (snap, listeners) = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snap: BTreeMap<String, DisplayBrightnessInfo> = guard
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.info.clone()))
                .collect();
            let listeners = guard.subscribers.clone();
            (snap, listeners)
        };
        for listener in listeners {
            listener(&snap);
        }
    }

    fn stop_all_workers(&self) {
        self.active.store(false, Ordering::Release);
        self.stop_notify.notify_waiters();
        let (workers, discovery_task, refresh_tasks) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.pending_connector_set = None;
            guard.bus_locks.clear();
            guard.in_flight_refreshes.clear();
            (
                std::mem::take(&mut guard.workers),
                guard.discovery_task.take(),
                std::mem::take(&mut guard.refresh_tasks),
            )
        };
        if let Some(task) = discovery_task {
            task.abort();
        }
        for task in refresh_tasks {
            task.abort();
        }
        for (_, worker) in workers {
            worker.handle.abort();
        }
    }

    fn bus_lock_locked(guard: &mut ServiceState, bus: u32) -> Arc<AsyncMutex<()>> {
        Arc::clone(
            guard
                .bus_locks
                .entry(bus)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    fn prune_unused_workers_locked(guard: &mut ServiceState) {
        let active_buses: BTreeSet<u32> = guard
            .entries
            .values()
            .filter_map(|entry| match entry.info.backend {
                BrightnessBackend::DdcCi { bus } => Some(bus),
                BrightnessBackend::Sysfs { .. } | BrightnessBackend::Unavailable => None,
            })
            .collect();
        let stale: Vec<u32> = guard
            .workers
            .keys()
            .copied()
            .filter(|bus| !active_buses.contains(bus))
            .collect();
        for bus in stale {
            if let Some(worker) = guard.workers.remove(&bus) {
                worker.handle.abort();
            }
        }
        guard.bus_locks.retain(|bus, _| active_buses.contains(bus));
    }
}

impl Drop for MonitorBrightnessServiceInner {
    fn drop(&mut self) {
        self.stop_all_workers();
    }
}

/// Asynchronous per-connector brightness service supporting internal sysfs backlights and
/// external DDC/CI displays with on-demand 30 s TTL caching (zero idle polling), 1.5 s post-write
/// readback holdoff, and per-bus coalesced writes (`150 ms` debounce, at most one in-flight
/// `ddcutil` command per I2C bus).
#[derive(Clone)]
pub struct MonitorBrightnessService {
    inner: Arc<MonitorBrightnessServiceInner>,
}

impl std::fmt::Debug for MonitorBrightnessService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("MonitorBrightnessService")
            .field("offline", &guard.offline)
            .field("connectors", &guard.entries.len())
            .field("active_workers", &guard.workers.len())
            .finish()
    }
}

impl Default for MonitorBrightnessService {
    fn default() -> Self {
        Self::offline()
    }
}

impl MonitorBrightnessService {
    /// Creates a hermetic offline [`MonitorBrightnessService`] that never probes `/sys/class/drm`,
    /// `/sys/class/backlight`, or spawns `ddcutil`.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(MonitorBrightnessServiceInner {
                state: Mutex::new(ServiceState {
                    entries: BTreeMap::new(),
                    outputs: Vec::new(),
                    connector_set: BTreeSet::new(),
                    pending_connector_set: None,
                    discovery_task: None,
                    discovered: false,
                    drm_root: PathBuf::new(),
                    backlight_root: PathBuf::new(),
                    transport: Arc::new(OfflineDdcTransport),
                    cache_ttl: DEFAULT_BRIGHTNESS_CACHE_TTL,
                    write_holdoff: DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
                    write_debounce: DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
                    offline: true,
                    runtime_handle: None,
                    workers: BTreeMap::new(),
                    bus_locks: BTreeMap::new(),
                    in_flight_refreshes: BTreeSet::new(),
                    refresh_tasks: Vec::new(),
                    subscribers: Vec::new(),
                }),
                write_gen: AtomicU64::new(0),
                discovery_gen: AtomicU64::new(0),
                active: AtomicBool::new(false),
                stop_notify: Notify::new(),
            }),
        }
    }

    /// Creates a live [`MonitorBrightnessService`] configured for `/sys/class/drm`,
    /// `/sys/class/backlight`, and [`DdcutilTransport`].
    #[must_use]
    pub fn live(runtime_handle: Option<tokio::runtime::Handle>) -> Self {
        Self::with_deps(
            PathBuf::from(SYSFS_DRM_ROOT),
            PathBuf::from(SYSFS_BACKLIGHT_ROOT),
            Arc::new(DdcutilTransport::new()),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
            runtime_handle,
        )
    }

    /// Creates a [`MonitorBrightnessService`] with explicit sysfs roots, [`DdcTransport`], cache
    /// timing, and optional Tokio runtime handle (ideal for deterministic tests).
    #[must_use]
    pub fn with_deps(
        drm_root: PathBuf,
        backlight_root: PathBuf,
        transport: Arc<dyn DdcTransport>,
        cache_ttl: Duration,
        write_holdoff: Duration,
        write_debounce: Duration,
        runtime_handle: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self {
            inner: Arc::new(MonitorBrightnessServiceInner {
                state: Mutex::new(ServiceState {
                    entries: BTreeMap::new(),
                    outputs: Vec::new(),
                    connector_set: BTreeSet::new(),
                    pending_connector_set: None,
                    discovery_task: None,
                    discovered: false,
                    drm_root,
                    backlight_root,
                    transport,
                    cache_ttl,
                    write_holdoff,
                    write_debounce,
                    offline: false,
                    runtime_handle,
                    workers: BTreeMap::new(),
                    bus_locks: BTreeMap::new(),
                    in_flight_refreshes: BTreeSet::new(),
                    refresh_tasks: Vec::new(),
                    subscribers: Vec::new(),
                }),
                write_gen: AtomicU64::new(0),
                discovery_gen: AtomicU64::new(0),
                active: AtomicBool::new(true),
                stop_notify: Notify::new(),
            }),
        }
    }

    /// Attaches a Tokio runtime handle used for background discovery and per-bus write workers.
    pub fn attach_runtime(&self, handle: tokio::runtime::Handle) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .runtime_handle = Some(handle);
    }

    /// Returns `true` if this service was created in hermetic offline mode.
    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .offline
    }

    /// Returns a cloned snapshot of all known per-connector brightness states.
    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, DisplayBrightnessInfo> {
        self.inner.snapshot()
    }

    /// Returns the cached [`DisplayBrightnessInfo`] for `connector`, if known.
    #[must_use]
    pub fn get_cached(&self, connector: &str) -> Option<DisplayBrightnessInfo> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(connector)
            .map(|entry| entry.info.clone())
    }

    /// Registers a listener invoked whenever the per-connector brightness map changes.
    pub fn subscribe(
        &self,
        listener: impl Fn(&BTreeMap<String, DisplayBrightnessInfo>) + Send + Sync + 'static,
    ) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .subscribers
            .push(Arc::new(listener));
    }

    /// Directly inserts or updates a connector's cached [`DisplayBrightnessInfo`] (useful for
    /// hermetic tests and previews) and notifies subscribers.
    pub fn set_connector_info(&self, info: DisplayBrightnessInfo) {
        let changed = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let connector = info.connector.clone();
            let prev = guard.entries.get(&connector).map(|e| &e.info);
            if prev == Some(&info) {
                false
            } else {
                guard.entries.insert(
                    connector,
                    ConnectorEntry {
                        info,
                        last_refreshed: Some(Instant::now()),
                        last_write_at: None,
                    },
                );
                true
            }
        };
        if changed {
            self.inner.notify_subscribers();
        }
    }

    /// Starts live monitor brightness management on `rt` and performs one-shot initial discovery
    /// for `initial_outputs` (if non-empty).
    ///
    /// Does **not** spawn an unconditional periodic polling loop: subsequent DDC/CI brightness
    /// reads happen on-demand via [`Self::on_outputs_changed`], [`Self::request_refresh_if_stale`],
    /// [`Self::request_connector_refresh_if_stale`], or explicit [`Self::refresh_all`] /
    /// [`Self::refresh_connector`] calls so idle sessions incur zero `ddcutil` subprocess overhead.
    ///
    /// If the service was initially created offline (default in [`crate::ServiceHub`]), starting
    /// upgrades its configuration to live `/sys/class/drm`, `/sys/class/backlight`, and
    /// [`DdcutilTransport`]. Services configured with explicit dependencies via [`Self::with_deps`]
    /// preserve their injected sysfs roots and transport.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        initial_outputs: Vec<OutputSummary>,
    ) -> tokio::task::JoinHandle<()> {
        {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline {
                guard.offline = false;
                guard.drm_root = PathBuf::from(SYSFS_DRM_ROOT);
                guard.backlight_root = PathBuf::from(SYSFS_BACKLIGHT_ROOT);
                guard.transport = Arc::new(DdcutilTransport::new());
            }
            guard.runtime_handle = Some(rt.clone());
        }
        self.inner.active.store(true, Ordering::Release);

        let service = self.clone();
        rt.spawn(async move {
            if initial_outputs.is_empty()
                || !running.load(Ordering::Acquire)
                || !service.inner.active.load(Ordering::Acquire)
            {
                return;
            }
            let stop_fut = service.inner.stop_notify.notified();
            tokio::pin!(stop_fut);
            stop_fut.as_mut().enable();
            if !running.load(Ordering::Acquire) || !service.inner.active.load(Ordering::Acquire) {
                return;
            }
            tokio::select! {
                _ = service.discover_and_refresh(&initial_outputs) => {}
                () = &mut stop_fut => {}
            }
        })
    }

    /// Marks cached brightness as stale for `connector` (or all tracked connectors when `None`)
    /// without performing any I/O or clearing active post-write holdoffs.
    ///
    /// Call this when displays power off (DPMS off / suspend) so the next wake or brightness UI
    /// query refreshes hardware brightness once on demand.
    pub fn invalidate_cache(&self, connector: Option<&str>) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match connector.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                if let Some(entry) = guard.entries.get_mut(name) {
                    entry.last_refreshed = None;
                }
            }
            None => {
                for entry in guard.entries.values_mut() {
                    entry.last_refreshed = None;
                }
            }
        }
    }

    /// Schedules a non-blocking background refresh for any tracked connectors whose cached
    /// brightness is stale (older than the configured cache TTL, outside post-write holdoff,
    /// backed by a controllable backend, and not already refreshing).
    ///
    /// Returns `true` if a refresh task was scheduled, or `false` when offline, inactive, all
    /// tracked entries are still fresh/in-holdoff, or a refresh is already in flight.
    #[must_use]
    pub fn request_refresh_if_stale(&self) -> bool {
        if !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let ttl = guard.cache_ttl;
        let holdoff = guard.write_holdoff;
        let stale: Vec<String> = guard
            .entries
            .iter()
            .filter(|(conn, entry)| {
                !guard.in_flight_refreshes.contains(*conn)
                    && is_entry_stale(entry, now, ttl, holdoff)
            })
            .map(|(conn, _)| conn.clone())
            .collect();
        if stale.is_empty() {
            return false;
        }
        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return false;
        };
        for conn in &stale {
            guard.in_flight_refreshes.insert(conn.clone());
        }
        self.spawn_refresh_connectors_locked(&mut guard, stale, rt);
        true
    }

    /// Schedules a non-blocking background refresh for a single `connector` if its cached
    /// brightness is stale (older than cache TTL, outside post-write holdoff, controllable, and
    /// not already refreshing).
    ///
    /// Returns `true` if a refresh task was scheduled, or `false` otherwise.
    #[must_use]
    pub fn request_connector_refresh_if_stale(&self, connector: &str) -> bool {
        let trimmed = connector.trim();
        if trimmed.is_empty() || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline
            || !self.inner.active.load(Ordering::Acquire)
            || guard.in_flight_refreshes.contains(trimmed)
        {
            return false;
        }
        let ttl = guard.cache_ttl;
        let holdoff = guard.write_holdoff;
        let Some(entry) = guard.entries.get(trimmed) else {
            return false;
        };
        if !is_entry_stale(entry, now, ttl, holdoff) {
            return false;
        }
        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return false;
        };
        let conn = trimmed.to_owned();
        guard.in_flight_refreshes.insert(conn.clone());
        self.spawn_refresh_connectors_locked(&mut guard, vec![conn], rt);
        true
    }

    fn spawn_refresh_connectors_locked(
        &self,
        guard: &mut ServiceState,
        connectors: Vec<String>,
        rt: tokio::runtime::Handle,
    ) {
        let flight_set: BTreeSet<String> = connectors.iter().cloned().collect();
        let service = self.clone();
        let handle = rt.spawn(async move {
            let mut flight = RefreshFlightGuard {
                inner: Arc::clone(&service.inner),
                connectors: flight_set,
            };
            for conn in connectors {
                if !service.inner.active.load(Ordering::Acquire) {
                    break;
                }
                let _ = service.refresh_connector(&conn, false).await;
                flight.mark_done(&conn);
            }
        });

        guard.refresh_tasks.retain(|h| !h.is_finished());
        guard.refresh_tasks.push(handle);
    }

    /// Stops all per-bus write workers, discovery tasks, and on-demand refresh tasks cleanly.
    pub fn stop(&self) {
        self.inner.stop_all_workers();
    }

    /// Notifies the service that `CompositorSnapshot.outputs` changed.
    ///
    /// When connectors are added or removed (and the service is active and not offline), triggers
    /// non-blocking asynchronous re-discovery on the attached Tokio runtime, aborting any stale
    /// in-flight discovery task so out-of-order completions can never overwrite newer topology.
    /// Returns `true` if connector membership changed and re-discovery was scheduled.
    pub fn on_outputs_changed(&self, outputs: &[OutputSummary]) -> bool {
        if !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let descriptors: Vec<OutputDescriptor> = outputs
            .iter()
            .filter(|o| !o.name.trim().is_empty())
            .map(OutputDescriptor::from)
            .collect();
        let next_set: BTreeSet<String> = descriptors.iter().map(|d| d.connector.clone()).collect();

        let prev_task = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline || !self.inner.active.load(Ordering::Acquire) {
                return false;
            }
            if guard.pending_connector_set.as_ref() == Some(&next_set) {
                guard.outputs = descriptors;
                return false;
            }
            if guard.pending_connector_set.is_none()
                && guard.discovered
                && guard.connector_set == next_set
            {
                guard.outputs = descriptors;
                return false;
            }
            guard.outputs = descriptors.clone();
            let Some(rt) = guard
                .runtime_handle
                .clone()
                .or_else(|| tokio::runtime::Handle::try_current().ok())
            else {
                return false;
            };
            let generation = self.inner.discovery_gen.fetch_add(1, Ordering::AcqRel) + 1;
            guard.pending_connector_set = Some(next_set);
            let prev = guard.discovery_task.take();
            let service = self.clone();
            let handle = rt.spawn(async move {
                let _ = service
                    .discover_and_refresh_descriptors_with_gen(&descriptors, generation)
                    .await;
            });
            guard.discovery_task = Some(handle);
            prev
        };

        if let Some(prev) = prev_task {
            prev.abort();
        }
        true
    }

    /// Discovers sysfs backlight and DDC/CI I2C bus bindings for `outputs` and refreshes any
    /// connectors whose cached value is missing or past TTL (while respecting the post-write
    /// holdoff window).
    pub async fn discover_and_refresh(
        &self,
        outputs: &[OutputSummary],
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let descriptors: Vec<OutputDescriptor> = outputs
            .iter()
            .filter(|o| !o.name.trim().is_empty())
            .map(OutputDescriptor::from)
            .collect();
        self.discover_and_refresh_descriptors(&descriptors).await
    }

    /// Descriptor-level helper backing [`Self::discover_and_refresh`].
    pub async fn discover_and_refresh_descriptors(
        &self,
        descriptors: &[OutputDescriptor],
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let next_set: BTreeSet<String> = descriptors.iter().map(|d| d.connector.clone()).collect();
        let (generation, prev_task) = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline || !self.inner.active.load(Ordering::Acquire) {
                return guard
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.info.clone()))
                    .collect();
            }
            let generation = self.inner.discovery_gen.fetch_add(1, Ordering::AcqRel) + 1;
            guard.pending_connector_set = Some(next_set);
            (generation, guard.discovery_task.take())
        };
        if let Some(prev) = prev_task {
            prev.abort();
        }
        self.discover_and_refresh_descriptors_with_gen(descriptors, generation)
            .await
    }

    async fn discover_and_refresh_descriptors_with_gen(
        &self,
        descriptors: &[OutputDescriptor],
        expected_gen: u64,
    ) -> BTreeMap<String, DisplayBrightnessInfo> {
        let (offline, drm_root, backlight_root, transport) = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                guard.offline,
                guard.drm_root.clone(),
                guard.backlight_root.clone(),
                Arc::clone(&guard.transport),
            )
        };

        if offline
            || !self.inner.active.load(Ordering::Acquire)
            || self.inner.discovery_gen.load(Ordering::Acquire) != expected_gen
        {
            return self.snapshot();
        }

        // 1. Fast synchronous DRM sysfs + backlight discovery (< 2 ms).
        let sysfs_i2c = discover_connector_i2c_buses_in(&drm_root);
        let sysfs_backlight = read_backlight_status_in(&backlight_root);

        let mut external_missing_bus = false;
        let mut initial_bindings: Vec<(OutputDescriptor, BrightnessBackend, Option<u32>)> =
            Vec::with_capacity(descriptors.len());

        for desc in descriptors {
            if desc.internal {
                if sysfs_backlight.available
                    && let Some(device) = sysfs_backlight.device.clone()
                {
                    initial_bindings.push((
                        desc.clone(),
                        BrightnessBackend::Sysfs { device },
                        Some(sysfs_backlight.percent),
                    ));
                } else if let Some(&bus) = sysfs_i2c.get(&desc.connector) {
                    initial_bindings.push((desc.clone(), BrightnessBackend::DdcCi { bus }, None));
                } else {
                    initial_bindings.push((desc.clone(), BrightnessBackend::Unavailable, None));
                }
            } else if let Some(&bus) = sysfs_i2c.get(&desc.connector) {
                initial_bindings.push((desc.clone(), BrightnessBackend::DdcCi { bus }, None));
            } else {
                external_missing_bus = true;
                initial_bindings.push((desc.clone(), BrightnessBackend::Unavailable, None));
            }
        }

        // 2. Fallback to `ddcutil detect --terse` only when at least one external display lacks a
        //    DRM sysfs `ddc`/`i2c-*` link (e.g. NVIDIA proprietary driver).
        if external_missing_bus {
            match transport.detect_displays().await {
                Ok(detected) => {
                    for (desc, backend, _) in &mut initial_bindings {
                        if !desc.internal
                            && matches!(backend, BrightnessBackend::Unavailable)
                            && let Some(bus) = match_detected_display_bus(desc, &detected)
                        {
                            *backend = BrightnessBackend::DdcCi { bus };
                        }
                    }
                }
                Err(err) => {
                    tracing::debug!(error = %err, "ddcutil detect fallback unavailable");
                }
            }
        }

        let now = Instant::now();
        let next_connectors: BTreeSet<String> =
            descriptors.iter().map(|d| d.connector.clone()).collect();
        let mut to_refresh_ddc: Vec<String> = Vec::new();
        let mut changed = false;

        let committed = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline
                || !self.inner.active.load(Ordering::Acquire)
                || self.inner.discovery_gen.load(Ordering::Acquire) != expected_gen
            {
                false
            } else {
                guard.outputs = descriptors.to_vec();
                guard.connector_set = next_connectors.clone();
                guard.pending_connector_set = None;
                guard.discovered = true;

                // Remove disconnected outputs.
                let removed: Vec<String> = guard
                    .entries
                    .keys()
                    .filter(|k| !next_connectors.contains(*k))
                    .cloned()
                    .collect();
                for key in removed {
                    guard.entries.remove(&key);
                    changed = true;
                }

                let holdoff = guard.write_holdoff;
                let ttl = guard.cache_ttl;

                for (desc, backend, sysfs_pct) in initial_bindings {
                    let conn = desc.connector;
                    match guard.entries.get_mut(&conn) {
                        Some(existing) => {
                            let in_holdoff = existing
                                .last_write_at
                                .is_some_and(|w| now.saturating_duration_since(w) < holdoff);
                            let backend_changed = existing.info.backend != backend;
                            if backend_changed {
                                existing.info.backend = backend.clone();
                                changed = true;
                            }
                            match backend {
                                BrightnessBackend::Sysfs { .. } => {
                                    if !in_holdoff && let Some(pct) = sysfs_pct {
                                        if !existing.info.available || existing.info.percent != pct
                                        {
                                            existing.info.available = true;
                                            existing.info.percent = pct;
                                            changed = true;
                                        }
                                        existing.last_refreshed = Some(now);
                                    }
                                }
                                BrightnessBackend::DdcCi { .. } => {
                                    let stale = existing
                                        .last_refreshed
                                        .is_none_or(|t| now.saturating_duration_since(t) >= ttl);
                                    if !in_holdoff && (backend_changed || stale) {
                                        to_refresh_ddc.push(conn);
                                    }
                                }
                                BrightnessBackend::Unavailable => {
                                    if existing.info.available || existing.info.percent != 100 {
                                        existing.info.available = false;
                                        existing.info.percent = 100;
                                        changed = true;
                                    }
                                    existing.last_refreshed = Some(now);
                                }
                            }
                        }
                        None => {
                            let entry = match backend {
                                BrightnessBackend::Sysfs { device } => ConnectorEntry {
                                    info: DisplayBrightnessInfo {
                                        connector: conn.clone(),
                                        available: true,
                                        percent: sysfs_pct.unwrap_or(100),
                                        backend: BrightnessBackend::Sysfs { device },
                                    },
                                    last_refreshed: Some(now),
                                    last_write_at: None,
                                },
                                BrightnessBackend::DdcCi { bus } => {
                                    to_refresh_ddc.push(conn.clone());
                                    ConnectorEntry {
                                        info: DisplayBrightnessInfo {
                                            connector: conn.clone(),
                                            available: false,
                                            percent: 100,
                                            backend: BrightnessBackend::DdcCi { bus },
                                        },
                                        last_refreshed: None,
                                        last_write_at: None,
                                    }
                                }
                                BrightnessBackend::Unavailable => ConnectorEntry {
                                    info: DisplayBrightnessInfo::unavailable(conn.clone()),
                                    last_refreshed: Some(now),
                                    last_write_at: None,
                                },
                            };
                            guard.entries.insert(conn, entry);
                            changed = true;
                        }
                    }
                }

                MonitorBrightnessServiceInner::prune_unused_workers_locked(&mut guard);
                true
            }
        };

        if !committed {
            return self.snapshot();
        }

        if changed {
            self.inner.notify_subscribers();
        }

        // 3. Perform initial/stale DDC/CI readbacks outside the mutex.
        for conn in to_refresh_ddc {
            if !self.inner.active.load(Ordering::Acquire)
                || self.inner.discovery_gen.load(Ordering::Acquire) != expected_gen
            {
                break;
            }
            let _ = self.refresh_connector(&conn, false).await;
        }

        self.snapshot()
    }

    /// Refreshes cached brightness for all tracked connectors (skipping connectors inside their
    /// 1.5 s post-write holdoff window, and skipping fresh entries within the 30 s TTL unless
    /// `force` is `true`).
    pub async fn refresh_all(&self, force: bool) -> BTreeMap<String, DisplayBrightnessInfo> {
        let connectors: Vec<String> = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline {
                return guard
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.info.clone()))
                    .collect();
            }
            guard.entries.keys().cloned().collect()
        };
        for connector in connectors {
            let _ = self.refresh_connector(&connector, force).await;
        }
        self.snapshot()
    }

    /// Refreshes brightness for a single `connector`, honoring the 1.5 s post-write readback
    /// holdoff and the 30 s cache TTL (unless `force` is `true`; write holdoff is ALWAYS honored
    /// so stale hardware readbacks never clobber an active slider drag).
    pub async fn refresh_connector(
        &self,
        connector: &str,
        force: bool,
    ) -> Option<DisplayBrightnessInfo> {
        enum RefreshPlan {
            Cached(DisplayBrightnessInfo),
            Sysfs {
                backlight_root: PathBuf,
                device: String,
            },
            DdcCi {
                bus: u32,
                transport: Arc<dyn DdcTransport>,
                bus_lock: Arc<AsyncMutex<()>>,
                started_at: Instant,
            },
        }

        let now = Instant::now();
        let plan = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let offline = guard.offline;
            let write_holdoff = guard.write_holdoff;
            let cache_ttl = guard.cache_ttl;
            let backlight_root = guard.backlight_root.clone();
            let transport = Arc::clone(&guard.transport);
            let entry = guard.entries.get(connector)?;
            if offline {
                return Some(entry.info.clone());
            }
            if entry
                .last_write_at
                .is_some_and(|w| now.saturating_duration_since(w) < write_holdoff)
            {
                return Some(entry.info.clone());
            }
            if !force
                && entry
                    .last_refreshed
                    .is_some_and(|t| now.saturating_duration_since(t) < cache_ttl)
            {
                return Some(entry.info.clone());
            }
            match &entry.info.backend {
                BrightnessBackend::Sysfs { device } => RefreshPlan::Sysfs {
                    backlight_root,
                    device: device.clone(),
                },
                BrightnessBackend::DdcCi { bus } => {
                    let bus = *bus;
                    let bus_lock = MonitorBrightnessServiceInner::bus_lock_locked(&mut guard, bus);
                    RefreshPlan::DdcCi {
                        bus,
                        transport,
                        bus_lock,
                        started_at: now,
                    }
                }
                BrightnessBackend::Unavailable => RefreshPlan::Cached(entry.info.clone()),
            }
        };

        match plan {
            RefreshPlan::Cached(info) => Some(info),
            RefreshPlan::Sysfs {
                backlight_root,
                device,
            } => {
                let dev_dir = backlight_root.join(&device);
                let raw = read_raw_brightness(&dev_dir);
                let done_at = Instant::now();
                let (result, changed) = {
                    let mut guard = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let holdoff = guard.write_holdoff;
                    let entry = guard.entries.get_mut(connector)?;
                    if entry
                        .last_write_at
                        .is_some_and(|w| done_at.saturating_duration_since(w) < holdoff)
                    {
                        return Some(entry.info.clone());
                    }
                    let mut changed = false;
                    if let Some((cur, max)) = raw {
                        let pct = raw_to_percent(cur, max);
                        if !entry.info.available || entry.info.percent != pct {
                            entry.info.available = true;
                            entry.info.percent = pct;
                            changed = true;
                        }
                    } else if entry.info.available {
                        entry.info.available = false;
                        entry.info.percent = 100;
                        changed = true;
                    }
                    entry.last_refreshed = Some(done_at);
                    (entry.info.clone(), changed)
                };
                if changed {
                    self.inner.notify_subscribers();
                }
                Some(result)
            }
            RefreshPlan::DdcCi {
                bus,
                transport,
                bus_lock,
                started_at,
            } => {
                let _bus_guard = bus_lock.lock().await;

                // Re-check write holdoff, cache TTL, & connector binding after acquiring the
                // per-bus I2C lock so refreshes queued behind a write or another refresh skip
                // without touching I2C.
                {
                    let guard = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let entry = guard.entries.get(connector)?;
                    let recheck_at = Instant::now();
                    if guard.offline
                        || !self.inner.active.load(Ordering::Acquire)
                        || entry.info.backend != (BrightnessBackend::DdcCi { bus })
                        || entry.last_write_at.is_some_and(|w| {
                            w >= started_at
                                || recheck_at.saturating_duration_since(w) < guard.write_holdoff
                        })
                        || (!force
                            && entry.last_refreshed.is_some_and(|t| {
                                t >= started_at
                                    || recheck_at.saturating_duration_since(t) < guard.cache_ttl
                            }))
                    {
                        return Some(entry.info.clone());
                    }
                }

                let read_result = transport.get_brightness(bus).await;

                let done_at = Instant::now();
                let (result, changed) = {
                    let mut guard = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let holdoff = guard.write_holdoff;
                    let entry = guard.entries.get_mut(connector)?;
                    // Discard readback if a write started while `get_brightness` was in flight or
                    // within the post-write holdoff window.
                    if entry.last_write_at.is_some_and(|w| {
                        w >= started_at || done_at.saturating_duration_since(w) < holdoff
                    }) {
                        return Some(entry.info.clone());
                    }
                    let mut changed = false;
                    let mut prune_workers = false;
                    match read_result {
                        Ok(pct) => {
                            let clamped = pct.min(100);
                            if !entry.info.available || entry.info.percent != clamped {
                                entry.info.available = true;
                                entry.info.percent = clamped;
                                changed = true;
                            }
                            entry.last_refreshed = Some(done_at);
                        }
                        Err(err) if err.is_unavailable() => {
                            if entry.info.available
                                || entry.info.backend != BrightnessBackend::Unavailable
                            {
                                entry.info.available = false;
                                entry.info.percent = 100;
                                entry.info.backend = BrightnessBackend::Unavailable;
                                changed = true;
                            }
                            entry.last_refreshed = Some(done_at);
                            prune_workers = true;
                        }
                        Err(err) => {
                            tracing::debug!(
                                connector,
                                bus,
                                error = %err,
                                "transient DDC/CI brightness read failure"
                            );
                            entry.last_refreshed = Some(done_at);
                        }
                    }
                    let info = entry.info.clone();
                    if prune_workers {
                        MonitorBrightnessServiceInner::prune_unused_workers_locked(&mut guard);
                    }
                    (info, changed)
                };
                drop(_bus_guard);
                if changed {
                    self.inner.notify_subscribers();
                }
                Some(result)
            }
        }
    }

    /// Sets brightness for `connector` to `percent` (clamped to `1..=100`).
    ///
    /// - For [`BrightnessBackend::Sysfs`], writes synchronously to sysfs (with `brightnessctl`
    ///   fallback on the live sysfs root) and updates the cache + 1.5 s holdoff.
    /// - For [`BrightnessBackend::DdcCi`], updates the cached brightness optimistically, sets the
    ///   1.5 s post-write holdoff immediately, and dispatches the latest value to the per-bus
    ///   coalesced `tokio::sync::watch` worker (150 ms debounce, at most one in-flight `ddcutil`
    ///   command per bus).
    ///
    /// # Errors
    /// Returns an error if `connector` is unknown, its backend is [`BrightnessBackend::Unavailable`],
    /// or a sysfs write fails.
    pub fn set_brightness(
        &self,
        connector: &str,
        percent: u32,
    ) -> Result<DisplayBrightnessInfo, String> {
        let clamped = percent.clamp(1, 100);
        let now = Instant::now();

        enum WritePlan {
            Sysfs {
                backlight_root: PathBuf,
                device: String,
            },
            DdcCi {
                optimistic: DisplayBrightnessInfo,
            },
        }

        let plan = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let backlight_root = guard.backlight_root.clone();
            let Some(entry) = guard.entries.get_mut(connector) else {
                return Err(format!(
                    "brightness control unavailable for unknown connector `{connector}`"
                ));
            };
            match &entry.info.backend {
                BrightnessBackend::Sysfs { device } => WritePlan::Sysfs {
                    backlight_root,
                    device: device.clone(),
                },
                BrightnessBackend::DdcCi { bus } => {
                    let bus = *bus;
                    entry.info.available = true;
                    entry.info.percent = clamped;
                    entry.last_write_at = Some(now);
                    entry.last_refreshed = Some(now);
                    let optimistic = entry.info.clone();

                    let next_gen = self.inner.write_gen.fetch_add(1, Ordering::AcqRel) + 1;
                    Self::enqueue_bus_write_locked(&self.inner, &mut guard, bus, next_gen, clamped);

                    WritePlan::DdcCi { optimistic }
                }
                BrightnessBackend::Unavailable => {
                    return Err(format!(
                        "brightness control unavailable for connector `{connector}`"
                    ));
                }
            }
        };

        match plan {
            WritePlan::Sysfs {
                backlight_root,
                device,
            } => {
                let dev_dir = backlight_root.join(&device);
                let status =
                    set_backlight_device_percent_in(&backlight_root, &device, &dev_dir, clamped)?;
                let updated = {
                    let mut guard = self
                        .inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = guard.entries.get_mut(connector) {
                        entry.info.available = status.available;
                        entry.info.percent = status.percent;
                        entry.last_write_at = Some(Instant::now());
                        entry.last_refreshed = Some(Instant::now());
                        entry.info.clone()
                    } else {
                        DisplayBrightnessInfo {
                            connector: connector.to_owned(),
                            available: status.available,
                            percent: status.percent,
                            backend: BrightnessBackend::Sysfs { device },
                        }
                    }
                };
                self.inner.notify_subscribers();
                Ok(updated)
            }
            WritePlan::DdcCi { optimistic } => {
                self.inner.notify_subscribers();
                Ok(optimistic)
            }
        }
    }

    /// Adjusts brightness for `connector` relatively by `delta_percent` (clamped to `1..=100`).
    ///
    /// # Errors
    /// Returns an error if `connector` has no available brightness backend or updating fails.
    pub fn adjust_brightness(
        &self,
        connector: &str,
        delta_percent: i32,
    ) -> Result<DisplayBrightnessInfo, String> {
        let current = self.get_cached(connector).ok_or_else(|| {
            format!("brightness control unavailable for unknown connector `{connector}`")
        })?;
        if !current.available && matches!(current.backend, BrightnessBackend::Unavailable) {
            return Err(format!(
                "brightness control unavailable for connector `{connector}`"
            ));
        }
        let next = i32::try_from(current.percent)
            .unwrap_or(100)
            .saturating_add(delta_percent)
            .clamp(1, 100);
        self.set_brightness(connector, u32::try_from(next).unwrap_or(1))
    }

    fn enqueue_bus_write_locked(
        inner: &Arc<MonitorBrightnessServiceInner>,
        guard: &mut ServiceState,
        bus: u32,
        generation: u64,
        percent: u32,
    ) {
        if let Some(worker) = guard.workers.get(&bus)
            && !worker.handle.is_finished()
        {
            let _ = worker.tx.send(Some((generation, percent)));
            return;
        }

        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            tracing::warn!(
                bus,
                percent,
                "cannot spawn DDC/CI write worker without a Tokio runtime handle"
            );
            return;
        };

        let (tx, mut rx) = watch::channel(Some((generation, percent)));
        let transport = Arc::clone(&guard.transport);
        let debounce = guard.write_debounce;
        let bus_lock = MonitorBrightnessServiceInner::bus_lock_locked(guard, bus);
        let weak_inner: Weak<MonitorBrightnessServiceInner> = Arc::downgrade(inner);

        let handle = rt.spawn(async move {
            let mut has_initial = true;
            loop {
                if !has_initial && rx.changed().await.is_err() {
                    break;
                }
                has_initial = false;

                let _ = *rx.borrow_and_update();
                if !debounce.is_zero() {
                    let sleep = tokio::time::sleep(debounce);
                    tokio::pin!(sleep);
                    loop {
                        tokio::select! {
                            () = &mut sleep => {
                                break;
                            }
                            res = rx.changed() => {
                                if res.is_err() {
                                    return;
                                }
                                let _ = *rx.borrow_and_update();
                                sleep.as_mut().reset(tokio::time::Instant::now() + debounce);
                            }
                        }
                    }
                }

                // Serialize all DDC/CI reads and writes on the same physical I2C bus and coalesce
                // any slider updates that arrived while waiting on an in-flight read.
                let _bus_guard = bus_lock.lock().await;
                let pending = *rx.borrow_and_update();
                let Some((_gen, target_percent)) = pending else {
                    continue;
                };

                let write_res = transport.set_brightness(bus, target_percent).await;

                let Some(service_inner) = weak_inner.upgrade() else {
                    drop(_bus_guard);
                    break;
                };

                let now = Instant::now();
                let mut notify = false;
                {
                    let mut st = service_inner
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match write_res {
                        Ok(()) => {
                            for entry in st.entries.values_mut() {
                                if entry.info.backend == (BrightnessBackend::DdcCi { bus }) {
                                    entry.last_write_at = Some(now);
                                    entry.last_refreshed = Some(now);
                                }
                            }
                        }
                        Err(err) if err.is_unavailable() => {
                            for entry in st.entries.values_mut() {
                                if entry.info.backend == (BrightnessBackend::DdcCi { bus }) {
                                    entry.info.available = false;
                                    entry.info.percent = 100;
                                    entry.info.backend = BrightnessBackend::Unavailable;
                                    entry.last_refreshed = Some(now);
                                    notify = true;
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                bus,
                                percent = target_percent,
                                error = %err,
                                "DDC/CI brightness write failed"
                            );
                        }
                    }
                }
                drop(_bus_guard);
                if notify {
                    service_inner.notify_subscribers();
                    break;
                }
            }
        });

        guard.workers.insert(bus, BusWorker { tx, handle });
    }

    /// Returns all currently tracked connectors as deterministic [`MonitorBrightnessEntry`]
    /// records ordered by connector name.
    #[must_use]
    pub fn entries(&self) -> Vec<MonitorBrightnessEntry> {
        self.snapshot()
            .into_values()
            .map(MonitorBrightnessEntry::from)
            .collect()
    }

    /// Sets brightness (`1..=100`) for `output_name`, preserving internal backlight behavior when
    /// `output_name` is `None` (preferring an internal sysfs connector or the first available
    /// connector) and dispatching external outputs through the cached DDC/CI backend.
    ///
    /// # Errors
    /// Returns an error message if no suitable backlight or DDC/CI monitor is available or
    /// updating fails.
    pub fn set_monitor_brightness(
        &self,
        output_name: Option<&str>,
        percent: u32,
    ) -> Result<MonitorBrightnessEntry, String> {
        let clamped = percent.clamp(1, 100);
        if let Some(name) = output_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self
                .set_brightness(name, clamped)
                .map(MonitorBrightnessEntry::from);
        }

        let snap = self.snapshot();
        if let Some(internal) = snap
            .values()
            .find(|info| info.available && matches!(info.backend, BrightnessBackend::Sysfs { .. }))
        {
            return self
                .set_brightness(&internal.connector, clamped)
                .map(MonitorBrightnessEntry::from);
        }
        if let Some(first_avail) = snap.values().find(|info| info.available) {
            return self
                .set_brightness(&first_avail.connector, clamped)
                .map(MonitorBrightnessEntry::from);
        }

        let (offline, backlight_root) = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.offline, guard.backlight_root.clone())
        };
        if offline {
            return Err("no backlight device available in offline mode".to_owned());
        }
        let status = set_backlight_percent_in(&backlight_root, clamped)?;
        Ok(backlight_status_to_entry(None, status))
    }
}

/// Injectable external-monitor DDC/CI brightness provider used by
/// [`read_all_monitor_brightness_in`] and [`set_monitor_brightness_in`] so unit tests can verify
/// per-monitor dispatch deterministically without spawning `ddcutil` or touching `/sys`.
pub trait DdcBrightnessProvider {
    /// Queries current DDC/CI brightness (`VCP 0x10`) for an external output hint.
    ///
    /// Returns `Some((bus, percent))` when the monitor supports DDC/CI, or `None` when
    /// unavailable.
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)>;

    /// Sets DDC/CI brightness (`1..=100`, `VCP 0x10`) for the external monitor identified by
    /// `output_name`, returning the bound Linux I2C bus index on success.
    ///
    /// # Errors
    /// Returns an error message if no DDC/CI display matches `output_name` or the write fails.
    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String>;
}

impl DdcBrightnessProvider for MonitorBrightnessService {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
        let info = self
            .get_cached(output.effective_connector())
            .or_else(|| self.get_cached(output.effective_output_name()))?;
        match info.backend {
            BrightnessBackend::DdcCi { bus } if info.available => {
                Some((bus, info.percent.min(100)))
            }
            BrightnessBackend::DdcCi { .. }
            | BrightnessBackend::Sysfs { .. }
            | BrightnessBackend::Unavailable => None,
        }
    }

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
        let info = self.get_cached(output_name).ok_or_else(|| {
            format!("DDC/CI brightness unavailable for unknown connector `{output_name}`")
        })?;
        match info.backend {
            BrightnessBackend::DdcCi { .. } => {
                let updated = self.set_brightness(output_name, percent.clamp(1, 100))?;
                match updated.backend {
                    BrightnessBackend::DdcCi { bus } => Ok(bus),
                    BrightnessBackend::Sysfs { .. } => Err(format!(
                        "connector `{output_name}` is bound to sysfs backlight, not DDC/CI"
                    )),
                    BrightnessBackend::Unavailable => Err(format!(
                        "DDC/CI brightness unavailable for connector `{output_name}`"
                    )),
                }
            }
            BrightnessBackend::Sysfs { .. } => Err(format!(
                "connector `{output_name}` is bound to sysfs backlight, not DDC/CI"
            )),
            BrightnessBackend::Unavailable => Err(format!(
                "DDC/CI brightness unavailable for connector `{output_name}`"
            )),
        }
    }
}

#[derive(Debug, Default)]
struct DebounceSlot {
    last_dispatched_at: Option<Instant>,
    pending_percent: Option<u32>,
}

/// Per-output write debouncer coalescing rapid brightness slider drags into bounded hardware
/// writes (default window: [`DEFAULT_MONITOR_WRITE_DEBOUNCE`] = `250 ms`).
#[derive(Debug)]
pub struct DdcWriteDebouncer {
    window: Duration,
    slots: Mutex<BTreeMap<String, DebounceSlot>>,
}

impl Default for DdcWriteDebouncer {
    fn default() -> Self {
        Self::with_default_window()
    }
}

impl DdcWriteDebouncer {
    /// Creates a [`DdcWriteDebouncer`] with an explicit coalescing `window`.
    #[must_use]
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    /// Creates a [`DdcWriteDebouncer`] using [`DEFAULT_MONITOR_WRITE_DEBOUNCE`] (`250 ms`).
    #[must_use]
    pub fn with_default_window() -> Self {
        Self::new(DEFAULT_MONITOR_WRITE_DEBOUNCE)
    }

    /// Records a slider update for `output` at timestamp `now` (clamped to `1..=100`).
    ///
    /// Returns `Some(clamped)` immediately when no write occurred within the debounce window;
    /// otherwise stores `clamped` as the latest pending value and returns `None` until the window
    /// expires.
    #[must_use]
    pub fn record_at(&self, output: &str, percent: u32, now: Instant) -> Option<u32> {
        let clamped = percent.clamp(1, 100);
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = guard.entry(output.to_owned()).or_default();
        let ready = slot
            .last_dispatched_at
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        if ready {
            slot.last_dispatched_at = Some(now);
            slot.pending_percent = None;
            Some(clamped)
        } else {
            slot.pending_percent = Some(clamped);
            None
        }
    }

    /// Flushes and returns the latest coalesced target for `output` once `now` has passed the
    /// debounce window since the previous dispatch.
    #[must_use]
    pub fn take_pending_ready_at(&self, output: &str, now: Instant) -> Option<u32> {
        let mut guard = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = guard.get_mut(output)?;
        let pending = slot.pending_percent?;
        let ready = slot
            .last_dispatched_at
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        if ready {
            slot.last_dispatched_at = Some(now);
            slot.pending_percent = None;
            Some(pending)
        } else {
            None
        }
    }

    /// Returns the currently buffered pending brightness value for `output`, if any.
    #[must_use]
    pub fn pending_value(&self, output: &str) -> Option<u32> {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(output)
            .and_then(|slot| slot.pending_percent)
    }

    /// Returns the configured debounce window duration.
    #[must_use]
    pub const fn window(&self) -> Duration {
        self.window
    }
}

struct LiveDdcBrightnessProvider;

impl LiveDdcBrightnessProvider {
    fn run_bounded<T: Send + 'static>(
        f: impl FnOnce(DdcutilTransport) -> DdcFuture<'static, Result<T, DdcError>> + Send + 'static,
    ) -> Result<T, String> {
        let handle = std::thread::Builder::new()
            .name("kylver-ddc-sync".to_owned())
            .spawn(move || -> Result<T, String> {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| format!("failed to initialize DDC/CI runtime: {err}"))?;
                let transport = DdcutilTransport::new();
                rt.block_on(f(transport)).map_err(|err| err.to_string())
            })
            .map_err(|err| format!("failed to spawn DDC/CI worker thread: {err}"))?;

        handle
            .join()
            .map_err(|_| "DDC/CI worker thread panicked".to_owned())?
    }

    fn resolve_bus_for_descriptor(descriptor: &OutputDescriptor) -> Option<u32> {
        let sysfs_buses = discover_connector_i2c_buses();
        if let Some(&bus) = sysfs_buses.get(&descriptor.connector) {
            return Some(bus);
        }
        let desc = descriptor.clone();
        Self::run_bounded(move |transport| {
            Box::pin(async move {
                let detected = transport.detect_displays().await?;
                match_detected_display_bus(&desc, &detected).ok_or_else(|| {
                    DdcError::CommandFailed(format!(
                        "no DDC/CI display matched connector `{}`",
                        desc.connector
                    ))
                })
            })
        })
        .ok()
    }
}

impl DdcBrightnessProvider for LiveDdcBrightnessProvider {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
        let descriptor = output.to_descriptor();
        let bus = Self::resolve_bus_for_descriptor(&descriptor)?;
        let percent = Self::run_bounded(move |transport| {
            Box::pin(async move { transport.get_brightness(bus).await })
        })
        .ok()?;
        Some((bus, percent.min(100)))
    }

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
        let clamped = percent.clamp(1, 100);
        let descriptor = OutputDescriptor {
            connector: output_name.to_owned(),
            internal: false,
            ..OutputDescriptor::default()
        };
        let bus = Self::resolve_bus_for_descriptor(&descriptor).ok_or_else(|| {
            format!("no DDC/CI monitor found for external output `{output_name}`")
        })?;
        Self::run_bounded(move |transport| {
            Box::pin(async move { transport.set_brightness(bus, clamped).await })
        })?;
        Ok(bus)
    }
}

fn backlight_status_to_entry(
    output_name: Option<&str>,
    status: BacklightStatus,
) -> MonitorBrightnessEntry {
    let device = status.device;
    let backend = match (status.available, device.clone()) {
        (true, Some(dev)) => BrightnessBackend::Sysfs { device: dev },
        _ => BrightnessBackend::Unavailable,
    };
    let resolved_name = output_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| device.clone())
        .unwrap_or_else(|| "internal".to_owned());
    MonitorBrightnessEntry {
        output_name: resolved_name,
        backend,
        available: status.available,
        percent: status.percent,
        device,
    }
}

/// Reads per-monitor brightness across all supplied `outputs`, mapping internal panels
/// (`eDP-*`/`LVDS-*`/`DSI-*` or `is_internal == true`) to `/sys/class/backlight/*` and external
/// outputs to the DDC/CI backend.
#[must_use]
pub fn read_all_monitor_brightness(
    outputs: &[OutputBrightnessHint],
) -> Vec<MonitorBrightnessEntry> {
    let provider = LiveDdcBrightnessProvider;
    read_all_monitor_brightness_in(outputs, Path::new(SYSFS_BACKLIGHT_ROOT), &provider)
}

/// Deterministic helper reading per-monitor brightness across `outputs` using an explicit
/// `backlight_root` and injectable [`DdcBrightnessProvider`].
#[must_use]
pub fn read_all_monitor_brightness_in(
    outputs: &[OutputBrightnessHint],
    backlight_root: &Path,
    ddc_provider: &dyn DdcBrightnessProvider,
) -> Vec<MonitorBrightnessEntry> {
    let sysfs = read_backlight_status_in(backlight_root);
    let mut entries = Vec::with_capacity(outputs.len());

    for hint in outputs {
        let output_name = hint.effective_output_name().to_owned();
        if hint.is_internal_panel() {
            if sysfs.available {
                entries.push(backlight_status_to_entry(Some(&output_name), sysfs.clone()));
            } else if let Some((bus, pct)) = ddc_provider.read_external(hint) {
                entries.push(MonitorBrightnessEntry {
                    output_name,
                    backend: BrightnessBackend::DdcCi { bus },
                    available: true,
                    percent: pct.min(100),
                    device: Some(format!("i2c-{bus}")),
                });
            } else {
                entries.push(MonitorBrightnessEntry {
                    output_name,
                    backend: BrightnessBackend::Unavailable,
                    available: false,
                    percent: 100,
                    device: None,
                });
            }
        } else if let Some((bus, pct)) = ddc_provider.read_external(hint) {
            entries.push(MonitorBrightnessEntry {
                output_name,
                backend: BrightnessBackend::DdcCi { bus },
                available: true,
                percent: pct.min(100),
                device: Some(format!("i2c-{bus}")),
            });
        } else {
            entries.push(MonitorBrightnessEntry {
                output_name,
                backend: BrightnessBackend::Unavailable,
                available: false,
                percent: 100,
                device: None,
            });
        }
    }

    entries
}

/// Sets brightness (`1..=100`) for `output_name`, preserving [`set_backlight_percent`] behavior
/// when `output_name` is `None` or matches an internal panel (`eDP-*`/`LVDS-*`/`DSI-*`), and
/// dispatching external outputs through DDC/CI.
///
/// # Errors
/// Returns an error message if no backlight or DDC/CI device is available for `output_name` or
/// writing fails.
pub fn set_monitor_brightness(
    output_name: Option<&str>,
    percent: u32,
) -> Result<MonitorBrightnessEntry, String> {
    let provider = LiveDdcBrightnessProvider;
    set_monitor_brightness_in(
        Path::new(SYSFS_BACKLIGHT_ROOT),
        &provider,
        output_name,
        percent,
    )
}

/// Deterministic helper setting brightness (`1..=100`) for `output_name` against an explicit
/// `backlight_root` and injectable [`DdcBrightnessProvider`].
///
/// # Errors
/// Returns an error message if no backlight or DDC/CI device matches `output_name` or writing
/// fails.
pub fn set_monitor_brightness_in(
    backlight_root: &Path,
    ddc_provider: &dyn DdcBrightnessProvider,
    output_name: Option<&str>,
    percent: u32,
) -> Result<MonitorBrightnessEntry, String> {
    let clamped = percent.clamp(1, 100);
    let target = output_name.map(str::trim).filter(|s| !s.is_empty());

    match target {
        None => {
            let status = set_backlight_percent_in(backlight_root, clamped)?;
            Ok(backlight_status_to_entry(None, status))
        }
        Some(name) if is_internal_connector(name) => {
            let status = set_backlight_percent_in(backlight_root, clamped)?;
            Ok(backlight_status_to_entry(Some(name), status))
        }
        Some(name) => {
            let bus = ddc_provider.write_external(name, clamped)?;
            Ok(MonitorBrightnessEntry {
                output_name: name.to_owned(),
                backend: BrightnessBackend::DdcCi { bus },
                available: true,
                percent: clamped,
                device: Some(format!("i2c-{bus}")),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    use super::*;

    fn sample_output(name: &str, internal: bool) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 60_000,
            scale_120: 120,
            internal,
            ..OutputSummary::default()
        }
    }

    #[test]
    fn reads_backlight_status_from_mock_sysfs() {
        let tmp = TempDir::new().expect("tempdir");
        let bl = tmp.path().join("intel_backlight");
        fs::create_dir_all(&bl).expect("mkdir");
        fs::write(bl.join("brightness"), "600\n").expect("write brightness");
        fs::write(bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        let status = read_backlight_status_in(tmp.path());
        assert!(status.available);
        assert_eq!(status.percent, 60);
        assert_eq!(status.device.as_deref(), Some("intel_backlight"));
    }

    #[test]
    fn reports_unavailable_when_backlight_dir_is_empty() {
        let tmp = TempDir::new().expect("tempdir");
        let status = read_backlight_status_in(tmp.path());
        assert!(!status.available);
        assert_eq!(status.percent, 100);
        assert!(status.device.is_none());
    }

    #[test]
    fn discovers_drm_sysfs_connector_i2c_buses_from_ddc_dir_symlink_and_direct_child() {
        let tmp = TempDir::new().expect("tempdir");

        // 1. Nested `card0-DP-1/ddc/i2c-7` directory layout.
        fs::create_dir_all(tmp.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");

        // 2. Real Linux symlink layout `card0-HDMI-A-1/ddc -> ../../i2c-9`.
        let hdmi_dir = tmp.path().join("card0-HDMI-A-1");
        fs::create_dir_all(&hdmi_dir).expect("mkdir HDMI-A-1");
        symlink("../../i2c-9", hdmi_dir.join("ddc")).expect("symlink ddc");

        // 3. Direct child fallback `card1-DP-2/i2c-12`.
        fs::create_dir_all(tmp.path().join("card1-DP-2/i2c-12")).expect("mkdir DP-2");

        // 4. Unrelated DRM entries that must be ignored.
        fs::create_dir_all(tmp.path().join("card0/i2c-0")).expect("mkdir card0");
        fs::create_dir_all(tmp.path().join("renderD128/i2c-1")).expect("mkdir renderD128");
        fs::create_dir_all(tmp.path().join("card0-eDP-1")).expect("mkdir eDP-1");

        let buses = discover_connector_i2c_buses_in(tmp.path());
        assert_eq!(buses.get("DP-1"), Some(&7));
        assert_eq!(buses.get("HDMI-A-1"), Some(&9));
        assert_eq!(buses.get("DP-2"), Some(&12));
        assert!(!buses.contains_key("eDP-1"));
        assert_eq!(buses.len(), 3);
    }

    #[test]
    fn parses_ddcutil_getvcp_terse_output() {
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 65 100\n"), Some(65));
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 325 500"), Some(65));
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 0 100"), Some(0));
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 100 100"), Some(100));
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 150 100"), Some(100));
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 C 50 0"), None);
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 12 C 65 100"), None);
        assert_eq!(parse_ddcutil_getvcp_terse("VCP 10 SNC x01"), None);
        assert_eq!(parse_ddcutil_getvcp_terse(""), None);
    }

    #[test]
    fn parses_ddcutil_detect_terse_and_matches_by_connector_serial_and_model() {
        let sample = "\
Display 1
   I2C bus:             /dev/i2c-7
   DRM connector:       card0-DP-1
   Monitor:             DEL:DELL U2723QE:SER12345

Invalid display
   I2C bus:             /dev/i2c-3
   DRM connector:       card0-eDP-1
   Monitor:             AUO::

Display 2
   I2C bus:             /dev/i2c-11
   Monitor:             GSM:LG ULTRAGEAR:LG998877
";
        let detected = parse_ddcutil_detect_terse(sample);
        assert_eq!(detected.len(), 2);
        assert_eq!(detected[0].display_number, 1);
        assert_eq!(detected[0].bus, 7);
        assert_eq!(detected[0].connector.as_deref(), Some("DP-1"));
        assert_eq!(detected[0].manufacturer.as_deref(), Some("DEL"));
        assert_eq!(detected[0].model.as_deref(), Some("DELL U2723QE"));
        assert_eq!(detected[0].serial.as_deref(), Some("SER12345"));

        assert_eq!(detected[1].display_number, 2);
        assert_eq!(detected[1].bus, 11);
        assert_eq!(detected[1].connector, None);
        assert_eq!(detected[1].model.as_deref(), Some("LG ULTRAGEAR"));
        assert_eq!(detected[1].serial.as_deref(), Some("LG998877"));

        let by_conn = OutputDescriptor {
            connector: "DP-1".to_owned(),
            ..OutputDescriptor::default()
        };
        assert_eq!(match_detected_display_bus(&by_conn, &detected), Some(7));

        let by_serial = OutputDescriptor {
            connector: "HDMI-A-1".to_owned(),
            serial: "LG998877".to_owned(),
            ..OutputDescriptor::default()
        };
        assert_eq!(match_detected_display_bus(&by_serial, &detected), Some(11));

        let by_model = OutputDescriptor {
            connector: "HDMI-A-2".to_owned(),
            model: "LG ULTRAGEAR".to_owned(),
            ..OutputDescriptor::default()
        };
        assert_eq!(match_detected_display_bus(&by_model, &detected), Some(11));
    }

    #[tokio::test]
    async fn coalesces_twenty_rapid_writes_into_at_most_two_transport_calls() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 80)
                .with_set_delay(Duration::from_millis(15)),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
            Some(tokio::runtime::Handle::current()),
        );

        let snap = service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;
        assert_eq!(
            snap.get("DP-1"),
            Some(&DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: true,
                percent: 80,
                backend: BrightnessBackend::DdcCi { bus: 7 },
            })
        );

        // Simulate rapid slider drag: 20 consecutive writes from 78% down to 40%.
        for step in 0..20u32 {
            let target = 78 - step * 2;
            let optimistic = service
                .set_brightness("DP-1", target)
                .expect("set brightness");
            assert_eq!(optimistic.percent, target);
        }

        // Optimistic UI reflects the final 40% immediately.
        assert_eq!(
            service.get_cached("DP-1").map(|info| info.percent),
            Some(40)
        );

        // Wait past the 150ms debounce + 15ms transport latency.
        tokio::time::sleep(Duration::from_millis(260)).await;

        let calls = transport.set_calls();
        assert!(
            !calls.is_empty() && calls.len() <= 2,
            "expected 1..=2 coalesced I2C writes, got {calls:?}"
        );
        assert_eq!(calls.last(), Some(&(7, 40)));
        assert_eq!(transport.brightness_for_bus(7), Some(40));
        assert!(
            transport.max_concurrent_for_bus(7) <= 1,
            "at most 1 in-flight write per bus allowed"
        );
        service.stop();
    }

    #[tokio::test]
    async fn write_holdoff_suppresses_stale_readback_until_window_expires() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 80));
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            Duration::from_secs(30),
            Duration::from_millis(250),
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );

        let _ = service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;
        assert_eq!(transport.get_calls().len(), 1);

        // Write 35%, then immediately inject a stale hardware value (80%) and force refresh.
        let updated = service.set_brightness("DP-1", 35).expect("set brightness");
        assert_eq!(updated.percent, 35);
        transport.set_bus_value(7, 80);

        let during_holdoff = service
            .refresh_connector("DP-1", true)
            .await
            .expect("cached entry");
        assert_eq!(
            during_holdoff.percent, 35,
            "write holdoff must preserve optimistic brightness"
        );
        assert_eq!(
            transport.get_calls().len(),
            1,
            "readback must be suppressed during write holdoff"
        );

        // Wait for debounce write + holdoff expiry, then simulate an external OSD change to 55%.
        tokio::time::sleep(Duration::from_millis(320)).await;
        transport.set_bus_value(7, 55);

        let after_holdoff = service
            .refresh_connector("DP-1", true)
            .await
            .expect("refreshed entry");
        assert_eq!(after_holdoff.percent, 55);
        assert_eq!(transport.get_calls().len(), 2);
        service.stop();
    }

    #[tokio::test]
    async fn degrades_gracefully_to_unavailable_when_ddcutil_is_absent() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let missing_transport = Arc::new(DdcutilTransport::with_program(
            "/nonexistent/kylver-missing-ddcutil-binary",
            Duration::from_secs(1),
        ));
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            missing_transport,
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
            Some(tokio::runtime::Handle::current()),
        );

        let snap = service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;
        assert_eq!(
            snap.get("DP-1"),
            Some(&DisplayBrightnessInfo {
                connector: "DP-1".to_owned(),
                available: false,
                percent: 100,
                backend: BrightnessBackend::Unavailable,
            })
        );
        assert!(service.set_brightness("DP-1", 50).is_err());
        service.stop();
    }

    #[tokio::test]
    async fn discovers_mixed_internal_sysfs_and_external_ddc_fallback_and_handles_unplug() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");

        let intel_bl = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel_bl).expect("mkdir backlight");
        fs::write(intel_bl.join("brightness"), "700\n").expect("write brightness");
        fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        // No sysfs ddc symlink for HDMI-A-1 -> resolved via `ddcutil detect --terse` fallback.
        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(9, 62)
                .with_detected(vec![DdcDetectedDisplay {
                    display_number: 1,
                    bus: 9,
                    connector: None,
                    manufacturer: Some("DEL".to_owned()),
                    model: Some("U2723QE".to_owned()),
                    serial: Some("ABC987".to_owned()),
                }]),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport,
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );

        let mut ext = sample_output("HDMI-A-1", false);
        ext.model = "U2723QE".to_owned();
        ext.serial = "ABC987".to_owned();
        let internal = sample_output("eDP-1", true);

        let snap = service.discover_and_refresh(&[internal.clone(), ext]).await;
        assert_eq!(
            snap.get("eDP-1"),
            Some(&DisplayBrightnessInfo {
                connector: "eDP-1".to_owned(),
                available: true,
                percent: 70,
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
            })
        );
        assert_eq!(
            snap.get("HDMI-A-1"),
            Some(&DisplayBrightnessInfo {
                connector: "HDMI-A-1".to_owned(),
                available: true,
                percent: 62,
                backend: BrightnessBackend::DdcCi { bus: 9 },
            })
        );

        // Adjusting internal panel writes directly to mock sysfs.
        let set_internal = service.set_brightness("eDP-1", 45).expect("set eDP-1");
        assert_eq!(set_internal.percent, 45);
        assert_eq!(
            fs::read_to_string(intel_bl.join("brightness"))
                .expect("read sysfs")
                .trim(),
            "450"
        );

        // Unplugging HDMI-A-1 removes it cleanly.
        let after_unplug = service.discover_and_refresh(&[internal]).await;
        assert!(after_unplug.contains_key("eDP-1"));
        assert!(!after_unplug.contains_key("HDMI-A-1"));
        service.stop();
    }

    #[test]
    fn offline_service_is_hermetic_and_never_probes_host() {
        let service = MonitorBrightnessService::offline();
        assert!(service.is_offline());
        assert!(service.snapshot().is_empty());
        assert!(!service.on_outputs_changed(&[sample_output("DP-1", false)]));
        assert!(service.snapshot().is_empty());
    }

    #[tokio::test]
    async fn coalesces_writes_arriving_while_previous_i2c_write_is_in_flight() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 90)
                .with_set_delay(Duration::from_millis(80)),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );
        let _ = service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;

        // First write starts executing after 20ms debounce and remains in flight for 80ms.
        let _ = service.set_brightness("DP-1", 80).expect("write 80");
        tokio::time::sleep(Duration::from_millis(45)).await;

        // Burst 19 more writes while the first I2C command is still in flight.
        for step in 1..20u32 {
            let pct = 80 - step * 2;
            let _ = service.set_brightness("DP-1", pct).expect("burst write");
        }

        tokio::time::sleep(Duration::from_millis(220)).await;

        let calls = transport.set_calls();
        assert_eq!(calls, vec![(7, 80), (7, 42)]);
        assert_eq!(transport.max_concurrent_for_bus(7), 1);
        service.stop();
    }

    #[tokio::test]
    async fn degrades_gracefully_on_i2c_permission_denied_and_honors_cache_ttl() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        // Permission denied degrades cleanly to Unavailable.
        let denied_transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 50)
                .with_error(DdcError::PermissionDenied("EACCES /dev/i2c-7".to_owned())),
        );
        let denied_service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            denied_transport,
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );
        let snap = denied_service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;
        assert_eq!(
            snap.get("DP-1"),
            Some(&DisplayBrightnessInfo::unavailable("DP-1"))
        );
        denied_service.stop();

        // Non-forced refresh within 30s TTL serves from cache without calling transport again.
        let cached_transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 72));
        let cached_service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            cached_transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );
        let _ = cached_service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;
        assert_eq!(cached_transport.get_calls().len(), 1);
        cached_transport.set_bus_value(7, 33);

        let cached_read = cached_service
            .refresh_connector("DP-1", false)
            .await
            .expect("cached entry");
        assert_eq!(cached_read.percent, 72);
        assert_eq!(cached_transport.get_calls().len(), 1);
        cached_service.stop();
    }

    #[test]
    fn probes_mock_i2c_device_access() {
        let dev_dir = TempDir::new().expect("dev tempdir");
        fs::write(dev_dir.path().join("i2c-7"), b"").expect("create i2c-7");
        fs::write(dev_dir.path().join("null"), b"").expect("create null");

        let access = probe_i2c_access_in(dev_dir.path());
        assert_eq!(access.device_count, 1);
        assert_eq!(access.accessible_count, 1);
        assert!(access.hint.is_none());
    }

    #[tokio::test]
    async fn ddcutil_transport_kills_and_reaps_timed_out_child_cleanly() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("script tempdir");
        let script = dir.path().join("slow-ddcutil.sh");
        fs::write(&script, "#!/bin/sh\nexec sleep 10\n").expect("write script");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod script");

        let transport = DdcutilTransport::with_program(&script, Duration::from_millis(60));
        let started = Instant::now();
        let err = transport
            .get_brightness(7)
            .await
            .expect_err("slow ddcutil must time out");
        assert_eq!(
            err,
            DdcError::Timeout {
                bus: 7,
                timeout_ms: 60,
            }
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "timeout + kill + reap must complete promptly, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn stale_out_of_order_discovery_cannot_overwrite_newer_topology() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");

        let intel_bl = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel_bl).expect("mkdir backlight");
        fs::write(intel_bl.join("brightness"), "700\n").expect("write brightness");
        fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        // Slow fallback `detect_displays()` for HDMI-A-1 (no sysfs link).
        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(9, 55)
                .with_detect_delay(Duration::from_millis(140))
                .with_detected(vec![DdcDetectedDisplay {
                    display_number: 1,
                    bus: 9,
                    connector: Some("HDMI-A-1".to_owned()),
                    manufacturer: None,
                    model: None,
                    serial: None,
                }]),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport,
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );

        let ext = sample_output("HDMI-A-1", false);
        let internal = sample_output("eDP-1", true);

        // Start an older discovery directly so it enters the 140ms `detect_displays().await`
        // (cannot be aborted by `on_outputs_changed`, exercising the `discovery_gen` commit guard).
        let stale_service = service.clone();
        let stale_handle =
            tokio::spawn(async move { stale_service.discover_and_refresh(&[ext]).await });

        // Wait briefly so the older discovery is suspended inside `detect_displays().await`.
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Newer hotplug/unplug topology arrives via `on_outputs_changed` -> only eDP-1 remains.
        assert!(service.on_outputs_changed(&[internal]));

        // Wait for both the newer discovery and the stale discovery to complete.
        let _ = stale_handle.await.expect("stale task join");
        tokio::time::sleep(Duration::from_millis(40)).await;

        let snap = service.snapshot();
        assert!(
            snap.contains_key("eDP-1"),
            "newer topology connector eDP-1 must be present: {snap:?}"
        );
        assert!(
            !snap.contains_key("HDMI-A-1"),
            "stale out-of-order discovery must not overwrite newer topology: {snap:?}"
        );
        service.stop();
    }

    #[tokio::test]
    async fn overlapping_refresh_and_write_on_same_bus_never_exceeds_single_in_flight_command() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 80)
                .with_get_delay(Duration::from_millis(70))
                .with_set_delay(Duration::from_millis(70)),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(10),
            Some(tokio::runtime::Handle::current()),
        );
        let _ = service
            .discover_and_refresh(&[sample_output("DP-1", false)])
            .await;

        // Start a forced readback on bus 7 (holds bus lock for 70ms).
        let refresh_svc = service.clone();
        let refresh_task =
            tokio::spawn(async move { refresh_svc.refresh_connector("DP-1", true).await });

        // While the readback is in flight, enqueue writes on the same bus (debounce 10ms < 70ms).
        tokio::time::sleep(Duration::from_millis(15)).await;
        let _ = service.set_brightness("DP-1", 50).expect("set 50");
        let _ = service.set_brightness("DP-1", 40).expect("set 40");

        let _ = refresh_task.await.expect("refresh task join");
        tokio::time::sleep(Duration::from_millis(180)).await;

        assert_eq!(
            transport.max_concurrent_for_bus(7),
            1,
            "reads and writes on the same physical I2C bus must never overlap"
        );
        assert_eq!(transport.brightness_for_bus(7), Some(40));
        assert_eq!(
            service.get_cached("DP-1").map(|info| info.percent),
            Some(40)
        );
        service.stop();
    }

    #[tokio::test]
    async fn stop_interrupts_slow_initial_discovery_immediately_and_saturates_extreme_delta() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        // 1. Slow initial discovery is interrupted immediately on stop().
        let slow_transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 50)
                .with_get_delay(Duration::from_secs(5)),
        );
        let slow_service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            slow_transport,
            Duration::from_secs(30),
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );
        let running = Arc::new(AtomicBool::new(true));
        let slow_handle = slow_service.start(
            &tokio::runtime::Handle::current(),
            Arc::clone(&running),
            vec![sample_output("DP-1", false)],
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        let stop_started = Instant::now();
        slow_service.stop();
        tokio::time::timeout(Duration::from_millis(300), slow_handle)
            .await
            .expect("startup discovery must exit promptly on stop()")
            .expect("startup task join");
        assert!(stop_started.elapsed() < Duration::from_millis(300));

        // 2. Fast initial discovery completes and extreme adjust deltas saturate cleanly.
        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 50));
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport,
            Duration::from_secs(30),
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            Some(tokio::runtime::Handle::current()),
        );
        let handle = service.start(
            &tokio::runtime::Handle::current(),
            Arc::clone(&running),
            vec![sample_output("DP-1", false)],
        );
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("one-shot initial discovery must complete without polling forever")
            .expect("startup task join");
        assert_eq!(
            service
                .adjust_brightness("DP-1", i32::MAX)
                .expect("saturating +MAX")
                .percent,
            100
        );
        assert_eq!(
            service
                .adjust_brightness("DP-1", i32::MIN)
                .expect("saturating -MIN")
                .percent,
            1
        );
        service.stop();
    }

    #[tokio::test]
    async fn idle_service_does_not_poll_ddc_while_on_demand_queries_hotplug_and_wake_refresh_stale_entries()
     {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");
        fs::create_dir_all(drm_dir.path().join("card0-HDMI-A-1/ddc/i2c-9")).expect("mkdir HDMI");

        let transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 50)
                .with_bus(9, 44)
                .with_get_delay(Duration::from_millis(25)),
        );
        let cache_ttl = Duration::from_millis(45);
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            cache_ttl,
            Duration::from_millis(40),
            Duration::from_millis(10),
            Some(tokio::runtime::Handle::current()),
        );

        let running = Arc::new(AtomicBool::new(true));
        let start_handle = service.start(
            &tokio::runtime::Handle::current(),
            Arc::clone(&running),
            vec![sample_output("DP-1", false)],
        );
        tokio::time::timeout(Duration::from_secs(1), start_handle)
            .await
            .expect("initial discovery must finish")
            .expect("join initial discovery");

        assert_eq!(
            service.get_cached("DP-1").map(|info| info.percent),
            Some(50)
        );
        assert_eq!(transport.get_calls(), vec![7]);

        // Stay idle across 5x TTL: ZERO background DDC/CI polling reads may occur.
        tokio::time::sleep(cache_ttl * 5).await;
        assert_eq!(
            transport.get_calls(),
            vec![7],
            "idle MonitorBrightnessService must never poll ddcutil in the background"
        );

        // External OSD changed brightness to 82%; on-demand query refreshes once and deduplicates
        // concurrent requests while the refresh is in flight.
        transport.set_bus_value(7, 82);
        assert!(service.request_refresh_if_stale());
        assert!(
            !service.request_refresh_if_stale(),
            "duplicate refresh while in-flight must be coalesced"
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while service.get_cached("DP-1").map(|i| i.percent) != Some(82) && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(service.get_cached("DP-1").map(|i| i.percent), Some(82));
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // While fresh (within TTL), on-demand queries do not spawn any DDC/CI reads.
        transport.set_bus_value(7, 19);
        assert!(!service.request_refresh_if_stale());
        assert!(!service.request_connector_refresh_if_stale("DP-1"));
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // Simulating DPMS off (invalidate_cache) + wake refreshes immediately without waiting TTL.
        service.invalidate_cache(Some("DP-1"));
        transport.set_bus_value(7, 61);
        assert!(service.request_connector_refresh_if_stale("DP-1"));
        let wake_deadline = Instant::now() + Duration::from_secs(1);
        while service.get_cached("DP-1").map(|i| i.percent) != Some(61)
            && Instant::now() < wake_deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(service.get_cached("DP-1").map(|i| i.percent), Some(61));
        assert_eq!(transport.get_calls(), vec![7, 7, 7]);

        // Hotplugging HDMI-A-1 discovers and reads HDMI-A-1 while keeping fresh DP-1 cached.
        assert!(service.on_outputs_changed(&[
            sample_output("DP-1", false),
            sample_output("HDMI-A-1", false),
        ]));
        let hotplug_deadline = Instant::now() + Duration::from_secs(1);
        while service
            .get_cached("HDMI-A-1")
            .is_none_or(|i| !i.available || i.percent != 44)
            && Instant::now() < hotplug_deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(service.get_cached("HDMI-A-1").map(|i| i.percent), Some(44));
        assert_eq!(transport.get_calls(), vec![7, 7, 7, 9]);

        // Staying idle again across multiple TTLs incurs zero further reads.
        tokio::time::sleep(cache_ttl * 4).await;
        assert_eq!(transport.get_calls(), vec![7, 7, 7, 9]);

        service.stop();
    }

    #[tokio::test]
    async fn stop_aborts_in_flight_slow_on_demand_refresh_cleanly() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");

        let slow_transport = Arc::new(
            InMemoryDdcTransport::new()
                .with_bus(7, 88)
                .with_get_delay(Duration::from_millis(80)),
        );
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            slow_transport.clone(),
            Duration::from_millis(40),
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(10),
            Some(tokio::runtime::Handle::current()),
        );

        service.set_connector_info(DisplayBrightnessInfo {
            connector: "DP-1".to_owned(),
            available: true,
            percent: 50,
            backend: BrightnessBackend::DdcCi { bus: 7 },
        });
        service.invalidate_cache(Some("DP-1"));

        assert!(service.request_refresh_if_stale());
        assert!(
            !service.request_refresh_if_stale(),
            "duplicate request while slow refresh is in flight must coalesce"
        );
        {
            let guard = service
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(guard.refresh_tasks.len(), 1);
            assert!(guard.in_flight_refreshes.contains("DP-1"));
        }

        // Wait until the spawned refresh task has entered `get_brightness` and is suspended.
        let started_deadline = Instant::now() + Duration::from_secs(1);
        while slow_transport.get_calls().is_empty() && Instant::now() < started_deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            slow_transport.get_calls(),
            vec![7],
            "slow refresh must be genuinely in flight before stop()"
        );

        let stop_started = Instant::now();
        service.stop();
        assert!(stop_started.elapsed() < Duration::from_millis(100));

        // Sleep past the 80ms transport delay to prove the aborted task never completes or
        // overwrites the cached brightness.
        tokio::time::sleep(Duration::from_millis(120)).await;

        {
            let guard = service
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                guard.refresh_tasks.is_empty(),
                "stop() must drain and abort all refresh tasks"
            );
            assert!(
                guard.in_flight_refreshes.is_empty(),
                "stop() must leave in_flight_refreshes empty"
            );
        }
        assert_eq!(
            service.get_cached("DP-1").map(|i| i.percent),
            Some(50),
            "aborted slow refresh must not overwrite cached brightness"
        );

        // Post-stop refresh requests are rejected and leave tracking state empty.
        assert!(!service.request_refresh_if_stale());
        assert!(!service.request_connector_refresh_if_stale("DP-1"));
        {
            let guard = service
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(guard.refresh_tasks.is_empty());
            assert!(guard.in_flight_refreshes.is_empty());
        }
    }

    #[test]
    fn kbd_backlight_sysfs_read_write_adjust_and_filtering() {
        let dir = TempDir::new().expect("leds tempdir");

        // Empty leds dir reports unavailable cleanly.
        assert_eq!(
            read_kbd_backlight_status_in(dir.path()),
            KbdBacklightStatus {
                available: false,
                percent: 0,
                device: None,
            }
        );
        assert!(set_kbd_backlight_percent_in(dir.path(), 50).is_err());
        assert!(adjust_kbd_backlight_percent_in(dir.path(), 10).is_err());

        // Non-keyboard LEDs (e.g. capslock) are ignored.
        let caps_dir = dir.path().join("input0::capslock");
        fs::create_dir_all(&caps_dir).expect("mkdir capslock");
        fs::write(caps_dir.join("brightness"), "1\n").expect("write capslock brightness");
        fs::write(caps_dir.join("max_brightness"), "1\n").expect("write capslock max");
        assert!(!read_kbd_backlight_status_in(dir.path()).available);

        // Add a realistic `*kbd_backlight` sysfs device (max_brightness = 255).
        let kbd_dir = dir.path().join("tpacpi::kbd_backlight");
        fs::create_dir_all(&kbd_dir).expect("mkdir kbd_backlight");
        fs::write(kbd_dir.join("brightness"), "128\n").expect("write brightness");
        fs::write(kbd_dir.join("max_brightness"), "255\n").expect("write max_brightness");

        let initial = read_kbd_backlight_status_in(dir.path());
        assert_eq!(
            initial,
            KbdBacklightStatus {
                available: true,
                percent: 50,
                device: Some("tpacpi::kbd_backlight".to_owned()),
            }
        );

        // Adjust up by +25% -> 75%.
        let raised = adjust_kbd_backlight_percent_in(dir.path(), 25).expect("adjust +25");
        assert_eq!(raised.percent, 75);
        assert_eq!(read_kbd_backlight_status_in(dir.path()).percent, 75);

        // Adjust down below 0 clamps cleanly to 0% (keyboard backlight can turn off).
        let off = adjust_kbd_backlight_percent_in(dir.path(), -100).expect("adjust -100");
        assert_eq!(off.percent, 0);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read off raw")
                .trim(),
            "0"
        );
        assert_eq!(read_kbd_backlight_status_in(dir.path()).percent, 0);

        // Setting above 100 clamps to 100% (max_brightness).
        let full = set_kbd_backlight_percent_in(dir.path(), 150).expect("set 150");
        assert_eq!(full.percent, 100);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read full raw")
                .trim(),
            "255"
        );

        // MonitorSnapshot defaults to neutral 6500K with Night Light disabled.
        let snap = MonitorSnapshot::default();
        assert!(!snap.display_backlight.available);
        assert!(!snap.kbd_backlight.available);
        assert!(!snap.night_light_enabled);
        assert_eq!(snap.night_light_kelvin, kylver_core::DEFAULT_DAY_TEMP_K);
    }

    #[test]
    fn kbd_backlight_steps_cleanly_on_small_max_brightness_and_quantizes_percent() {
        let dir = TempDir::new().expect("small max_brightness tempdir");
        let kbd_dir = dir.path().join("tpacpi::kbd_backlight");
        fs::create_dir_all(&kbd_dir).expect("mkdir tpacpi");
        fs::write(kbd_dir.join("brightness"), "0\n").expect("write initial 0");
        fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write max 2");

        // Stepping with ±10% on max_brightness=2 must advance through 0% -> 50% -> 100% -> 50% -> 0%
        // without stalling.
        let s1 = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("step 0 -> 1");
        assert_eq!(s1.percent, 50);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read raw 1")
                .trim(),
            "1"
        );

        let s2 = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("step 1 -> 2");
        assert_eq!(s2.percent, 100);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read raw 2")
                .trim(),
            "2"
        );

        // At upper boundary stays at 100%.
        let s_top = adjust_kbd_backlight_percent_in(dir.path(), 10).expect("clamp top");
        assert_eq!(s_top.percent, 100);

        let s3 = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("step 2 -> 1");
        assert_eq!(s3.percent, 50);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read raw 1 down")
                .trim(),
            "1"
        );

        let s4 = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("step 1 -> 0");
        assert_eq!(s4.percent, 0);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read raw 0 down")
                .trim(),
            "0"
        );

        // At lower boundary stays at 0%.
        let s_bot = adjust_kbd_backlight_percent_in(dir.path(), -10).expect("clamp bottom");
        assert_eq!(s_bot.percent, 0);

        // set_kbd_backlight_percent_in reports the actual quantized hardware percentage.
        let quantized = set_kbd_backlight_percent_in(dir.path(), 40).expect("set 40% on max=2");
        assert_eq!(quantized.percent, 50);
        assert_eq!(
            fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read quantized raw")
                .trim(),
            "1"
        );
    }

    #[test]
    fn kbd_backlight_handles_zero_max_overflow_bounds_and_rejects_symlink_attributes() {
        // max_brightness == 0 must degrade gracefully as unavailable/error.
        let zero_dir = TempDir::new().expect("zero max tempdir");
        let zero_dev = zero_dir.path().join("broken::kbd_backlight");
        fs::create_dir_all(&zero_dev).expect("mkdir broken");
        fs::write(zero_dev.join("brightness"), "0\n").expect("write cur");
        fs::write(zero_dev.join("max_brightness"), "0\n").expect("write max 0");
        assert!(!read_kbd_backlight_status_in(zero_dir.path()).available);
        assert!(set_kbd_backlight_percent_in(zero_dir.path(), 50).is_err());
        assert!(adjust_kbd_backlight_percent_in(zero_dir.path(), 10).is_err());

        // Exact u128 scaling must not overflow or lose precision near u64::MAX.
        let huge = u64::MAX - 10;
        assert_eq!(kbd_percent_to_raw(0, huge), 0);
        assert_eq!(kbd_percent_to_raw(100, huge), huge);
        assert_eq!(kbd_raw_to_percent(huge, huge), 100);
        assert_eq!(kbd_raw_to_percent(0, huge), 0);
        let half_raw = kbd_percent_to_raw(50, huge);
        assert_eq!(kbd_raw_to_percent(half_raw, huge), 50);
        assert_eq!(percent_to_raw(100, huge), huge);
        assert_eq!(raw_to_percent(huge, huge), 100);
        assert_eq!(kbd_percent_to_raw(50, 0), 0);
        assert_eq!(kbd_raw_to_percent(10, 0), 0);
        assert_eq!(percent_to_raw(50, 0), 0);

        // Symlinked `brightness` / `max_brightness` attributes must be ignored during discovery so
        // spoofed entries cannot shadow real `*kbd_backlight` LEDs.
        let sym_dir = TempDir::new().expect("symlink tempdir");
        let fake_dev = sym_dir.path().join("aaa::kbd_backlight");
        let real_dev = sym_dir.path().join("zzz::kbd_backlight");
        fs::create_dir_all(&fake_dev).expect("mkdir fake");
        fs::create_dir_all(&real_dev).expect("mkdir real");
        let target_file = sym_dir.path().join("target.txt");
        fs::write(&target_file, "100\n").expect("write target");
        std::os::unix::fs::symlink(&target_file, fake_dev.join("brightness"))
            .expect("symlink brightness");
        std::os::unix::fs::symlink(&target_file, fake_dev.join("max_brightness"))
            .expect("symlink max_brightness");
        fs::write(real_dev.join("brightness"), "1\n").expect("write real cur");
        fs::write(real_dev.join("max_brightness"), "2\n").expect("write real max");

        let status = read_kbd_backlight_status_in(sym_dir.path());
        assert_eq!(
            status,
            KbdBacklightStatus {
                available: true,
                percent: 50,
                device: Some("zzz::kbd_backlight".to_owned()),
            }
        );
    }

    struct MockDdcProvider {
        displays: Mutex<BTreeMap<String, (u32, u32)>>,
        writes: Mutex<Vec<(String, u32)>>,
    }

    impl MockDdcProvider {
        fn new(entries: impl IntoIterator<Item = (&'static str, u32, u32)>) -> Self {
            let map = entries
                .into_iter()
                .map(|(k, bus, pct)| (k.to_owned(), (bus, pct)))
                .collect();
            Self {
                displays: Mutex::new(map),
                writes: Mutex::new(Vec::new()),
            }
        }

        fn writes(&self) -> Vec<(String, u32)> {
            self.writes.lock().expect("writes lock").clone()
        }
    }

    impl DdcBrightnessProvider for MockDdcProvider {
        fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
            let guard = self.displays.lock().expect("displays lock");
            guard
                .get(output.effective_connector())
                .or_else(|| guard.get(output.effective_output_name()))
                .copied()
        }

        fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
            let mut guard = self.displays.lock().expect("displays lock");
            let Some((bus, cur)) = guard.get_mut(output_name) else {
                return Err(format!("unknown external display `{output_name}`"));
            };
            *cur = percent;
            let bus_idx = *bus;
            self.writes
                .lock()
                .expect("writes lock")
                .push((output_name.to_owned(), percent));
            Ok(bus_idx)
        }
    }

    #[test]
    fn dispatches_per_monitor_brightness_across_sysfs_internal_and_mock_ddc_external() {
        let bl_dir = TempDir::new().expect("backlight tempdir");
        let intel = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel).expect("mkdir intel_backlight");
        fs::write(intel.join("brightness"), "700\n").expect("write cur");
        fs::write(intel.join("max_brightness"), "1000\n").expect("write max");

        let ddc = MockDdcProvider::new([("DP-1", 7, 45)]);
        let hints = vec![
            OutputBrightnessHint {
                output_name: "eDP-1".to_owned(),
                connector: "eDP-1".to_owned(),
                is_internal: true,
                edid_serial: None,
            },
            OutputBrightnessHint {
                output_name: "DP-1".to_owned(),
                connector: "DP-1".to_owned(),
                is_internal: false,
                edid_serial: Some("SER123".to_owned()),
            },
            OutputBrightnessHint {
                output_name: "HDMI-A-1".to_owned(),
                connector: "HDMI-A-1".to_owned(),
                is_internal: false,
                edid_serial: None,
            },
        ];

        let entries = read_all_monitor_brightness_in(&hints, bl_dir.path(), &ddc);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0],
            MonitorBrightnessEntry {
                output_name: "eDP-1".to_owned(),
                backend: BrightnessBackend::Sysfs {
                    device: "intel_backlight".to_owned(),
                },
                available: true,
                percent: 70,
                device: Some("intel_backlight".to_owned()),
            }
        );
        assert_eq!(
            entries[1],
            MonitorBrightnessEntry {
                output_name: "DP-1".to_owned(),
                backend: BrightnessBackend::DdcCi { bus: 7 },
                available: true,
                percent: 45,
                device: Some("i2c-7".to_owned()),
            }
        );
        assert_eq!(
            entries[2],
            MonitorBrightnessEntry {
                output_name: "HDMI-A-1".to_owned(),
                backend: BrightnessBackend::Unavailable,
                available: false,
                percent: 100,
                device: None,
            }
        );

        // `None` targets internal sysfs backlight (preserving `set_backlight_percent` semantics).
        let none_set = set_monitor_brightness_in(bl_dir.path(), &ddc, None, 55)
            .expect("set_monitor_brightness None");
        assert!(none_set.available);
        assert_eq!(none_set.percent, 55);
        assert_eq!(none_set.device.as_deref(), Some("intel_backlight"));
        assert_eq!(
            fs::read_to_string(intel.join("brightness"))
                .expect("read brightness")
                .trim(),
            "550"
        );

        // Explicit internal output name clamps `0 -> 1` and writes sysfs.
        let internal_set = set_monitor_brightness_in(bl_dir.path(), &ddc, Some("eDP-1"), 0)
            .expect("set_monitor_brightness eDP-1");
        assert_eq!(internal_set.output_name, "eDP-1");
        assert_eq!(internal_set.percent, 1);
        assert_eq!(
            fs::read_to_string(intel.join("brightness"))
                .expect("read brightness")
                .trim(),
            "10"
        );

        // External output name clamps `150 -> 100` and dispatches to mock DDC provider.
        let ext_set = set_monitor_brightness_in(bl_dir.path(), &ddc, Some("DP-1"), 150)
            .expect("set_monitor_brightness DP-1");
        assert_eq!(
            ext_set,
            MonitorBrightnessEntry {
                output_name: "DP-1".to_owned(),
                backend: BrightnessBackend::DdcCi { bus: 7 },
                available: true,
                percent: 100,
                device: Some("i2c-7".to_owned()),
            }
        );
        assert_eq!(ddc.writes(), vec![("DP-1".to_owned(), 100)]);

        // Unknown external output returns error without touching sysfs.
        assert!(set_monitor_brightness_in(bl_dir.path(), &ddc, Some("HDMI-A-1"), 50).is_err());
    }

    #[tokio::test]
    async fn monitor_brightness_service_implements_ddc_provider_and_entries_api() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        let intel = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel).expect("mkdir intel");
        fs::write(intel.join("brightness"), "800\n").expect("write cur");
        fs::write(intel.join("max_brightness"), "1000\n").expect("write max");
        fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-9")).expect("mkdir ddc");

        let transport = Arc::new(InMemoryDdcTransport::new().with_bus(9, 60));
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(5),
            Some(tokio::runtime::Handle::current()),
        );

        let outputs = vec![sample_output("eDP-1", true), sample_output("DP-1", false)];
        let _ = service.discover_and_refresh(&outputs).await;

        let entries = service.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].output_name, "DP-1");
        assert_eq!(entries[0].backend, BrightnessBackend::DdcCi { bus: 9 });
        assert_eq!(entries[0].device.as_deref(), Some("i2c-9"));
        assert_eq!(entries[0].percent, 60);
        assert_eq!(entries[1].output_name, "eDP-1");
        assert_eq!(entries[1].device.as_deref(), Some("intel_backlight"));
        assert_eq!(entries[1].percent, 80);

        // Use MonitorBrightnessService directly as a DdcBrightnessProvider.
        let hints: Vec<OutputBrightnessHint> =
            outputs.iter().map(OutputBrightnessHint::from).collect();
        let combined = read_all_monitor_brightness_in(&hints, bl_dir.path(), &service);
        assert_eq!(combined[0].output_name, "eDP-1");
        assert_eq!(combined[0].percent, 80);
        assert_eq!(combined[1].output_name, "DP-1");
        assert_eq!(combined[1].percent, 60);

        // `service.set_monitor_brightness(None, 50)` updates internal panel.
        let updated_internal = service
            .set_monitor_brightness(None, 50)
            .expect("set None -> internal");
        assert_eq!(updated_internal.output_name, "eDP-1");
        assert_eq!(updated_internal.percent, 50);

        // `service.set_monitor_brightness(Some("DP-1"), 35)` updates external DDC/CI display.
        let updated_ext = service
            .set_monitor_brightness(Some("DP-1"), 35)
            .expect("set DP-1");
        assert_eq!(updated_ext.output_name, "DP-1");
        assert_eq!(updated_ext.percent, 35);
        assert_eq!(updated_ext.device.as_deref(), Some("i2c-9"));

        service.stop();
    }

    #[test]
    fn ddc_write_debouncer_coalesces_slider_drags_and_clamps_values() {
        let debouncer = DdcWriteDebouncer::with_default_window();
        assert_eq!(debouncer.window(), Duration::from_millis(250));

        let t0 = Instant::now();
        // First write dispatches immediately and clamps 0 -> 1.
        assert_eq!(debouncer.record_at("DP-1", 0, t0), Some(1));
        assert_eq!(debouncer.pending_value("DP-1"), None);

        // Rapid slider updates inside 250ms coalesce to the latest clamped value.
        assert_eq!(
            debouncer.record_at("DP-1", 40, t0 + Duration::from_millis(50)),
            None
        );
        assert_eq!(
            debouncer.record_at("DP-1", 120, t0 + Duration::from_millis(120)),
            None
        );
        assert_eq!(debouncer.pending_value("DP-1"), Some(100));
        assert_eq!(
            debouncer.take_pending_ready_at("DP-1", t0 + Duration::from_millis(200)),
            None
        );

        // Once 250ms elapses, pending value flushes cleanly.
        assert_eq!(
            debouncer.take_pending_ready_at("DP-1", t0 + Duration::from_millis(250)),
            Some(100)
        );
        assert_eq!(debouncer.pending_value("DP-1"), None);
    }

    #[tokio::test]
    async fn write_external_rejects_sysfs_connector_without_mutating_backlight() {
        let drm_dir = TempDir::new().expect("drm tempdir");
        let bl_dir = TempDir::new().expect("bl tempdir");
        let intel = bl_dir.path().join("intel_backlight");
        fs::create_dir_all(&intel).expect("mkdir intel");
        let brightness_file = intel.join("brightness");
        fs::write(&brightness_file, "800\n").expect("write cur");
        fs::write(intel.join("max_brightness"), "1000\n").expect("write max");

        let transport = Arc::new(InMemoryDdcTransport::new());
        let service = MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport,
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(5),
            Some(tokio::runtime::Handle::current()),
        );

        let _ = service
            .discover_and_refresh(&[sample_output("eDP-1", true)])
            .await;

        let err = service
            .write_external("eDP-1", 25)
            .expect_err("write_external on Sysfs connector must fail");
        assert!(
            err.contains("sysfs"),
            "expected sysfs backend error, got: {err}"
        );
        // Sysfs brightness file and cached percentage must remain untouched.
        assert_eq!(
            fs::read_to_string(&brightness_file)
                .expect("read brightness")
                .trim(),
            "800"
        );
        assert_eq!(
            service.get_cached("eDP-1").expect("cached eDP-1").percent,
            80
        );

        // Unknown connector must also fail cleanly.
        assert!(service.write_external("DP-99", 50).is_err());

        service.stop();
    }
}
