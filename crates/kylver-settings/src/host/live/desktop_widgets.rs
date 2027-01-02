// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{ControlRequest, ControlResponse};
use serde_json::Value;

use crate::host::desktop_widgets::{
    DesktopPermissionAction, DesktopWidgetsSnapshot, parse_catalog_payload, parse_grants_payload,
    parse_list_payload,
};
use crate::host::{HostResult, LiveSettingsHost};

const DESKTOP_WIDGETS_TARGET: &str = "desktop-widgets";

fn dispatch(
    host: &LiveSettingsHost,
    action: &str,
    args: Vec<String>,
) -> Result<Option<Value>, String> {
    let resp = host.send_ipc(&ControlRequest::ShellDispatch {
        target: DESKTOP_WIDGETS_TARGET.to_owned(),
        action: action.to_owned(),
        args,
    })?;
    match resp {
        ControlResponse::Ok { data, .. } => Ok(data),
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn desktop_widgets_snapshot(host: &LiveSettingsHost) -> DesktopWidgetsSnapshot {
    let mut snapshot = DesktopWidgetsSnapshot::default();
    match dispatch(host, "list", Vec::new()) {
        Ok(Some(data)) => parse_list_payload(&mut snapshot, &data),
        Ok(None) => {
            snapshot.available = true;
        }
        Err(err) => {
            snapshot.error = Some(err);
            return snapshot;
        }
    }
    if let Ok(Some(data)) = dispatch(host, "catalog", Vec::new()) {
        parse_catalog_payload(&mut snapshot, &data);
    }
    if let Ok(Some(data)) = dispatch(host, "grants", Vec::new()) {
        parse_grants_payload(&mut snapshot, &data);
    }
    snapshot
}

fn dispatch_ok(host: &LiveSettingsHost, action: &str, args: Vec<String>) -> HostResult {
    dispatch(host, action, args).map(|_| ())
}

pub(in crate::host) fn desktop_widgets_open_editor(host: &LiveSettingsHost) -> HostResult {
    dispatch_ok(host, "open-editor", Vec::new())
}

pub(in crate::host) fn desktop_widgets_set_pause_animations(
    host: &LiveSettingsHost,
    paused: bool,
) -> HostResult {
    dispatch_ok(host, "set-pause-animations", vec![paused.to_string()])
}

pub(in crate::host) fn desktop_widgets_add(host: &LiveSettingsHost, plugin_id: &str) -> HostResult {
    dispatch_ok(host, "add", vec![plugin_id.to_owned()])
}

fn dispatch_pair(host: &LiveSettingsHost, action: &str, args: [&str; 2]) -> HostResult {
    dispatch_ok(host, action, vec![args[0].to_owned(), args[1].to_owned()])
}

pub(in crate::host) fn desktop_widgets_set_enabled(
    host: &LiveSettingsHost,
    placement_id: &str,
    enabled: bool,
) -> HostResult {
    dispatch_pair(host, "set-enabled", [placement_id, &enabled.to_string()])
}

pub(in crate::host) fn desktop_widgets_remove(
    host: &LiveSettingsHost,
    placement_id: &str,
) -> HostResult {
    dispatch_ok(host, "remove", vec![placement_id.to_owned()])
}

pub(in crate::host) fn desktop_widgets_move_to_output(
    host: &LiveSettingsHost,
    placement_id: &str,
    output: Option<&str>,
) -> HostResult {
    let mut args = vec![placement_id.to_owned()];
    if let Some(out) = output {
        args.push(out.to_owned());
    }
    dispatch_ok(host, "move-to-output", args)
}

pub(in crate::host) fn desktop_widgets_retry(
    host: &LiveSettingsHost,
    placement_id: &str,
) -> HostResult {
    dispatch_ok(host, "retry", vec![placement_id.to_owned()])
}

pub(in crate::host) fn desktop_widgets_set_permission(
    host: &LiveSettingsHost,
    placement_id: &str,
    rule_id: &str,
    action: DesktopPermissionAction,
) -> HostResult {
    dispatch_pair(host, action.as_command(), [placement_id, rule_id])
}

pub(in crate::host) fn desktop_widgets_export(
    host: &LiveSettingsHost,
    placement_id: &str,
) -> HostResult<String> {
    let data = dispatch(host, "export", vec![placement_id.to_owned()])?
        .ok_or_else(|| "Shell returned empty export payload".to_owned())?;
    serde_json::to_string_pretty(&data).map_err(|err| err.to_string())
}

pub(in crate::host) fn desktop_widgets_import(
    host: &LiveSettingsHost,
    payload_json: &str,
    confirm: bool,
) -> HostResult<String> {
    let mut args = vec![payload_json.to_owned()];
    if confirm {
        args.push("confirm".to_owned());
    }
    let data = dispatch(host, "import", args)?
        .ok_or_else(|| "Shell returned empty import response".to_owned())?;
    serde_json::to_string_pretty(&data).map_err(|err| err.to_string())
}
