// SPDX-License-Identifier: MIT

use crate::host::desktop_widgets::{DesktopPermissionAction, DesktopWidgetsSnapshot};
use crate::host::{HostResult, InMemorySettingsHost};

#[derive(Clone, Debug)]
pub(super) struct DesktopWidgetsMockState {
    pub(super) snapshot: DesktopWidgetsSnapshot,
    pub(super) commands: Vec<(String, Vec<String>)>,
}

impl Default for DesktopWidgetsMockState {
    fn default() -> Self {
        Self {
            snapshot: DesktopWidgetsSnapshot {
                available: true,
                enabled: true,
                plane_mode: "accelerated".to_owned(),
                primary_output: Some("DP-1".to_owned()),
                ..DesktopWidgetsSnapshot::default()
            },
            commands: Vec::new(),
        }
    }
}

pub(in crate::host) fn desktop_widgets_snapshot(
    host: &InMemorySettingsHost,
) -> DesktopWidgetsSnapshot {
    host.lock_desktop_widgets().snapshot.clone()
}

pub(in crate::host) fn desktop_widgets_open_editor(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.snapshot.editing = true;
    g.commands.push(("open-editor".to_owned(), Vec::new()));
    Ok(())
}

pub(in crate::host) fn desktop_widgets_set_pause_animations(
    host: &InMemorySettingsHost,
    paused: bool,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.snapshot.pause_animations = paused;
    g.commands
        .push(("set-pause-animations".to_owned(), vec![paused.to_string()]));
    Ok(())
}

pub(in crate::host) fn desktop_widgets_add(
    host: &InMemorySettingsHost,
    plugin_id: &str,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.commands
        .push(("add".to_owned(), vec![plugin_id.to_owned()]));
    let id = plugin_id.replace('.', "-");
    let output = g
        .snapshot
        .primary_output
        .clone()
        .unwrap_or_else(|| "primary".to_owned());
    if !g.snapshot.placements.iter().any(|p| p.id == id) {
        g.snapshot
            .placements
            .push(crate::host::DesktopWidgetPlacementSummary {
                id,
                plugin: plugin_id.to_owned(),
                output,
                workspace: "all".to_owned(),
                z: 10,
                requested_opacity: 1.0,
                effective_opacity: 1.0,
                requested_size: [320.0, 200.0],
                effective_size: [320.0, 200.0],
                interactive: false,
                enabled: true,
                private: false,
                parked: false,
                parked_reason: None,
                health_status: "healthy".to_owned(),
                last_error: None,
            });
    }
    Ok(())
}

pub(in crate::host) fn desktop_widgets_set_enabled(
    host: &InMemorySettingsHost,
    placement_id: &str,
    enabled: bool,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.commands.push((
        "set-enabled".to_owned(),
        vec![placement_id.to_owned(), enabled.to_string()],
    ));
    if let Some(p) = g
        .snapshot
        .placements
        .iter_mut()
        .find(|p| p.id == placement_id)
    {
        p.enabled = enabled;
        return Ok(());
    }
    Err(format!("unknown placement `{placement_id}`"))
}

pub(in crate::host) fn desktop_widgets_remove(
    host: &InMemorySettingsHost,
    placement_id: &str,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.commands
        .push(("remove".to_owned(), vec![placement_id.to_owned()]));
    let before = g.snapshot.placements.len();
    g.snapshot.placements.retain(|p| p.id != placement_id);
    if g.snapshot.placements.len() < before {
        Ok(())
    } else {
        Err(format!("unknown placement `{placement_id}`"))
    }
}

pub(in crate::host) fn desktop_widgets_move_to_output(
    host: &InMemorySettingsHost,
    placement_id: &str,
    output: Option<&str>,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    let target = output
        .map(str::to_owned)
        .or_else(|| g.snapshot.primary_output.clone())
        .unwrap_or_else(|| "primary".to_owned());
    g.commands.push((
        "move-to-output".to_owned(),
        vec![placement_id.to_owned(), target.clone()],
    ));
    if let Some(p) = g
        .snapshot
        .placements
        .iter_mut()
        .find(|p| p.id == placement_id)
    {
        p.output = target;
        p.parked = false;
        p.parked_reason = None;
        return Ok(());
    }
    Err(format!("unknown placement `{placement_id}`"))
}

pub(in crate::host) fn desktop_widgets_retry(
    host: &InMemorySettingsHost,
    placement_id: &str,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.commands
        .push(("retry".to_owned(), vec![placement_id.to_owned()]));
    if let Some(p) = g
        .snapshot
        .placements
        .iter_mut()
        .find(|p| p.id == placement_id)
    {
        p.health_status = "healthy".to_owned();
        p.last_error = None;
        return Ok(());
    }
    Err(format!("unknown placement `{placement_id}`"))
}

pub(in crate::host) fn desktop_widgets_set_permission(
    host: &InMemorySettingsHost,
    placement_id: &str,
    rule_id: &str,
    action: DesktopPermissionAction,
) -> HostResult {
    let mut g = host.lock_desktop_widgets();
    g.commands.push((
        action.as_command().to_owned(),
        vec![placement_id.to_owned(), rule_id.to_owned()],
    ));
    let decision = action.decision_label();
    if let Some(r) = g
        .snapshot
        .permission_rules
        .iter_mut()
        .find(|r| r.placement_id == placement_id && r.rule_id == rule_id)
    {
        r.decision = decision.to_owned();
        r.grant_revision = r.grant_revision.saturating_add(1);
    }
    Ok(())
}

pub(in crate::host) fn desktop_widgets_export(
    host: &InMemorySettingsHost,
    placement_id: &str,
) -> HostResult<String> {
    let mut g = host.lock_desktop_widgets();
    g.commands
        .push(("export".to_owned(), vec![placement_id.to_owned()]));
    Ok(serde_json::json!({ "version": 1, "id": placement_id }).to_string())
}

pub(in crate::host) fn desktop_widgets_import(
    host: &InMemorySettingsHost,
    payload_json: &str,
    confirm: bool,
) -> HostResult<String> {
    let mut g = host.lock_desktop_widgets();
    g.commands.push((
        "import".to_owned(),
        vec![payload_json.to_owned(), confirm.to_string()],
    ));
    Ok(serde_json::json!({ "preview": !confirm, "ok": true }).to_string())
}
