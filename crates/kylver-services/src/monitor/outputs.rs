// SPDX-License-Identifier: MIT

use super::*;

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
