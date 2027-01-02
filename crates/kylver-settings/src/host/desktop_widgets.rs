// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopPermissionAction {
    Grant,
    Deny,
    Revoke,
}

impl DesktopPermissionAction {
    #[must_use]
    pub const fn as_command(self) -> &'static str {
        match self {
            Self::Grant => "grant",
            Self::Deny => "deny",
            Self::Revoke => "revoke",
        }
    }

    #[must_use]
    pub const fn decision_label(self) -> &'static str {
        match self {
            Self::Grant => "granted",
            Self::Deny => "denied",
            Self::Revoke => "revoked",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopWidgetCatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub overrides_bundled: bool,
    #[serde(default)]
    pub missing_permissions: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopWidgetPlacementSummary {
    pub id: String,
    pub plugin: String,
    pub output: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub z: i32,
    #[serde(default = "default_opacity")]
    pub requested_opacity: f32,
    #[serde(default = "default_opacity")]
    pub effective_opacity: f32,
    #[serde(default)]
    pub requested_size: [f32; 2],
    #[serde(default)]
    pub effective_size: [f32; 2],
    #[serde(default)]
    pub interactive: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub parked: bool,
    #[serde(default)]
    pub parked_reason: Option<String>,
    #[serde(default = "default_healthy")]
    pub health_status: String,
    #[serde(default)]
    pub last_error: Option<String>,
}

const fn default_opacity() -> f32 {
    1.0
}

const fn default_true() -> bool {
    true
}

fn default_healthy() -> String {
    "healthy".to_owned()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopWidgetPermissionRule {
    pub placement_id: String,
    pub rule_id: String,
    pub decision: String,
    #[serde(default)]
    pub grant_revision: u64,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopWidgetAuditEntry {
    pub placement_id: String,
    pub rule_id: String,
    pub outcome: String,
    pub timing_ms: u64,
    pub byte_count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopWidgetsSnapshot {
    pub available: bool,
    pub enabled: bool,
    pub pause_animations: bool,
    pub plane_mode: String,
    pub editing: bool,
    pub primary_output: Option<String>,
    pub catalog: Vec<DesktopWidgetCatalogEntry>,
    pub placements: Vec<DesktopWidgetPlacementSummary>,
    pub permission_rules: Vec<DesktopWidgetPermissionRule>,
    pub audit_entries: Vec<DesktopWidgetAuditEntry>,
    pub error: Option<String>,
}

pub fn parse_list_payload(snapshot: &mut DesktopWidgetsSnapshot, data: &Value) {
    snapshot.available = true;
    snapshot.enabled = data.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    snapshot.pause_animations = data
        .get("pause_animations")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    snapshot.plane_mode = data
        .get("plane_mode")
        .and_then(Value::as_str)
        .unwrap_or("disabled")
        .to_owned();
    snapshot.editing = data
        .get("editing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    snapshot.primary_output = data
        .get("primary_output")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(items) = data.get("widgets").and_then(Value::as_array) {
        snapshot.placements = items
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();
    }
}

pub fn parse_catalog_payload(snapshot: &mut DesktopWidgetsSnapshot, data: &Value) {
    if let Some(items) = data.get("packages").and_then(Value::as_array) {
        snapshot.catalog = items
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();
    }
}

pub fn parse_grants_payload(snapshot: &mut DesktopWidgetsSnapshot, data: &Value) {
    if let Some(rules) = data.get("rules").and_then(Value::as_array) {
        snapshot.permission_rules = rules
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();
    }
    if let Some(audit) = data.get("audit").and_then(Value::as_array) {
        snapshot.audit_entries = audit
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();
    }
}
