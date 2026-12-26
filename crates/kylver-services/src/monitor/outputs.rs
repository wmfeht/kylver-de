// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightStatus {
    pub available: bool,
    pub percent: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdBacklightStatus {
    pub available: bool,
    pub percent: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    pub display_backlight: BacklightStatus,
    pub kbd_backlight: KbdBacklightStatus,
    pub night_light_enabled: bool,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BrightnessBackend {
    Sysfs { device: String },
    DdcCi { bus: u32 },
    Unavailable,
}

impl BrightnessBackend {
    #[must_use]
    pub fn device_name(&self) -> Option<String> {
        match self {
            Self::Sysfs { device } => Some(device.clone()),
            Self::DdcCi { bus } => Some(format!("i2c-{bus}")),
            Self::Unavailable => None,
        }
    }

    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Sysfs { .. } => "sysfs",
            Self::DdcCi { .. } => "ddc-ci",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayBrightnessInfo {
    pub connector: String,
    pub available: bool,
    pub percent: u32,
    pub backend: BrightnessBackend,
}

impl DisplayBrightnessInfo {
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputBrightnessHint {
    pub output_name: String,
    pub connector: String,
    pub is_internal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_serial: Option<String>,
}

impl OutputBrightnessHint {
    #[must_use]
    pub fn effective_output_name(&self) -> &str {
        let name = self.output_name.trim();
        if !name.is_empty() {
            name
        } else {
            self.connector.trim()
        }
    }

    #[must_use]
    pub fn effective_connector(&self) -> &str {
        let conn = self.connector.trim();
        if !conn.is_empty() {
            conn
        } else {
            self.output_name.trim()
        }
    }

    #[must_use]
    pub fn is_internal_panel(&self) -> bool {
        self.is_internal
            || is_internal_connector(self.effective_connector())
            || is_internal_connector(self.effective_output_name())
    }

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorBrightnessEntry {
    pub output_name: String,
    pub backend: BrightnessBackend,
    pub available: bool,
    pub percent: u32,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputDescriptor {
    pub connector: String,
    pub internal: bool,
    pub make: String,
    pub model: String,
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

#[must_use]
pub fn is_internal_connector(connector: &str) -> bool {
    let lower = connector.trim().to_ascii_lowercase();
    lower.starts_with("edp") || lower.starts_with("lvds") || lower.starts_with("dsi")
}
