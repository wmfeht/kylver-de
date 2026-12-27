// SPDX-License-Identifier: MIT

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceSwitchingMode {
    #[default]
    Independent,
    Linked,
}

impl WorkspaceSwitchingMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::Linked => "linked",
        }
    }
}

impl fmt::Display for WorkspaceSwitchingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WorkspaceSwitchingMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "independent" => Ok(Self::Independent),
            "linked" => Ok(Self::Linked),
            other => Err(format!(
                "invalid workspace_switching mode `{other}` (expected `independent` or `linked`)"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl NormalizedRect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn clamped(self) -> Self {
        let x = finite_or(self.x, 0.0).clamp(0.0, 1.0);
        let y = finite_or(self.y, 0.0).clamp(0.0, 1.0);
        let width = finite_or(self.width, 0.0).clamp(0.0, 1.0);
        let height = finite_or(self.height, 0.0).clamp(0.0, 1.0);
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MonitorIdentity {
    #[serde(default)]
    pub pnp_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_code: Option<u16>,
    #[serde(default)]
    pub serial: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacture_week: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacture_year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edid_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mst_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pci_slot: Option<String>,
    #[serde(default)]
    pub connector_name: String,
    #[serde(default)]
    pub edid_valid: bool,
}

impl MonitorIdentity {
    #[must_use]
    pub fn connector_only(connector_name: impl Into<String>) -> Self {
        Self {
            connector_name: connector_name.into().trim().to_owned(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.pnp_id = self.pnp_id.trim().to_owned();
        self.serial = self.serial.trim().to_owned();
        self.connector_name = self.connector_name.trim().to_owned();
        self.mst_path = self
            .mst_path
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        self.gpu_pci_slot = self
            .gpu_pci_slot
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self
    }

    #[must_use]
    pub fn edid_identifier_tuple(&self) -> Option<EdidIdentifier> {
        if !self.edid_valid {
            return None;
        }
        let pnp_id = self.pnp_id.trim();
        let serial = self.serial.trim();
        let product_code = self.product_code?;
        if pnp_id.is_empty() || serial.is_empty() {
            return None;
        }
        Some(EdidIdentifier {
            pnp_id: pnp_id.to_owned(),
            product_code,
            serial: serial.to_owned(),
            manufacture_week: self.manufacture_week.unwrap_or(0),
            manufacture_year: self.manufacture_year.unwrap_or(0),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EdidIdentifier {
    pub pnp_id: String,
    pub product_code: u16,
    pub serial: String,
    pub manufacture_week: u8,
    pub manufacture_year: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "tier", content = "value", rename_all = "snake_case")]
pub enum MonitorKey {
    EdidIdentifier(EdidIdentifier),
    EdidHash(u64),
    MstPath(String),
    ConnectorName(String),
}

impl MonitorKey {
    #[must_use]
    pub fn stable_id(&self) -> String {
        match self {
            Self::EdidIdentifier(edid) => format!(
                "edid:{}:{:04x}:{}:{}:{}",
                edid.pnp_id,
                edid.product_code,
                edid.serial,
                edid.manufacture_week,
                edid.manufacture_year
            ),
            Self::EdidHash(hash) => format!("edid_hash:{hash:016x}"),
            Self::MstPath(path) => format!("mst:{path}"),
            Self::ConnectorName(name) => format!("connector:{name}"),
        }
    }
}

impl fmt::Display for MonitorKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.stable_id())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MonitorSelector {
    pub id: Option<String>,
    pub pnp_id: Option<String>,
    pub product_code: Option<u16>,
    pub serial: Option<String>,
    pub manufacture_week: Option<u8>,
    pub manufacture_year: Option<u16>,
    pub edid_hash: Option<u64>,
    pub mst_path: Option<String>,
    pub connector_name: Option<String>,
}

impl MonitorSelector {
    #[must_use]
    pub fn by_id(id: impl Into<String>) -> Self {
        Self {
            id: non_empty(id.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn by_connector(name: impl Into<String>) -> Self {
        Self {
            connector_name: non_empty(name.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            id: self.id.and_then(non_empty),
            pnp_id: self.pnp_id.and_then(non_empty),
            product_code: self.product_code,
            serial: self.serial.and_then(non_empty),
            manufacture_week: self.manufacture_week,
            manufacture_year: self.manufacture_year,
            edid_hash: self.edid_hash,
            mst_path: self.mst_path.and_then(non_empty),
            connector_name: self.connector_name.and_then(non_empty),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.id.is_none()
            && self.pnp_id.is_none()
            && self.product_code.is_none()
            && self.serial.is_none()
            && self.manufacture_week.is_none()
            && self.manufacture_year.is_none()
            && self.edid_hash.is_none()
            && self.mst_path.is_none()
            && self.connector_name.is_none()
    }

    #[must_use]
    pub fn as_shorthand(&self) -> Option<&str> {
        let only_id = self.id.is_some()
            && self.pnp_id.is_none()
            && self.product_code.is_none()
            && self.serial.is_none()
            && self.manufacture_week.is_none()
            && self.manufacture_year.is_none()
            && self.edid_hash.is_none()
            && self.mst_path.is_none()
            && self.connector_name.is_none();
        if only_id {
            return self.id.as_deref();
        }
        None
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[derive(Serialize, Deserialize)]
struct MonitorSelectorTable {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pnp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    product_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manufacture_week: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manufacture_year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edid_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mst_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connector_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawMonitorSelector {
    Shorthand(String),
    Table(MonitorSelectorTable),
}

impl Serialize for MonitorSelector {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(shorthand) = self.as_shorthand() {
            return serializer.serialize_str(shorthand);
        }
        MonitorSelectorTable {
            id: self.id.clone(),
            pnp_id: self.pnp_id.clone(),
            product_code: self.product_code,
            serial: self.serial.clone(),
            manufacture_week: self.manufacture_week,
            manufacture_year: self.manufacture_year,
            edid_hash: self.edid_hash,
            mst_path: self.mst_path.clone(),
            connector_name: self.connector_name.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MonitorSelector {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match RawMonitorSelector::deserialize(deserializer)? {
            RawMonitorSelector::Shorthand(value) => Ok(Self::by_id(value)),
            RawMonitorSelector::Table(tbl) => Ok(Self {
                id: tbl.id,
                pnp_id: tbl.pnp_id,
                product_code: tbl.product_code,
                serial: tbl.serial,
                manufacture_week: tbl.manufacture_week,
                manufacture_year: tbl.manufacture_year,
                edid_hash: tbl.edid_hash,
                mst_path: tbl.mst_path,
                connector_name: tbl.connector_name,
            }
            .normalized()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MonitorSelector;

    #[test]
    fn connector_only_selector_round_trips_as_table_not_id_shorthand() {
        let sel = MonitorSelector::by_connector("DP-1");
        assert_eq!(sel.as_shorthand(), None);
        let encoded = toml::to_string(&sel).expect("serialize connector selector");
        let decoded: MonitorSelector =
            toml::from_str(&encoded).expect("deserialize connector selector");
        assert_eq!(decoded.connector_name.as_deref(), Some("DP-1"));
        assert_eq!(decoded.id, None);

        let id_sel = MonitorSelector::by_id("desk-left");
        assert_eq!(id_sel.as_shorthand(), Some("desk-left"));
    }
}
