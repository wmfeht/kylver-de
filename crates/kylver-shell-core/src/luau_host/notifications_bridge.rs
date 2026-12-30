// SPDX-License-Identifier: MIT

use kylver_luau::{HostBridge, HostError, HostResult, ServiceDomain};
use kylver_protocol::ipc::CaptureEventPayload;
use kylver_services::notifications::{InvokeTarget, match_notification_window_id};
use kylver_services::{
    SCREENSHOT_ANNOTATE_ACTION_KEY, ServiceHub, launcher::LAUNCHER_CONFLICT_MANAGE_ACTION_KEY,
    parse_stash_resume_retry_action_key,
};
use serde_json::{Value, json};

use super::arguments::{
    extract_bool, extract_bool_at, extract_str_at, extract_u64, extract_u64_at,
};
use super::{RealHostBridge, snapshot_domain_to_json};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn handle_notifications_call(
        &self,
        ext_id: &str,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        match method {
            "snapshot" | "read" => {
                let snap = self.hub.snapshot();
                snapshot_domain_to_json(&snap, ServiceDomain::Notifications)
            }
            "status" => self.notifications_status(ext_id),
            "list_active" => self.notifications_list_active(ext_id),
            "list_history" => {
                let limit = extract_u64(&params, &["limit"]).map(|v| v as usize);
                self.notifications_list_history(ext_id, limit)
            }
            "is_dnd" => Ok(json!(self.notifications_is_dnd(ext_id)?)),
            "set_dnd" => {
                let enabled =
                    extract_bool(&params, &["enabled", "dnd", "value"]).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "notifications.set_dnd requires boolean".to_owned(),
                        )
                    })?;
                Ok(json!(self.notifications_set_dnd(ext_id, enabled)?))
            }
            "toggle_dnd" => Ok(json!(self.notifications_toggle_dnd(ext_id)?)),
            "dismiss" => {
                let id = extract_u64(&params, &["id"]).and_then(|v| u32::try_from(v).ok());
                Ok(json!(self.notifications_dismiss(ext_id, id)?))
            }
            "dismiss_all" => Ok(json!(self.notifications_dismiss_all(ext_id)?)),
            "invoke" => {
                let id = extract_u64(&params, &["id"]).and_then(|v| u32::try_from(v).ok());
                Ok(json!(self.notifications_invoke(ext_id, id)?))
            }
            "invoke_action" => self.invoke_action(ext_id, &params),
            "mark_read" => self.mark_read(ext_id, &params),
            "mark_read_ids" => self.mark_read_ids(ext_id, &params),
            "mark_all_read" => {
                self.notifications_mark_all_read(ext_id)?;
                Ok(json!({ "ok": true }))
            }
            "remove_history" => self.remove_history(ext_id, &params),
            "clear_history" => {
                self.notifications_clear_history(ext_id)?;
                Ok(json!({ "ok": true }))
            }
            "set_app_muted" => self.mute_app(ext_id, &params),
            "send_test" => Ok(json!(self.notifications_send_test(ext_id)?)),
            other => Err(HostError::Unsupported(format!(
                "service.notifications.{other}"
            ))),
        }
    }

    fn invoke_action(&self, ext_id: &str, params: &Value) -> HostResult<Value> {
        let id = extract_u64_at(params, &["id"], 0)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                HostError::InvalidArgument("notifications.invoke_action requires id".to_owned())
            })?;
        let key = extract_str_at(params, &["key", "action", "action_key"], 1).ok_or_else(|| {
            HostError::InvalidArgument("notifications.invoke_action requires action key".to_owned())
        })?;
        Ok(json!(self.notifications_invoke_action(ext_id, id, key)?))
    }

    fn mark_read(&self, ext_id: &str, params: &Value) -> HostResult<Value> {
        let id = extract_notification_id(params, "notifications.mark_read")?;
        Ok(json!(self.notifications_mark_read(ext_id, id)?))
    }

    fn mark_read_ids(&self, ext_id: &str, params: &Value) -> HostResult<Value> {
        let ids = extract_notification_ids(params, "notifications.mark_read_ids")?;
        Ok(json!(self.notifications_mark_read_ids(ext_id, &ids)?))
    }

    fn remove_history(&self, ext_id: &str, params: &Value) -> HostResult<Value> {
        let id = extract_notification_id(params, "notifications.remove_history")?;
        Ok(json!(self.notifications_remove_history(ext_id, id)?))
    }

    fn mute_app(&self, ext_id: &str, params: &Value) -> HostResult<Value> {
        let app_name = extract_str_at(params, &["app_name", "app"], 0).ok_or_else(|| {
            HostError::InvalidArgument("notifications.set_app_muted requires app_name".to_owned())
        })?;
        let muted = extract_bool_at(params, &["muted", "value"], 1).ok_or_else(|| {
            HostError::InvalidArgument("notifications.set_app_muted requires muted".to_owned())
        })?;
        self.notifications_set_app_muted(ext_id, app_name, muted)?;
        Ok(json!({ "ok": true }))
    }

    pub(super) fn handle_notification_invocation(&self, target: &InvokeTarget) {
        dispatch_notification_invocation(&self.hub, target, |action| {
            self.dispatcher.dispatch(action);
        });
    }

    pub(super) fn focus_notification_sender(&self, target: &InvokeTarget) {
        dispatch_focus_notification_sender(&self.hub, target, |action| {
            self.dispatcher.dispatch(action);
        });
    }
}

pub(super) fn persist_app_muted(hub: &ServiceHub, app_name: &str, muted: bool) -> HostResult<()> {
    let key = app_name.trim();
    if kylver_services::notifications::strip_desktop_suffix(key).is_empty() {
        return Ok(());
    }
    // Keep wildcard app names out of config.muted_apps where they act as globs.
    if key.contains(['*', '?']) || !hub.has_shell_config_path() {
        let _ = hub.notifications().set_app_muted(app_name, muted);
        return Ok(());
    }
    if muted {
        if let Err(err) = hub.update_muted_app(key, true) {
            tracing::warn!(
                target: "kylver_shell_core",
                app = %key,
                error = %err,
                "failed to persist muted app to shell.toml; falling back to notification state"
            );
            let _ = hub.notifications().set_app_muted(app_name, true);
        }
        return Ok(());
    }
    unmute_app_persistent(hub, key)
}

fn unmute_app_persistent(hub: &ServiceHub, key: &str) -> HostResult<()> {
    let res = hub.update_muted_app(key, false);
    let _ = hub.notifications().clear_runtime_app_mute(key);
    let Err(err) = res else {
        return Ok(());
    };
    let still_config_muted = hub
        .snapshot()
        .config
        .notifications
        .muted_apps
        .iter()
        .any(|entry| {
            !entry.contains(['*', '?']) && kylver_services::notifications::same_mute_key(entry, key)
        });
    if still_config_muted {
        return Err(HostError::OperationFailed(format!(
            "failed to unmute `{key}` in shell.toml: {err}"
        )));
    }
    tracing::warn!(
        target: "kylver_shell_core",
        app = %key,
        error = %err,
        "shell.toml unavailable while clearing non-config mute; runtime mute cleared"
    );
    Ok(())
}

pub fn dispatch_notification_invocation(
    hub: &ServiceHub,
    target: &InvokeTarget,
    mut dispatch: impl FnMut(ShellAction),
) {
    if target.dbus_action_key.as_deref() == Some(SCREENSHOT_ANNOTATE_ACTION_KEY) {
        if let Some(path) = hub.screenshot_path_for_notification(target.id) {
            dispatch(ShellAction::AnnotateScreenshot(path));
        } else {
            tracing::warn!(
                notification_id = target.id,
                "annotate action clicked without a tracked screenshot path"
            );
            hub.record_capture_event(CaptureEventPayload::Error {
                message: "Screenshot is no longer available to annotate".to_owned(),
            });
        }
        return;
    }
    if target.dbus_action_key.as_deref() == Some(LAUNCHER_CONFLICT_MANAGE_ACTION_KEY) {
        dispatch(ShellAction::OpenSettings(Some("launcher".to_owned())));
        return;
    }
    if target.dbus_action_key.as_deref() == Some(kylver_services::UPDATE_OPEN_ACTION_KEY) {
        dispatch(ShellAction::OpenSettings(Some("updates".to_owned())));
        return;
    }
    if let Some(tag) =
        kylver_services::parse_update_skip_action_key(target.dbus_action_key.as_deref())
    {
        let _ = hub.updates().skip_version(tag);
        return;
    }
    if let Some(window_id) = parse_stash_resume_retry_action_key(target.dbus_action_key.as_deref())
    {
        dispatch(ShellAction::RetryResumeWindow(window_id));
        return;
    }
    dispatch_focus_notification_sender(hub, target, dispatch);
}

fn extract_notification_id(params: &Value, api: &str) -> HostResult<u32> {
    extract_u64(params, &["id"])
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .ok_or_else(|| HostError::InvalidArgument(format!("{api} requires id")))
}

fn extract_notification_ids(params: &Value, api: &str) -> HostResult<Vec<u32>> {
    let arr = params
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| HostError::InvalidArgument(format!("{api} requires ids")))?;
    let mut ids = Vec::with_capacity(arr.len());
    for value in arr {
        let id = value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
            .ok_or_else(|| {
                HostError::InvalidArgument(format!("{api} requires positive integer ids"))
            })?;
        ids.push(id);
    }
    Ok(ids)
}

fn dispatch_focus_notification_sender(
    hub: &ServiceHub,
    target: &InvokeTarget,
    mut dispatch: impl FnMut(ShellAction),
) {
    let snap = hub.snapshot();
    if let Some(window_id) = match_notification_window_id(
        snap.compositor.open_windows(),
        target.desktop_entry.as_deref(),
        &target.app_name,
    ) {
        dispatch(ShellAction::FocusWindow(window_id));
    }
}
