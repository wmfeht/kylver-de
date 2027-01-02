// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::placement::SnapGuide;
use kylver_shell_core::{DesktopWidgetPlacement, ExternalConflictPrompt, WidgetHealthStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetChooserItem {
    pub id: String,
    pub title: String,
    pub author_source: String,
    pub version: String,
    pub fixture_preview_label: String,
    pub missing_permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRulePrompt {
    pub rule_id: String,
    pub kind_label: String,
    pub target_or_command: String,
    pub args_display: Vec<String>,
    pub trigger: String,
    pub frequency: String,
    pub returned_data: String,
    pub plugin_origin: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionApprovalModalState {
    pub placement_id: String,
    pub plugin_title: String,
    pub rules: Vec<PermissionRulePrompt>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSettingField {
    pub key: String,
    pub label: String,
    pub value_display: String,
    pub follow_theme: bool,
    pub has_override: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditSummaryRow {
    pub rule_id: String,
    pub outcome: String,
    pub timing_ms: u64,
    pub byte_count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacementInspectorModel {
    pub placement: DesktopWidgetPlacement,
    pub resolved_rect: [f32; 4],
    pub health: WidgetHealthStatus,
    pub last_error: Option<String>,
    pub settings: Vec<PluginSettingField>,
    pub accessible_actions: Vec<super::scene_lower::AccessibleWidgetAction>,
    pub audit_summary: Vec<AuditSummaryRow>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DesktopEditorOverlayModel {
    pub editing: bool,
    pub show_chooser: bool,
    pub chooser_items: Vec<WidgetChooserItem>,
    pub selected: Option<PlacementInspectorModel>,
    pub snap_guides: Vec<SnapGuide>,
    pub permission_modal: Option<PermissionApprovalModalState>,
    pub conflict_prompt: Option<ExternalConflictPrompt>,
    pub last_save_error: Option<String>,
}
